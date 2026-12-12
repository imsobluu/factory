use crate::{ServerHandle, ServerOptions, start_server};
use factory_core::{FactoryConfig, sha256};
use factory_store::SqliteStore;
use reqwest::{Client, Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    sync::Arc,
    time::Duration,
};

const BASE: &str = include_str!("../../../../factory.toml");
const FIXTURE_BEARER: &str = "config-editor-fixture";

struct Fixture {
    root: tempfile::TempDir,
    server: ServerHandle,
    http: Client,
}

impl Fixture {
    async fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("factory.toml"), BASE).unwrap();
        let store = SqliteStore::open(root.path().join("state.db")).unwrap();
        let server = start_server(ServerOptions {
            config_root: Some(root.path().to_owned()),
            config: FactoryConfig::parse(BASE, None).unwrap(),
            bind: "127.0.0.1:0".parse().unwrap(),
            store: Arc::new(store),
            runs_dir: root.path().join("runs"),
            server_token: Some(FIXTURE_BEARER.into()),
            mode: "coordinator".into(),
            reaper_interval: Duration::from_secs(1),
            release_dir: None,
            drain_file: None,
            update_trigger_file: None,
            oauth_configs: None,
            poll_provider_limits: true,
        })
        .await
        .unwrap();
        Self {
            root,
            server,
            http: Client::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}/api/v1/config{path}", self.server.addr)
    }

    fn req(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, self.url(path))
            .bearer_auth(FIXTURE_BEARER)
    }

    fn put(&self, tag: &str, draft: &str) -> RequestBuilder {
        self.req(Method::PUT, "")
            .header(header::IF_MATCH, tag)
            .json(&json!({ "toml": draft }))
    }

    async fn validate(&self, draft: &str) -> Value {
        self.req(Method::POST, "/validate")
            .json(&json!({ "toml": draft }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn raw(&self) -> (String, Value) {
        let response = self
            .req(Method::GET, "/raw")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let version = response.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        (version, response.json().await.unwrap())
    }
}

#[tokio::test]
async fn saves_once_for_two_tabs_and_publishes_to_the_fleet_immediately() {
    let fixture = Fixture::start().await;
    let root = fixture.root.path();
    let target = root.join("factory.toml");
    let backup = root.join("factory.toml.bak");
    let (version, raw) = fixture.raw().await;
    assert_eq!(raw, json!({ "toml": BASE, "writable": true }));
    assert_eq!(version, format!("\"{}\"", sha256(BASE.as_bytes())));
    let catalog = fixture.req(Method::GET, "").send().await.unwrap();
    let catalog_tag = catalog.headers()[header::ETAG].clone();
    let draft = BASE.replace("Coordinator-Linux-ARM64", "Edited fixture");
    assert_ne!(draft, BASE);
    assert_eq!(
        fixture.validate(&draft).await,
        json!({"valid": true, "errors": []})
    );
    assert_eq!(fs::read_to_string(&target).unwrap(), BASE);
    assert!(!backup.exists());
    let no_tag = fixture
        .req(Method::PUT, "")
        .json(&json!({ "toml": draft }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_tag.status(), StatusCode::PRECONDITION_REQUIRED);
    let wildcard = fixture.put("*", &draft).send().await.unwrap();
    assert_eq!(wildcard.status(), StatusCode::PRECONDITION_FAILED);
    let unauthorized = fixture
        .http
        .put(fixture.url(""))
        .header(header::IF_MATCH, &version)
        .json(&json!({ "toml": draft }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    let (first, second) = tokio::join!(
        fixture.put(&version, &draft).send(),
        fixture.put(&version, &draft).send()
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    let saved = match (first.status(), second.status()) {
        (StatusCode::OK, StatusCode::PRECONDITION_FAILED) => first,
        (StatusCode::PRECONDITION_FAILED, StatusCode::OK) => second,
        pair => panic!("unexpected concurrent save statuses: {pair:?}"),
    };
    let new_version = saved.headers()[header::ETAG].clone();
    assert_ne!(new_version, version);
    assert_eq!(saved.json::<Value>().await.unwrap()["toml"], draft);
    assert_eq!(fs::read_to_string(&target).unwrap(), draft);
    assert_eq!(fs::read_to_string(&backup).unwrap(), BASE);
    for file in [&target, &backup] {
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(fs::read_dir(root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".factory-config-")
    }));
    assert_eq!(
        fixture.server.state.config().fleet.devices["oracle-arm64"].label,
        "Edited fixture"
    );
    let catalog = fixture
        .req(Method::GET, "")
        .header(header::IF_NONE_MATCH, &catalog_tag)
        .send()
        .await
        .unwrap();
    assert_eq!(catalog.status(), StatusCode::OK);
    let tag = catalog.headers()[header::ETAG].clone();
    assert_ne!(tag, catalog_tag);
    let body = catalog.text().await.unwrap();
    assert_eq!(tag, format!("\"{}\"", sha256(body.as_bytes())));
    assert!(body.contains("Edited fixture"));
    assert_eq!(fixture.raw().await.0, new_version);
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rejects_invalid_values_downgrades_protected_paths_and_credential_material() {
    let fixture = Fixture::start().await;
    let (version, _) = fixture.raw().await;
    let dotted_marker = concat!("fixture.", "ya29", ".sample-value");
    let cases = [
        (format!("broken = ]\n{BASE}"), None),
        (format!("unknown = false\n{BASE}"), None),
        (
            BASE.replace("default_timeout_sec = 300", "default_timeout_sec = 0"),
            Some("review.default_timeout_sec"),
        ),
        (
            format!("{BASE}\n[[builder.routes]]\nrepo = 'missing-fixture'\n"),
            Some("builder.routes.*.repo"),
        ),
        (
            format!("{BASE}\n[[builder.routes]]\nunknown = true\n"),
            None,
        ),
        (
            BASE.replacen("max_concurrency = 2", "max_concurrency = 0", 1),
            Some("fleet.devices.*.max_concurrency"),
        ),
        (
            BASE.replacen("tags = [", "tags = ['invalid tag',", 1),
            Some("fleet.devices.*.tags"),
        ),
        (
            BASE.replacen("ui_globs = [", "ui_globs = ['[',", 1),
            Some("repos.*.ui_globs / security_globs"),
        ),
        (
            BASE.replace("\"strict\"", "\"disabled\""),
            Some("factory.sandbox_mode"),
        ),
        (
            BASE.replace("holdouts_dir = ", "holdouts_dir = 'another-fixture' # "),
            Some("factory.holdouts_dir"),
        ),
        (
            BASE.replace("path = ", "path = 'another-fixture' # "),
            Some("repos.*.path"),
        ),
        (format!("{BASE}\n# {dotted_marker}\n"), None),
        (
            format!("{BASE}\n# fixture.webhook_secret = 'placeholder'\n"),
            None,
        ),
    ];
    for (draft, field) in cases {
        assert_ne!(draft, BASE);
        let validation = fixture.validate(&draft).await;
        assert_eq!(validation["valid"], false, "{validation}");
        let error = &validation["errors"][0];
        if let Some(field) = field {
            assert_eq!(error["field"], field, "{validation}");
        } else if draft.starts_with("broken") || draft.starts_with("unknown") {
            assert_eq!(error["line"], 1);
            assert!(error["column"].is_number());
        }
        let response = fixture.put(&version, &draft).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!response.text().await.unwrap().contains(dotted_marker));
    }
    assert_eq!(fixture.raw().await.0, version);
    assert!(!fixture.root.path().join("factory.toml.bak").exists());
    fixture.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn disk_edits_win_and_read_only_or_symlinked_files_are_never_replaced() {
    let fixture = Fixture::start().await;
    let target = fixture.root.path().join("factory.toml");
    let (old_version, _) = fixture.raw().await;
    let outside_edit = BASE.replace("holdouts_dir = ", "holdouts_dir = 'host-fixture' # ");
    fs::write(&target, &outside_edit).unwrap();
    let (version, _) = fixture.raw().await;
    assert_ne!(old_version, version);
    assert_eq!(
        fixture
            .put(&old_version, BASE)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(
        fixture.put(&version, BASE).send().await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
    assert_eq!(fixture.raw().await.1["writable"], false);
    assert_eq!(
        fixture
            .put(&version, &outside_edit)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let other = fixture.root.path().join("other-fixture.toml");
    fs::rename(&target, &other).unwrap();
    symlink(&other, &target).unwrap();
    assert_eq!(
        fixture
            .req(Method::GET, "/raw")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        fixture.put(&version, BASE).send().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(fs::read_to_string(&other).unwrap(), outside_edit);
    assert!(!fixture.root.path().join("factory.toml.bak").exists());
    fixture.server.shutdown().await.unwrap();
}
