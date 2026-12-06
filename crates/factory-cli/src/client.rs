use crate::{Local, Result};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, header},
};
use reqwest::{Client, Method, Url};
use serde_json::Value;
use std::time::Duration;
use tower::ServiceExt;

pub enum Api {
    Embedded(Router),
    Remote {
        url: Url,
        client: Client,
        token: Option<String>,
    },
}
impl Api {
    pub fn new(local: Option<&Local>, server: Option<&str>, token: Option<String>) -> Result<Self> {
        if let Some(server) = server {
            let mut url = Url::parse(server)?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err("invalid coordinator URL".into());
            }
            url.path_segments_mut()
                .map_err(|_| "invalid coordinator URL")?
                .pop_if_empty()
                .push("");
            return Ok(Self::Remote {
                url,
                client: Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(30))
                    .build()?,
                token,
            });
        }
        let local = local.ok_or("missing local configuration")?;
        let state = factory_server::AppState::new(
            local.store(false)?,
            local.config.clone(),
            local.root.join("runs"),
            None,
            "local",
        );
        Ok(Self::Embedded(factory_server::build_router(state)))
    }
    pub async fn call(
        &self,
        route: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        let base = match self {
            Self::Embedded(_) => Url::parse("http://localhost/")?,
            Self::Remote { url, .. } => url.clone(),
        };
        let mut url = base.join(&format!("api/v1/{route}"))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        let (status, bytes) = match self {
            Self::Remote { client, token, .. } => {
                let mut req = client.request(method, url);
                if let Some(token) = token {
                    req = req.bearer_auth(token);
                }
                if let Some(body) = body {
                    req = req.json(&body);
                }
                let res = req.send().await?;
                (res.status(), res.bytes().await?)
            }
            Self::Embedded(router) => {
                let req = Request::builder()
                    .method(method)
                    .uri(
                        url.as_str()
                            .strip_prefix("http://localhost")
                            .ok_or("invalid local URI")?,
                    )
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(match body {
                        Some(v) => Body::from(serde_json::to_vec(&v)?),
                        None => Body::empty(),
                    })?;
                let res = router.clone().oneshot(req).await?;
                (res.status(), to_bytes(res.into_body(), 64 << 20).await?)
            }
        };
        let parsed: Value = serde_json::from_slice(&bytes)?;
        if !status.is_success() {
            return Err(format!(
                "coordinator {status}: {}",
                parsed["error"].as_str().unwrap_or("request failed")
            )
            .into());
        }
        Ok(parsed)
    }
}
