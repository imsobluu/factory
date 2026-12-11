//! Coordinator-first lease-scoped credential resolution for remote workers.
use crate::{Result, WorkerError, upgrade};
use factory_core::{AgentCli, LeaseCredentialGrant, LeaseCredentialRequest, LeaseQuotaHitRequest};
use reqwest::{Client, StatusCode, Url};
use std::{fmt, future::Future, pin::Pin, time::Duration};

/// Default cooldown reported to the Coordinator when a managed instance hits quota limits.
pub const COORDINATOR_QUOTA_COOLDOWN_SEC: u64 = 300;
const CREDENTIAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Async provider for lease-scoped Coordinator credentials, abstracting HTTP transport for tests.
pub trait LeaseCredentialProvider: Send + Sync {
    fn request_lease_credentials<'a>(
        &'a self,
        run_id: &'a str,
        provider: AgentCli,
        tried_instance_ids: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<Option<LeaseCredentialGrant>>> + Send + 'a>>;

    fn report_quota_hit<'a>(
        &'a self,
        run_id: &'a str,
        instance_id: &'a str,
        cooldown_sec: Option<u64>,
        reason: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>>;

    fn coordinator_base_url(&self) -> &str;
}

/// Join a Coordinator base URL with a server-provided relative `relay_path`, rejecting
/// off-origin, protocol-relative, traversal, query, or non-leading-slash paths.
pub fn join_coordinator_relay(base_url: &str, relay_path: &str) -> Result<String> {
    if !relay_path.starts_with('/')
        || relay_path.starts_with("//")
        || relay_path.contains(['\\', '?', '#', '@'])
        || relay_path
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(WorkerError::Invalid(
            "coordinator relay path must be a clean relative path starting with '/'".into(),
        ));
    }
    let lower = relay_path.to_ascii_lowercase();
    if lower.split('/').any(|seg| seg == "..") || lower.contains("%2e") {
        return Err(WorkerError::Invalid(
            "coordinator relay path must not contain traversal segments".into(),
        ));
    }
    let base = upgrade::coordinator_url(base_url)?;
    let joined = format!("{}{}", base.as_str().trim_end_matches('/'), relay_path);
    let parsed = Url::parse(&joined)
        .map_err(|_| WorkerError::Invalid("invalid coordinator relay URL".into()))?;
    if parsed.origin() != base.origin() {
        return Err(WorkerError::Invalid(
            "coordinator relay URL origin mismatch".into(),
        ));
    }
    let validated = factory_proxy::validate_upstream_url(parsed.as_str())?;
    Ok(validated)
}

/// HTTP implementation of [`LeaseCredentialProvider`] backed by the remote worker's Coordinator.
#[derive(Clone)]
pub struct HttpLeaseCredentialProvider {
    client: Client,
    coordinator_base_url: String,
    base: Url,
    worker_id: String,
    token: Option<String>,
}

impl fmt::Debug for HttpLeaseCredentialProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpLeaseCredentialProvider")
            .field("coordinator_base_url", &self.coordinator_base_url)
            .field("worker_id", &self.worker_id)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl HttpLeaseCredentialProvider {
    /// Construct a provider with a dedicated `reqwest::Client` (`redirect::Policy::none()`, 10s timeout).
    pub fn new(
        coordinator_base_url: impl Into<String>,
        worker_id: impl Into<String>,
        token: Option<String>,
    ) -> Result<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(CREDENTIAL_REQUEST_TIMEOUT)
            .build()?;
        Self::with_client(client, coordinator_base_url, worker_id, token)
    }

    /// Construct a provider reusing an existing `reqwest::Client` (caller must enforce
    /// `redirect::Policy::none()` and a bounded timeout).
    pub fn with_client(
        client: Client,
        coordinator_base_url: impl Into<String>,
        worker_id: impl Into<String>,
        token: Option<String>,
    ) -> Result<Self> {
        let raw_base = coordinator_base_url.into();
        let base = upgrade::coordinator_url(&raw_base)?;
        let normalized = base.as_str().trim_end_matches('/').to_owned();
        Ok(Self {
            client,
            coordinator_base_url: normalized,
            base,
            worker_id: worker_id.into(),
            token,
        })
    }

    fn authenticate(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(token) => req.bearer_auth(token),
            None => req,
        }
    }
}

