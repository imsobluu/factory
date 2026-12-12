//! Coordinator HTTP/SSE server: run queue, TTL leases, webhook intake and the embedded Proof UI.
mod assets;
mod auth;
mod config;
mod holdouts;
mod intake;
mod issues;
mod oauth;
mod providers;
mod reaper;
mod release;
mod routes;
#[cfg(test)]
mod tests;

pub use auth::warn_if_exposed;
pub use oauth::{OAuthConfigMap, OAuthProviderConfig};
pub use reaper::spawn_lease_reaper;

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    handler::Handler,
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{any, get, patch, post},
};
use factory_core::{
    AgentCli, ConfigError, FactoryConfig, MAX_CATALOG_BYTES, ProviderPlanLimits, ReleaseManifest,
    sha256,
};
use factory_store::{ServerSecretStore, SqliteStore, StoreError};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{RwLock, broadcast, watch},
    task::JoinHandle,
};

/// One SSE message. `kind` is the SSE `event:` name the Operator UI subscribes to.
#[derive(Debug, Clone, Serialize)]
pub struct ServerEvent {
    pub kind: &'static str,
    pub data: Value,
}

struct ConfigSnapshot {
    effective: Arc<FactoryConfig>,
    catalog: Option<Catalog>,
}

struct Catalog {
    body: String,
    sha256: String,
}

impl ConfigSnapshot {
    fn from_base(
        root: &std::path::Path,
        base: &str,
        shared: &FactoryConfig,
    ) -> Result<Self, ConfigError> {
        let effective = FactoryConfig::load_with_base(root, base)?;
        let body = shared.catalog_toml()?;
        if body.len() > MAX_CATALOG_BYTES {
            return Err(ConfigError::Invalid("oversized coordinator catalog".into()));
        }
        Ok(Self {
            effective: Arc::new(effective),
            catalog: Some(Catalog {
                sha256: sha256(body.as_bytes()),
                body,
            }),
        })
    }
}

const PLAN_LIMITS_POLL_INTERVAL: Duration = Duration::from_secs(300);
const PLAN_LIMITS_LEASE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct PlanLimitsSlot {
    last_checked_at: i64,
    next_due: Instant,
    in_flight: Option<(String, Instant)>,
    force_refresh: bool,
}

/// Single Coordinator clock that elects one online worker per `(provider, account_id)` to probe
/// subscription limits every 5 minutes (or immediately when an operator clicks Refresh).
#[derive(Debug, Default)]
pub(crate) struct PlanLimitsClock {
    slots: BTreeMap<(AgentCli, String), PlanLimitsSlot>,
}

impl PlanLimitsClock {
    pub(crate) fn on_heartbeat(
        &mut self,
        worker_id: &str,
        reported: Option<&[ProviderPlanLimits]>,
        now: Instant,
    ) -> Vec<AgentCli> {
        let Some(entries) = reported else {
            return Vec::new();
        };
        let mut to_probe = Vec::new();
        // Managed sessions report observed data only. Never request their credentials
        // from an idle worker. Unknown logins must refresh independently.
        for entry in entries.iter().filter(|entry| entry.instance_id.is_none()) {
            let identity = entry.account_id.clone().unwrap_or_else(|| {
                format!(
                    "{}:{}",
                    worker_id,
                    entry.pool_account_id.as_deref().unwrap_or_default()
                )
            });
            let key = (entry.provider, identity);
            let slot = self.slots.entry(key).or_insert_with(|| PlanLimitsSlot {
                last_checked_at: entry.checked_at,
                next_due: now + PLAN_LIMITS_POLL_INTERVAL,
                in_flight: None,
                force_refresh: false,
            });
            if entry.checked_at > slot.last_checked_at {
                slot.last_checked_at = entry.checked_at;
                slot.next_due = now + PLAN_LIMITS_POLL_INTERVAL;
                slot.in_flight = None;
                slot.force_refresh = false;
            }
            if let Some((_, leased_at)) = &slot.in_flight
                && now.saturating_duration_since(*leased_at) >= PLAN_LIMITS_LEASE_TIMEOUT
            {
                slot.in_flight = None;
            }
            if (slot.force_refresh || now >= slot.next_due) && slot.in_flight.is_none() {
                slot.in_flight = Some((worker_id.to_owned(), now));
                if !to_probe.contains(&entry.provider) {
                    to_probe.push(entry.provider);
                }
            }
        }
        to_probe
    }

