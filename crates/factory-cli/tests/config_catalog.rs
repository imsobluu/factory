use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use factory_core::{FactoryConfig, WorkerRegistration, build_id, sha256};
use factory_store::SqliteStore;
use factory_worker::{RemoteWorkerConfig, run_remote_worker};
use serde_json::{Value, json};
use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Default)]
struct CatalogFixture {
    body: String,
    registrations: Vec<WorkerRegistration>,
    claims: Vec<String>,
    fetches: usize,
}

type SharedFixture = Arc<Mutex<CatalogFixture>>;

async fn get_catalog(State(fixture): State<SharedFixture>) -> String {
    let mut fixture = fixture.lock().unwrap();
    fixture.fetches += 1;
    fixture.body.clone()
}

async fn register(State(fixture): State<SharedFixture>, Json(reg): Json<WorkerRegistration>) {
    fixture.lock().unwrap().registrations.push(reg);
}

async fn heartbeat(State(fixture): State<SharedFixture>) -> Json<Value> {
    let digest = sha256(fixture.lock().unwrap().body.as_bytes());
    Json(json!({
        "leases": [], "lost_run_ids": [], "lease_ttl_sec": 90, "config_sha256": digest,
    }))
}

async fn claim(State(fixture): State<SharedFixture>, Json(request): Json<Value>) -> StatusCode {
    fixture
        .lock()
        .unwrap()
        .claims
        .push(request["config_sha256"].as_str().unwrap().into());
    StatusCode::NO_CONTENT
}

async fn wait_for(fixture: &SharedFixture, predicate: impl Fn(&CatalogFixture) -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if predicate(&fixture.lock().unwrap()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("worker should observe catalog update");
}

#[tokio::test]
async fn worker_updates_registration_and_rejects_malformed_remote_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let base = include_str!("../../../factory.toml");
    let config = FactoryConfig::parse(base, None).unwrap();
    let device = "\n[fleet.devices.fixture-worker]\nlabel = 'Fixture'\nos = 'linux'\narch = 'x86_64'\nrole = 'worker'\ntags = ['initial-tag']\nmax_concurrency = 3\n";
    let initial = format!("{base}{device}");
    let first = sha256(initial.as_bytes());
    let fixture = Arc::new(Mutex::new(CatalogFixture {
        body: initial.clone(),
        ..Default::default()
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/api/v1/config", get(get_catalog))
        .route("/api/v1/workers/register", post(register))
        .route("/api/v1/workers/fixture-worker/heartbeat", post(heartbeat))
        .route("/api/v1/workers/fixture-worker/claim", post(claim))
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    fs::write(
        dir.path().join("factory.local.toml"),
        "[fleet.devices.fixture-worker]\nlabel = 'Local label'",
    )
    .unwrap();
    let store = Arc::new(SqliteStore::open(dir.path().join("worker.db")).unwrap());
    let (stop, mut stopped) = watch::channel(false);
    let worker = tokio::spawn(run_remote_worker(
        RemoteWorkerConfig {
            server: server_url,
            token: None,
            worker_id: "fixture-worker".into(),
            factory_root: dir.path().into(),
            config: Arc::new(config),
            poll_interval: Duration::from_millis(40),
            upgrade_executable: None,
            extra_tags: vec!["cli-tag".into()],
            health_bind: None,
        },
        store,
        async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        },
    ));
    wait_for(&fixture, |state| state.claims.contains(&first)).await;
    let fetches = {
        let mut state = fixture.lock().unwrap();
        assert_eq!(state.registrations[0].max_concurrency, 1);
        let reg = state.registrations.last().unwrap();
        assert_eq!(reg.label, "Local label");
        assert_eq!(reg.max_concurrency, 3);
        assert!(reg.tags.contains(&"initial-tag".into()));
        assert!(reg.tags.contains(&"cli-tag".into()));
        assert_eq!(state.fetches, 1);
        state.body = "version = 999".into();
        state.fetches
    };
    wait_for(&fixture, |state| state.fetches >= fetches + 2).await;
    let updated = initial
        .replace("initial-tag", "new-tag")
        .replace("max_concurrency = 3", "max_concurrency = 1");
    let latest = sha256(updated.as_bytes());
    {
        let mut state = fixture.lock().unwrap();
        assert_eq!(state.registrations.len(), 2);
        assert!(state.claims.iter().all(|sha| sha == &first));
        state.body = updated;
    }
    wait_for(&fixture, |state| state.claims.contains(&latest)).await;
    {
        let state = fixture.lock().unwrap();
        assert_eq!(state.registrations.len(), 3);
        assert!(
            state
                .registrations
                .iter()
                .all(|reg| reg.build_id.as_deref() == Some(build_id()))
        );
        let reg = state.registrations.last().unwrap();
        assert_eq!(reg.label, "Local label");
        assert_eq!(reg.max_concurrency, 1);
        assert!(reg.tags.contains(&"new-tag".into()));
        assert!(!reg.tags.contains(&"initial-tag".into()));
    }
    let fetches = fixture.lock().unwrap().fetches;
    fs::write(
        dir.path().join("factory.local.toml"),
        "[fleet.devices.fixture-worker]\nlabel = 'Updated local label'\nmax_concurrency = 2",
    )
    .unwrap();
    wait_for(&fixture, |state| {
        state
            .registrations
            .last()
            .is_some_and(|reg| reg.label == "Updated local label")
    })
    .await;
    {
        let state = fixture.lock().unwrap();
        assert_eq!(state.fetches, fetches);
        assert_eq!(state.registrations.last().unwrap().max_concurrency, 2);
    }
    stop.send_replace(true);
    worker.await.unwrap().unwrap();
    server.abort();
}