impl LeaseCredentialProvider for HttpLeaseCredentialProvider {
    fn request_lease_credentials<'a>(
        &'a self,
        run_id: &'a str,
        provider: AgentCli,
        tried_instance_ids: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<Option<LeaseCredentialGrant>>> + Send + 'a>> {
        Box::pin(async move {
            let url = upgrade::endpoint(&self.base, &["worker", "leases", run_id, "credentials"])?;
            let payload = LeaseCredentialRequest {
                worker_id: self.worker_id.clone(),
                provider,
                tried_instance_ids: tried_instance_ids.to_vec(),
            };
            let resp = self
                .authenticate(self.client.post(url).json(&payload))
                .send()
                .await?;
            let status = resp.status();
            if status == StatusCode::NO_CONTENT || status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if status != StatusCode::OK {
                resp.error_for_status()?;
                return Err(WorkerError::Invalid(format!(
                    "unexpected coordinator credential status: {status}"
                )));
            }
            let grant: LeaseCredentialGrant = resp.json().await?;
            Ok(Some(grant))
        })
    }

    fn report_quota_hit<'a>(
        &'a self,
        run_id: &'a str,
        instance_id: &'a str,
        cooldown_sec: Option<u64>,
        reason: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let url = upgrade::endpoint(&self.base, &["worker", "leases", run_id, "quota-hit"])?;
            let payload = LeaseQuotaHitRequest {
                worker_id: self.worker_id.clone(),
                instance_id: instance_id.to_owned(),
                cooldown_sec,
                reason: reason.map(str::to_owned),
            };
            let resp = self
                .authenticate(self.client.post(url).json(&payload))
                .send()
                .await?;
            let status = resp.status();
            if !status.is_success() {
                resp.error_for_status()?;
                return Err(WorkerError::Invalid(format!(
                    "unexpected coordinator quota-hit status: {status}"
                )));
            }
            Ok(())
        })
    }

    fn coordinator_base_url(&self) -> &str {
        &self.coordinator_base_url
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Path, State},
        http::{HeaderMap, StatusCode, header},
        response::{IntoResponse, Response},
        routing::post,
    };
    use std::sync::{Arc, Mutex};

    #[test]
    fn join_coordinator_relay_validates_relative_paths_and_origin() {
        assert_eq!(
            join_coordinator_relay("http://127.0.0.1:4100/", "/api/v1/worker/proxy/openai")
                .unwrap(),
            "http://127.0.0.1:4100/api/v1/worker/proxy/openai"
        );
        assert_eq!(
            join_coordinator_relay(
                "https://coord.example.com",
                "/api/v1/worker/proxy/anthropic"
            )
            .unwrap(),
            "https://coord.example.com/api/v1/worker/proxy/anthropic"
        );
        for bad_path in [
            "",
            "api/v1/worker/proxy/openai",
            "https://evil.example.com/openai",
            "//evil.example.com/openai",
            "/api/v1/../../evil",
            "/api/v1/%2e%2e/evil",
            "/api/v1/worker/proxy/openai?foo=bar",
            "/api/v1/worker/proxy/openai#frag",
            "/api/v1/worker/proxy\\openai",
            "/@evil.example.com/openai",
            "/api/v1/worker/proxy/openai\n",
        ] {
            assert!(
                join_coordinator_relay("https://coord.example.com", bad_path).is_err(),
                "expected rejection for relay_path={bad_path:?}"
            );
        }
        assert!(
            join_coordinator_relay("http://coord.example.com", "/api/v1/worker/proxy/openai")
                .is_err()
        );
    }

    #[derive(Default)]
    struct MockState {
        cred_requests: Mutex<Vec<(String, Option<String>, LeaseCredentialRequest)>>,
        quota_requests: Mutex<Vec<(String, Option<String>, LeaseQuotaHitRequest)>>,
        mode: Mutex<String>,
    }

    async fn mock_credentials(
        State(state): State<Arc<MockState>>,
        Path(run_id): Path<String>,
        headers: HeaderMap,
        Json(req): Json<LeaseCredentialRequest>,
    ) -> Response {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        state
            .cred_requests
            .lock()
            .unwrap()
            .push((run_id, auth, req.clone()));
        let mode = state.mode.lock().unwrap().clone();
        match mode.as_str() {
            "200" => Json(LeaseCredentialGrant::CoordinatorProxy {
                instance_id: "inst_codex_1".into(),
                provider: req.provider,
                relay_path: "/api/v1/worker/proxy/openai".into(),
                lease_token: "fpl_test_lease_token".into(),
                expires_at: 2_000_000_000,
            })
            .into_response(),
            "204" => StatusCode::NO_CONTENT.into_response(),
            "404" => StatusCode::NOT_FOUND.into_response(),
            "302" => (
                StatusCode::FOUND,
                [(header::LOCATION, "https://evil.example.com/steal")],
            )
                .into_response(),
            _ => StatusCode::FORBIDDEN.into_response(),
        }
    }

    async fn mock_quota_hit(
        State(state): State<Arc<MockState>>,
        Path(run_id): Path<String>,
        headers: HeaderMap,
        Json(req): Json<LeaseQuotaHitRequest>,
    ) -> Response {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        state
            .quota_requests
            .lock()
            .unwrap()
            .push((run_id, auth, req));
        (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response()
    }

    #[tokio::test]
    async fn http_lease_credential_provider_handles_grants_fallbacks_redirects_and_quota_hits() {
        let state = Arc::new(MockState::default());
        let app = Router::new()
            .route(
                "/api/v1/worker/leases/{run_id}/credentials",
                post(mock_credentials),
            )
            .route(
                "/api/v1/worker/leases/{run_id}/quota-hit",
                post(mock_quota_hit),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let provider = HttpLeaseCredentialProvider::new(
            base.clone(),
            "worker-alpha",
            Some("secret-tok".into()),
        )
        .unwrap();
        assert_eq!(provider.coordinator_base_url(), base);
        assert!(!format!("{provider:?}").contains("secret-tok"));

        // 200 OK grant parsing + auth + request body
        *state.mode.lock().unwrap() = "200".into();
        let grant = provider
            .request_lease_credentials("run-123", AgentCli::Codex, &["inst_0".into()])
            .await
            .unwrap()
            .unwrap();
        match grant {
            LeaseCredentialGrant::CoordinatorProxy {
                instance_id,
                provider: grant_provider,
                relay_path,
                lease_token,
                expires_at,
            } => {
                assert_eq!(instance_id, "inst_codex_1");
                assert_eq!(grant_provider, AgentCli::Codex);
                assert_eq!(relay_path, "/api/v1/worker/proxy/openai");
                assert_eq!(lease_token, "fpl_test_lease_token");
                assert_eq!(expires_at, 2_000_000_000);
            }
            other => panic!("unexpected grant variant: {other:?}"),
        }
        {
            let recorded = state.cred_requests.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].0, "run-123");
            assert_eq!(recorded[0].1.as_deref(), Some("Bearer secret-tok"));
            assert_eq!(recorded[0].2.worker_id, "worker-alpha");
            assert_eq!(recorded[0].2.provider, AgentCli::Codex);
            assert_eq!(recorded[0].2.tried_instance_ids, vec!["inst_0"]);
        }

        // 204 No Content -> Ok(None)
        *state.mode.lock().unwrap() = "204".into();
        assert!(
            provider
                .request_lease_credentials("run-123", AgentCli::Codex, &[])
                .await
                .unwrap()
                .is_none()
        );

        // 404 Not Found -> Ok(None)
        *state.mode.lock().unwrap() = "404".into();
        assert!(
            provider
                .request_lease_credentials("run-123", AgentCli::Claude, &[])
                .await
                .unwrap()
                .is_none()
        );

        // 302 Redirect -> Err (never follow redirect)
        *state.mode.lock().unwrap() = "302".into();
        assert!(
            provider
                .request_lease_credentials("run-123", AgentCli::Codex, &[])
                .await
                .is_err()
        );

        // 403 Forbidden -> Err
        *state.mode.lock().unwrap() = "403".into();
        assert!(
            provider
                .request_lease_credentials("run-123", AgentCli::Codex, &[])
                .await
                .is_err()
        );

        // Quota-hit POST payload + bearer auth
        provider
            .report_quota_hit("run-123", "inst_codex_1", Some(300), Some("rate limited"))
            .await
            .unwrap();
        {
            let recorded = state.quota_requests.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].0, "run-123");
            assert_eq!(recorded[0].1.as_deref(), Some("Bearer secret-tok"));
            assert_eq!(recorded[0].2.worker_id, "worker-alpha");
            assert_eq!(recorded[0].2.instance_id, "inst_codex_1");
            assert_eq!(recorded[0].2.cooldown_sec, Some(300));
            assert_eq!(recorded[0].2.reason.as_deref(), Some("rate limited"));
        }

        server.abort();
    }
}