    pub(crate) fn request_refresh(&mut self) -> usize {
        for slot in self.slots.values_mut() {
            slot.force_refresh = true;
            slot.in_flight = None;
        }
        self.slots.len()
    }
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<SqliteStore>,
    config: Arc<watch::Sender<Arc<ConfigSnapshot>>>,
    config_source: Option<Arc<config::Source>>,
    /// `<runs_dir>/<repo>-<run_id>/evidence/<file>` is served by the evidence endpoint.
    pub runs_dir: Arc<PathBuf>,
    pub server_token: Option<Arc<str>>,
    pub mode: Arc<str>,
    pub events: broadcast::Sender<ServerEvent>,
    shutdown: Arc<watch::Sender<bool>>,
    started: Instant,
    release: Option<Arc<release::Release>>,
    drain_file: Option<Arc<PathBuf>>,
    update_trigger_file: Option<Arc<PathBuf>>,
    update_trigger_last: Arc<Mutex<Option<Instant>>>,
    claim_gate: Arc<RwLock<()>>,
    plan_limits_clock: Arc<Mutex<PlanLimitsClock>>,
    local_review: Option<std::sync::Weak<(String, String)>>,
    relay_rates: Arc<Mutex<BTreeMap<String, factory_core::RateLimitSnapshot>>>,
    issues_store: Arc<Mutex<issues::IssuesStore>>,
    pub secrets: Arc<ServerSecretStore>,
    relay_client: Result<reqwest::Client, Arc<str>>,
    pub(crate) lease_tokens: Arc<providers::LeaseTokenStore>,
    pub oauth_configs: Arc<oauth::OAuthConfigMap>,
    pub(crate) auth_flows: Arc<oauth::AuthFlowStore>,
    pub(crate) oauth_refresh_locks: Arc<oauth::RefreshLockMap>,
}

fn default_secrets_dir(runs_dir: &std::path::Path) -> PathBuf {
    let base = if runs_dir.file_name().is_some_and(|name| name == "runs") {
        runs_dir.parent().unwrap_or(runs_dir)
    } else {
        runs_dir
    };
    base.join("state").join("secrets")
}

impl AppState {
    pub fn new(
        store: Arc<SqliteStore>,
        config: FactoryConfig,
        runs_dir: PathBuf,
        server_token: Option<String>,
        mode: impl Into<Arc<str>>,
    ) -> Self {
        let secrets_dir = default_secrets_dir(&runs_dir);
        let relay_client = factory_proxy::build_relay_client().map_err(|e| {
            tracing::error!(error = %e, "failed to initialize provider relay HTTP client");
            Arc::<str>::from(e.to_string())
        });
        Self {
            store,
            config: Arc::new(
                watch::channel(Arc::new(ConfigSnapshot {
                    effective: Arc::new(config),
                    catalog: None,
                }))
                .0,
            ),
            config_source: None,
            runs_dir: Arc::new(runs_dir),
            // An empty token would accept `Authorization: Bearer `.
            server_token: server_token
                .filter(|t| !t.trim().is_empty())
                .map(|t| Arc::from(t.trim())),
            mode: mode.into(),
            events: broadcast::channel(256).0,
            shutdown: Arc::new(watch::channel(false).0),
            started: Instant::now(),
            release: None,
            drain_file: None,
            update_trigger_file: None,
            update_trigger_last: Arc::default(),
            claim_gate: Arc::default(),
            plan_limits_clock: Arc::default(),
            local_review: None,
            relay_rates: Arc::default(),
            issues_store: Arc::default(),
            secrets: Arc::new(ServerSecretStore::new(secrets_dir)),
            relay_client,
            lease_tokens: Arc::default(),
            oauth_configs: Arc::new(oauth::OAuthConfigMap::from_env()),
            auth_flows: Arc::default(),
            oauth_refresh_locks: Arc::default(),
        }
    }

