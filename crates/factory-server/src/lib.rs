//! Coordinator HTTP/SSE server: run queue, TTL leases, webhook intake and the embedded Proof UI.
mod assets;
mod auth;
mod config;
mod holdouts;
mod intake;
mod reaper;
mod release;
mod routes;
#[cfg(test)]
mod tests;

pub use auth::warn_if_exposed;
pub use reaper::spawn_lease_reaper;

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    handler::Handler,
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use factory_core::{ConfigError, FactoryConfig, MAX_CATALOG_BYTES, ReleaseManifest, sha256};
use factory_store::{SqliteStore, StoreError};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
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
    claim_gate: Arc<RwLock<()>>,
}

impl AppState {
    pub fn new(
        store: Arc<SqliteStore>,
        config: FactoryConfig,
        runs_dir: PathBuf,
        server_token: Option<String>,
        mode: impl Into<Arc<str>>,
    ) -> Self {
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
            claim_gate: Arc::default(),
        }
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

pub fn build_router(state: AppState) -> Router {
    use routes::*;
    Router::new()
        .route("/", get(assets::index))
        .route("/assets/styles.css", get(assets::styles))
        .route("/assets/app.js", get(assets::app_js))
        .route("/api/v1/health", get(health))
        .route("/api/v1/status", get(status))
        .route("/api/v1/release", get(release::manifest))
        .route("/api/v1/release/{version}/{asset}", get(release::asset))
        .route("/api/v1/config", get(config_catalog).put(config::save))
        .route("/api/v1/config/raw", get(config::raw))
        .route("/api/v1/config/validate", post(config::validate))
        .route("/api/v1/holdouts/{repo}", get(holdouts::get))
        .route("/api/v1/workers", get(workers))
        .route("/api/v1/workers/register", post(register_worker))
        .route("/api/v1/workers/{worker_id}/heartbeat", post(heartbeat))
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
        .route("/api/v1/findings", get(findings))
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
    config_watch: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// Stop accepting connections, end SSE streams and the reaper, then wait for both tasks.
    pub async fn shutdown(self) -> Result<(), ServerError> {
        self.state.shutdown.send_replace(true);
        self.reaper.await?;
        if let Some(watcher) = self.config_watch {
            watcher.await?;
        }
        Ok(self.server.await??)
    }

    /// Wait until the server exits on its own (e.g. after an I/O error).
    pub async fn wait(self) -> Result<(), ServerError> {
        Ok(self.server.await??)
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
    if let Some(root) = opts.config_root {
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