    pub(crate) fn relay_client(&self) -> Result<&reqwest::Client, ApiError> {
        self.relay_client.as_ref().map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "provider relay HTTP client unavailable",
            )
        })
    }

    pub(crate) fn issues_heartbeat(&self, worker_id: &str, worker_tags: &[String]) -> Vec<String> {
        let cfg = self.config();
        let Ok(mut store) = self.issues_store.lock() else {
            return Vec::new();
        };
        store.on_heartbeat(worker_id, worker_tags, &cfg.repos, Instant::now())
    }

    pub(crate) fn plan_limits_heartbeat(
        &self,
        worker_id: &str,
        reported: Option<&[ProviderPlanLimits]>,
    ) -> Vec<AgentCli> {
        let Ok(mut clock) = self.plan_limits_clock.lock() else {
            return Vec::new();
        };
        clock.on_heartbeat(worker_id, reported, Instant::now())
    }

    pub(crate) fn request_plan_limits_refresh(&self) -> usize {
        let Ok(mut clock) = self.plan_limits_clock.lock() else {
            return 0;
        };
        clock.request_refresh()
    }

    pub(crate) fn emit(&self, kind: &'static str, data: Value) {
        // No subscribers is not an error.
        let _ = self.events.send(ServerEvent { kind, data });
    }

    /// Run a blocking store call off the async executor.
    pub(crate) async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&SqliteStore) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&store))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "store task failed");
                ApiError::internal()
            })?
            .map_err(ApiError::from)
    }

    pub(crate) fn is_draining(&self) -> bool {
        self.drain_file.as_ref().is_some_and(|path| {
            // A filesystem error other than absence keeps claims paused.
            !matches!(std::fs::symlink_metadata(path.as_ref()), Err(e) if e.kind() == io::ErrorKind::NotFound)
        })
    }

    pub(crate) fn advertised_release(&self) -> Option<&ReleaseManifest> {
        self.release
            .as_ref()
            .filter(|_| !self.is_draining())
            .map(|r| &r.manifest)
    }

    fn snapshot(&self) -> Arc<ConfigSnapshot> {
        self.config.borrow().clone()
    }

    pub fn config(&self) -> Arc<FactoryConfig> {
        self.snapshot().effective.clone()
    }

    pub(crate) fn lease_ttl_sec(&self) -> u32 {
        self.config().factory.lease_ttl_sec.max(1)
    }
}

fn provider_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/worker/leases/{run_id}/credentials",
            post(providers::lease_credentials),
        )
        .route(
            "/api/v1/worker/leases/{run_id}/quota-hit",
            post(providers::lease_quota_hit),
        )
        .route(
            "/api/v1/worker/leases/{run_id}/defer-quota",
            post(providers::lease_defer_quota),
        )
        .route(
            "/api/v1/worker/proxy/{provider}/{*path}",
            any(providers::proxy_relay)
                .layer(DefaultBodyLimit::max(providers::MAX_RELAY_REQUEST_BYTES)),
        )
}

/// A local command shares the coordinator's managed connections and lease checks.
/// Only credential and relay endpoints are exposed, on an ephemeral loopback port.
pub struct LocalProviders {
    pub addr: SocketAddr,
    server: JoinHandle<io::Result<()>>,
    // A standalone gate has no queued run. Scope its authorization to this handle.
    _review: Option<Arc<(String, String)>>,
}

impl Drop for LocalProviders {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub async fn start_local_providers(
    config: FactoryConfig,
    store: Arc<SqliteStore>,
    runs_dir: PathBuf,
    server_token: String,
    review: Option<(factory_core::Uuid, String)>,
) -> Result<LocalProviders, ServerError> {
    if server_token.trim().is_empty() {
        return Err(
            io::Error::new(io::ErrorKind::InvalidInput, "missing local provider token").into(),
        );
    }
    let mut state = AppState::new(store, config, runs_dir, Some(server_token), "local");
    let review = review.map(|(id, worker)| Arc::new((id.to_string(), worker)));
    state.local_review = review.as_ref().map(Arc::downgrade);
    let router = provider_routes()
        .layer(middleware::from_fn_with_state(state.clone(), auth::guard))
        .with_state(state);
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(LocalProviders {
        addr,
        server,
        _review: review,
    })
}

pub fn build_router(state: AppState) -> Router {
    use routes::*;
    Router::new()
        .route("/", get(assets::index))
        .route("/assets/styles.css", get(assets::styles))
        .route("/assets/app.js", get(assets::app_js))
        .route("/api/v1/health", get(health))
        .route("/api/v1/system/update", post(trigger_update))
        .route("/api/v1/status", get(status))
        .route("/api/v1/release", get(release::manifest))
        .route("/api/v1/release/{version}/{asset}", get(release::asset))
        .route("/api/v1/config", get(config_catalog).put(config::save))
        .route("/api/v1/config/raw", get(config::raw))
        .route("/api/v1/config/validate", post(config::validate))
        .route("/api/v1/holdouts/{repo}", get(holdouts::get))
        .route(
            "/api/v1/providers",
            get(providers::list).post(providers::create),
        )
        .route(
            "/api/v1/providers/models",
            get(providers::list_provider_models),
        )
        .route("/api/v1/providers/auth/start", post(oauth::start))
        .route("/api/v1/providers/auth/callback", get(oauth::callback))
        .route("/api/v1/providers/auth/{flow_id}", get(oauth::status))
        .route(
            "/api/v1/providers/auth/{flow_id}/complete",
            post(oauth::complete),
        )
        .route(
            "/api/v1/providers/{id}",
            patch(providers::patch).delete(providers::delete),
        )
        .route(
            "/api/v1/providers/{id}/test",
            post(providers::test_provider),
        )
        .merge(provider_routes())
        .route(
            "/api/v1/worker/auth-jobs/claim",
            post(oauth::worker_claim_auth_job),
        )
        .route(
            "/api/v1/worker/auth-jobs/{flow_id}/url",
            post(oauth::worker_report_auth_url),
        )
        .route(
            "/api/v1/worker/auth-jobs/{flow_id}/code",
            get(oauth::worker_poll_auth_code),
        )
        .route(
            "/api/v1/worker/auth-jobs/{flow_id}/result",
            post(oauth::worker_report_auth_result),
        )
        .route("/api/v1/workers", get(workers))
        .route("/api/v1/workers/register", post(register_worker))
        .route("/api/v1/workers/{worker_id}/heartbeat", post(heartbeat))
        .route(
            "/api/v1/workers/{worker_id}/issues",
            post(issues::upload_worker_issues).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/api/v1/workers/{worker_id}/claim", post(claim))
        .route("/api/v1/runs", get(list_runs).post(create_run))
        .route("/api/v1/runs/plan", post(plan_run))
        .route("/api/v1/runs/{run_id}", get(get_run))
        .route("/api/v1/runs/{run_id}/proof", get(proof))
        .route(
            "/api/v1/runs/{run_id}/evidence/{filename}",
            get(evidence).put(
                upload_evidence.layer(DefaultBodyLimit::max(routes::MAX_EVIDENCE_BYTES as usize)),
            ),
        )
        .route(
            "/api/v1/runs/{run_id}/transcripts/{filename}",
            get(transcript).put(
                upload_transcript
                    .layer(DefaultBodyLimit::max(routes::MAX_TRANSCRIPT_BYTES as usize)),
            ),
        )
        .route("/api/v1/runs/{run_id}/events", post(append_event))
        .route("/api/v1/runs/{run_id}/turns", post(append_turn))
        .route("/api/v1/runs/{run_id}/complete", post(complete))
        .route("/api/v1/runs/{run_id}/cancel", post(cancel))
        .route("/api/v1/stats", get(stats))
        .route("/api/v1/usage", get(usage))
        .route("/api/v1/usage/rescan", post(rescan_usage))
        .route("/api/v1/limits", get(limits))
        .route("/api/v1/limits/refresh", post(refresh_limits))
        .route("/api/v1/findings", get(findings))
        .route("/api/v1/issues", get(issues::list))
        .route("/api/v1/issues/{repo}/{number}", get(issues::detail))
        .route("/api/v1/intake/{source}", post(intake::intake))
        .route("/api/v1/events/stream", get(event_stream))
        .layer(middleware::from_fn_with_state(state.clone(), auth::guard))
        .with_state(state)
}

pub struct ServerOptions {
    pub config_root: Option<PathBuf>,
    pub bind: SocketAddr,
    pub config: FactoryConfig,
    pub store: Arc<SqliteStore>,
    pub runs_dir: PathBuf,
    pub server_token: Option<String>,
    pub mode: String,
    pub reaper_interval: Duration,
    pub release_dir: Option<PathBuf>,
    pub drain_file: Option<PathBuf>,
    pub update_trigger_file: Option<PathBuf>,
    pub oauth_configs: Option<OAuthConfigMap>,
}

impl ServerOptions {
    /// Coordinator defaults: `[server].bind`, `FACTORY_SERVER_TOKEN`, reaping every heartbeat interval.
    pub fn new(config: FactoryConfig, store: Arc<SqliteStore>, runs_dir: PathBuf) -> Self {
        Self {
            config_root: None,
            bind: config.server.bind,
            reaper_interval: Duration::from_secs(config.factory.heartbeat_interval_sec.into()),
            server_token: std::env::var("FACTORY_SERVER_TOKEN").ok(),
            mode: "coordinator".into(),
            release_dir: None,
            drain_file: None,
            update_trigger_file: None,
            oauth_configs: None,
            config,
            store,
            runs_dir,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("loading coordinator catalog: {0}")]
    Config(#[from] ConfigError),
    #[error("binding {0}: {1}")]
    Bind(SocketAddr, #[source] io::Error),
    #[error("server I/O: {0}")]
    Io(#[from] io::Error),
    #[error("server task failed: {0}")]
    Join(#[from] tokio::task::JoinError),
}

pub struct ServerHandle {
    pub addr: SocketAddr,
    pub state: AppState,
    server: JoinHandle<io::Result<()>>,
    reaper: JoinHandle<()>,
    oauth_renewal: JoinHandle<()>,
    config_watch: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// Stop accepting connections and wait for in-flight credential rotations to persist.
    pub async fn shutdown(self) -> Result<(), ServerError> {
        self.state.shutdown.send_replace(true);
        self.wait().await
    }

    /// Wait until the server exits on its own (e.g. after an I/O error).
    pub async fn wait(self) -> Result<(), ServerError> {
        let result = self.server.await;
        self.state.shutdown.send_replace(true);
        self.oauth_renewal.await?;
        self.reaper.await?;
        if let Some(watcher) = self.config_watch {
            watcher.await?;
        }
        Ok(result??)
    }
}

pub async fn start_server(opts: ServerOptions) -> Result<ServerHandle, ServerError> {
    let mut state = AppState::new(
        opts.store,
        opts.config,
        opts.runs_dir,
        opts.server_token,
        opts.mode,
    );
    state.release = opts
        .release_dir
        .map(release::Release::load)
        .transpose()?
        .map(Arc::new);
    state.drain_file = opts.drain_file.map(Arc::new);
    state.update_trigger_file = opts.update_trigger_file.map(Arc::new);
    if let Some(oauth_configs) = opts.oauth_configs {
        state.oauth_configs = Arc::new(oauth_configs);
    }
    if let Some(root) = opts.config_root {
        state.secrets = Arc::new(ServerSecretStore::new(root.join("state").join("secrets")));
        let allow_writes = opts.bind.ip().is_loopback() || state.server_token.is_some();
        let source = Arc::new(config::Source::new(root, allow_writes));
        source.reload(&state)?;
        state.config_source = Some(source);
    }
    let listener = TcpListener::bind(opts.bind)
        .await
        .map_err(|e| ServerError::Bind(opts.bind, e))?;
    let addr = listener.local_addr()?;
    warn_if_exposed(addr, state.server_token.is_some());
    let reaper = spawn_lease_reaper(
        state.store.clone(),
        opts.reaper_interval,
        state.events.clone(),
        state.shutdown.subscribe(),
    );
    let mut stop = state.shutdown.subscribe();
    let oauth_renewal = tokio::spawn(oauth::renewal_loop(state.clone(), Duration::from_secs(60)));
    let config_watch = state.config_source.clone().map(|source| {
        let state = state.clone();
        let mut shutdown = state.shutdown.subscribe();
        tokio::spawn(async move {
            let mut warned = false;
            loop {
                tokio::select! {
                    _ = shutdown.wait_for(|stop| *stop) => break,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                let source = source.clone();
                let state = state.clone();
                match tokio::task::spawn_blocking(move || source.reload(&state)).await {
                    Ok(Ok(())) => warned = false,
                    _ if !warned => {
                        tracing::warn!(
                            "coordinator config reload failed; retaining previous configuration"
                        );
                        warned = true;
                    }
                    _ => {}
                }
            }
        })
    });
    let router = build_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = stop.wait_for(|v| *v).await;
            })
            .await
    });
    tracing::info!(%addr, "factory coordinator listening");
    Ok(ServerHandle {
        addr,
        state,
        server,
        reaper,
        oauth_renewal,
        config_watch,
    })
}

/// JSON error body `{ "error": "<message>" }` (read by `ui/app.js` as `errJson.error`).
#[derive(Debug)]
pub(crate) struct ApiError(pub StatusCode, pub String);

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self(status, message.into())
    }
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }
    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }
    pub(crate) fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::LostLease => Self::new(StatusCode::CONFLICT, e.to_string()),
            StoreError::UnknownWorker => Self::not_found(e.to_string()),
            StoreError::Invalid(message) => Self::bad_request(message),
            other => {
                tracing::error!(error = %other, "store failure");
                Self::internal()
            }
        }
    }
}
