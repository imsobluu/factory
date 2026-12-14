use super::*;
use factory_core::*;
use reqwest::{Client, StatusCode as Status};
use serde_json::{Value, json};
use std::{fs, path::Path, time::Duration};
use tempfile::TempDir;

struct Fx {
    dir: TempDir,
    base: String,
    http: Client,
    token: Option<String>,
    configured_devices: usize,
    configured_repos: usize,
    handle: Option<ServerHandle>,
}

impl Fx {
    async fn start(token: Option<&str>, tweak: impl FnOnce(&mut FactoryConfig)) -> Self {
        Self::start_with_release(token, tweak, false).await
    }

    async fn start_with_release(
        token: Option<&str>,
        tweak: impl FnOnce(&mut FactoryConfig),
        with_release: bool,
    ) -> Self {
        Self::start_full(token, tweak, with_release, None, true).await
    }

    async fn start_with_oauth(token: Option<&str>, oauth_configs: OAuthConfigMap) -> Self {
        Self::start_full(token, |_| {}, false, Some(oauth_configs), true).await
    }

    async fn start_full(
        token: Option<&str>,
        tweak: impl FnOnce(&mut FactoryConfig),
        with_release: bool,
        oauth_configs: Option<OAuthConfigMap>,
        poll_provider_limits: bool,
    ) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = SqliteStore::open(dir.path().join("state.db")).expect("store");
        let runs_dir = dir.path().join("runs");
        fs::create_dir_all(&runs_dir).expect("runs dir");
        let mut config =
            FactoryConfig::parse(include_str!("../../../factory.toml"), None).expect("config");
        config.factory.holdouts_dir = dir.path().canonicalize().unwrap().join("holdouts");
        tweak(&mut config);
        let configured_devices = config.fleet.devices.len();
        let configured_repos = config.repos.len();
        let release_dir = with_release.then(|| {
            let mut sums = String::new();
            for name in RELEASE_ASSETS {
                fs::write(dir.path().join(name), name).unwrap();
                sums.push_str(&format!("{}  {name}\n", sha256(name.as_bytes())));
            }
            fs::write(dir.path().join("SHA256SUMS"), sums).unwrap();
            dir.path().to_owned()
        });
        let handle = start_server(ServerOptions {
            config_root: None,
            bind: "127.0.0.1:0".parse().expect("addr"),
            config,
            store: Arc::new(store),
            runs_dir,
            server_token: token.map(Into::into),
            mode: "coordinator".into(),
            reaper_interval: Duration::from_millis(100),
            release_dir,
            drain_file: with_release.then(|| dir.path().join("drain")),
            update_trigger_file: None,
            oauth_configs,
            poll_provider_limits,
        })
        .await
        .expect("start server");
        Self {
            base: format!("http://{}", handle.addr),
            dir,
            http: Client::new(),
            token: token.map(Into::into),
            configured_devices,
            configured_repos,
            handle: Some(handle),
        }
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let r = self.http.request(method, format!("{}{path}", self.base));
        match &self.token {
            Some(t) => r.bearer_auth(t),
            None => r,
        }
    }

    async fn get(&self, path: &str) -> (Status, Value) {
        let resp = self
            .req(reqwest::Method::GET, path)
            .send()
            .await
            .expect("send");
        (resp.status(), resp.json().await.unwrap_or(Value::Null))
    }

    async fn post(&self, path: &str, body: Value) -> (Status, Value) {
        let resp = self
            .req(reqwest::Method::POST, path)
            .json(&body)
            .send()
            .await
            .expect("send");
        (resp.status(), resp.json().await.unwrap_or(Value::Null))
    }

    async fn enqueue(&self, body: Value) -> Value {
        let (status, run) = self.post("/api/v1/runs", body).await;
        assert_eq!(status, Status::CREATED, "{run}");
        run
    }

    async fn register(&self, id: &str, tags: &[&str]) {
        let (status, body) = self
            .post(
                "/api/v1/workers/register",
                json!({
                    "worker_id": id, "label": id, "t3_environment_id": null, "os": "macos",
                    "arch": "arm64", "tags": tags, "max_concurrency": 2,
                }),
            )
            .await;
        assert_eq!(status, Status::OK, "{body}");
    }

    async fn stop(mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown().await.expect("clean shutdown");
        }
    }
}

#[tokio::test]
async fn limits_rejects_worker_accounts_and_preserves_active_budgets_and_spend() {
    let fx = Fx::start(Some("fixture-token"), |_| {}).await;
    let path = "/api/v1/limits";
    assert_eq!(
        fx.http
            .get(format!("{}{path}", fx.base))
            .send()
            .await
            .unwrap()
            .status(),
        Status::UNAUTHORIZED
    );
    let (status, empty) = fx.get(path).await;
    assert_eq!(status, Status::OK);
    assert!(empty.get("workers").is_none());
    assert_eq!(empty["managed_only"], true);
    assert_eq!(empty["provider_instances"], json!([]));
    assert_eq!(empty["active_runs"], json!([]));
    assert_eq!(empty["burn"]["cost_24h_usd"], 0.0);
    assert!(empty.get("providers").is_none());

    fx.register("macbook-pro", &["rust", "os:macos"]).await;
    fx.register("fixture-peer", &[]).await;
    let beat = "/api/v1/workers/macbook-pro/heartbeat";
    assert_eq!(
        fx.post(beat, json!({"accounts":[]})).await.0,
        Status::BAD_REQUEST
    );
    let (status, reply) = fx.post(beat, json!({})).await;
    assert_eq!(status, Status::OK);
    assert!(reply.get("account_telemetry").is_none());
    assert!(reply.get("probe_plan_limits").is_none());
    assert_eq!(reply["managed_telemetry"], true);
    let run = fx.enqueue(json!({
        "repo": "factory", "task": "Fixture task", "blueprint": "feature", "max_budget_usd": 5.0,
    })).await;
    let (status, claim) = fx
        .post("/api/v1/workers/macbook-pro/claim", json!({}))
        .await;
    assert_eq!(status, Status::OK, "{claim}");
    let lease = &claim["lease"];
    let run_id = run["run_id"].as_str().unwrap();
    for (cli, usd) in [(AgentCli::Codex, 1.25), (AgentCli::Claude, 0.5)] {
        let turn = Turn {
            account_id: None,
            turn_id: Uuid::new_v4(),
            role: TurnRole::Builder,
            cli,
            model: "fixture".into(),
            effort: None,
            verdict: None,
            usage: UsageMetrics {
                cost_usd: usd,
                ..Default::default()
            },
        };
        let (status, body) = fx
            .post(
                &format!("/api/v1/runs/{run_id}/turns"),
                json!({
                    "lease": lease, "turn": turn, "findings": []
                }),
            )
            .await;
        assert_eq!(status, Status::OK, "{body}");
    }
    // An invalid telemetry sample must not replace valid data or disrupt lease renewal.
    let (status, renewed) = fx
        .post(
            beat,
            json!({
                "leases":[lease], "plan_limits":[{"provider":"codex", "instance_id":"invalid/account"}]
            }),
        )
        .await;
    assert_eq!(status, Status::OK);
    assert_eq!(renewed["leases"].as_array().unwrap().len(), 1);
    let (_, report) = fx.get(path).await;
    assert_eq!(report["provider_instances"], json!([]));
    assert_eq!(
        report["active_runs"][0],
        json!({
            "run_id":run_id, "repo":"factory", "worker_id":"macbook-pro", "spent_usd":1.75, "cap_usd":5.0
        })
    );
    assert_eq!(
        report["burn"],
        json!({"cost_24h_usd":1.75,"cost_7d_usd":1.75})
    );
    fx.stop().await;
}

#[tokio::test]
async fn coordinator_claims_apply_weights_load_and_heartbeat_pressure() {
    let fx = Fx::start(None, |cfg| {
        cfg.factory.scheduling.max_mem_usage_pct = 75;
        cfg.factory.scheduling.min_free_disk_pct = 20;
        cfg.fleet.devices.get_mut("macbook-pro").unwrap().weight = 3.try_into().unwrap();
    })
    .await;
    let enqueue = |task| fx.enqueue(json!({"repo": "factory", "task": task}));
    let oracle = "/api/v1/workers/oracle-arm64/claim";
    let mac = "/api/v1/workers/macbook-pro/claim";

    fx.register("oracle-arm64", &["rust"]).await;
    let offline = enqueue("preferred workstation offline").await;
    let (status, claim) = fx.post(oracle, json!({})).await;
    assert_eq!(status, Status::OK);
    assert_eq!(claim["lease"]["run_id"], offline["run_id"]);
    let cancel = format!(
        "/api/v1/runs/{}/cancel",
        offline["run_id"].as_str().unwrap()
    );
    assert_eq!(fx.post(&cancel, Value::Null).await.0, Status::OK);

    fx.register("macbook-pro", &["rust"]).await;
    let preferred = enqueue("prefer the higher weight at equal utilization").await;
    assert_eq!(fx.post(oracle, json!({})).await.0, Status::NO_CONTENT);
    let (status, claim) = fx.post(mac, json!({"tags": ["rust"]})).await;
    assert_eq!(status, Status::OK);
    let mac_lease = &claim["lease"];
    assert_eq!(mac_lease["run_id"], preferred["run_id"]);

    let next = enqueue("give the next run to the idle worker").await;
    let ((mac_status, _), (oracle_status, claim)) =
        tokio::join!(fx.post(mac, json!({})), fx.post(oracle, json!({})),);
    assert_eq!(mac_status, Status::NO_CONTENT);
    assert_eq!(oracle_status, Status::OK);
    assert_eq!(claim["lease"]["run_id"], next["run_id"]);

    let heartbeat = |used, free| {
        fx.post(
            "/api/v1/workers/macbook-pro/heartbeat",
            json!({
                "leases": [mac_lease],
                "resources": {
                    "cpu_cores": 8, "mem_used_bytes": used, "mem_total_bytes": 100,
                    "disk_free_bytes": free, "disk_total_bytes": 100
                }
            }),
        )
    };
    let memory = enqueue("defer the preferred worker under memory pressure").await;
    assert_eq!(fx.post(oracle, json!({})).await.0, Status::NO_CONTENT);
    let (status, beat) = heartbeat(76, 20).await;
    assert_eq!(status, Status::OK);
    assert_eq!(beat["leases"][0]["token"], mac_lease["token"]);
    assert_eq!(fx.post(mac, json!({})).await.0, Status::NO_CONTENT);
    let (status, claim) = fx.post(oracle, json!({})).await;
    assert_eq!(status, Status::OK);
    assert_eq!(claim["lease"]["run_id"], memory["run_id"]);

    let disk = enqueue("defer new work until there is space").await;
    assert_eq!(heartbeat(75, 19).await.0, Status::OK);
    assert_eq!(fx.post(mac, json!({})).await.0, Status::NO_CONTENT);
    assert_eq!(heartbeat(75, 20).await.0, Status::OK);
    let (status, claim) = fx.post(mac, json!({})).await;
    assert_eq!(status, Status::OK);
    assert_eq!(claim["lease"]["run_id"], disk["run_id"]);
    fx.stop().await;
}

#[tokio::test]
async fn sibling_heartbeat_pauses_pull_claims_and_reports_the_source() {
    let fx = Fx::start(None, |cfg| {
        for id in ["windows-laptop", "linux-workstation"] {
            cfg.fleet.devices.get_mut(id).unwrap().host_group = Some("desktop".into());
        }
        cfg.factory
            .scheduling
            .host_groups
            .insert("desktop".into(), 3.try_into().unwrap());
        cfg.factory.scheduling.max_mem_usage_pct = 75;
        cfg.factory.scheduling.min_free_disk_pct = 20;
    })
    .await;
    let windows = "windows-laptop";
    let linux = "linux-workstation";
    let linux_claim = "/api/v1/workers/linux-workstation/claim";
    fx.register(windows, &["rust"]).await;
    let mut leases = Vec::new();
    for task in ["first Windows job", "second Windows job"] {
        fx.enqueue(json!({"repo": "factory", "task": task})).await;
        let (status, claim) = fx
            .post("/api/v1/workers/windows-laptop/claim", json!({}))
            .await;
        assert_eq!(status, Status::OK);
        leases.push(claim["lease"].clone());
    }
    fx.register(linux, &["rust"]).await;
    let pending = fx
        .enqueue(json!({"repo": "factory", "task": "queued sibling job"}))
        .await;
    let heartbeat = |used, free| {
        fx.post(
            "/api/v1/workers/windows-laptop/heartbeat",
            json!({
                "leases": leases,
                "resources": {
                    "cpu_cores": 8, "mem_used_bytes": used, "mem_total_bytes": 100,
                    "disk_free_bytes": free, "disk_total_bytes": 100
                }
            }),
        )
    };
    for (used, free, resource) in [(76, 20, "memory"), (75, 19, "disk")] {
        let (status, beat) = heartbeat(used, free).await;
        assert_eq!(status, Status::OK);
        assert_eq!(beat["leases"].as_array().unwrap().len(), 2);
        assert_eq!(fx.post(linux_claim, json!({})).await.0, Status::NO_CONTENT);
        let (status, workers) = fx.get("/api/v1/workers").await;
        assert_eq!(status, Status::OK);
        let sibling = workers
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["worker_id"] == linux)
            .unwrap();
        assert_eq!(sibling["host_group"], "desktop");
        assert_eq!(sibling["resources"], Value::Null);
        assert_eq!(sibling["status"], "online");
        assert_eq!(
            sibling["resource_pressure"],
            json!({"resource": resource, "worker_id": windows})
        );
    }

    assert_eq!(heartbeat(75, 20).await.0, Status::OK);
    let (status, claim) = fx.post(linux_claim, json!({})).await;
    assert_eq!(status, Status::OK);
    assert_eq!(claim["lease"]["run_id"], pending["run_id"]);
    let (_, workers) = fx.get("/api/v1/workers").await;
    let sibling = workers
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["worker_id"] == linux)
        .unwrap();
    assert_eq!(sibling.get("resource_pressure"), Some(&Value::Null));
    fx.stop().await;
}

#[tokio::test]
async fn embedded_ui_assets_have_exact_types_and_security_headers() {
    let fx = Fx::start(Some("tok"), |_| {}).await;
    for (path, ctype, body) in [
        ("/", "text/html; charset=utf-8", assets_len("index.html")),
        (
            "/assets/styles.css",
            "text/css; charset=utf-8",
            assets_len("styles.css"),
        ),
        (
            "/assets/app.js",
            "application/javascript; charset=utf-8",
            assets_len("app.js"),
        ),
    ] {
        // No bearer token: the browser must be able to load the token prompt.
        let resp = fx
            .http
            .get(format!("{}{path}", fx.base))
            .send()
            .await
            .expect("send");
        assert_eq!(resp.status(), Status::OK, "{path}");
        let h = resp.headers().clone();
        assert_eq!(h["content-type"], ctype);
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["referrer-policy"], "no-referrer");
        let csp = h["content-security-policy"].to_str().expect("csp");
        assert!(csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"));
        assert_eq!(resp.bytes().await.expect("body").len(), body);
    }
    fx.stop().await;
}

fn assets_len(name: &str) -> usize {
    let path = Path::new(match name {
        "index.html" => env!("FACTORY_UI_INDEX"),
        "styles.css" => env!("FACTORY_UI_STYLES"),
        "app.js" => env!("FACTORY_UI_APP"),
        _ => panic!("unknown UI asset: {name}"),
    });
    fs::read(path).expect("ui asset").len()
}

#[tokio::test]
async fn bearer_token_guards_api_but_not_health() {
    let fx = Fx::start(Some("s3cret-token"), |_| {}).await;
    let url = |p: &str| format!("{}{p}", fx.base);

    let resp = fx
        .http
        .get(url("/api/v1/status"))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::UNAUTHORIZED);
    assert_eq!(resp.headers()["www-authenticate"], "Bearer");
    let body: Value = resp.json().await.expect("json");
    assert!(body["error"].is_string());
    let usage = fx.http.get(url("/api/v1/usage")).send().await.unwrap();
    assert_eq!(usage.status(), Status::UNAUTHORIZED);

    for bad in ["wrong-token", "s3cret-toke", ""] {
        let resp = fx
            .http
            .post(url("/api/v1/runs"))
            .bearer_auth(bad)
            .json(&json!({"repo": "factory", "task": "x"}))
            .send()
            .await
            .expect("send");
        assert_eq!(resp.status(), Status::UNAUTHORIZED, "{bad}");
    }
    // Unknown paths fail closed too.
    let resp = fx.http.get(url("/api/v1/nope")).send().await.expect("send");
    assert_eq!(resp.status(), Status::UNAUTHORIZED);

    let (status, health) = fx.get("/api/v1/health").await;
    assert_eq!(status, Status::OK);
    let resp = fx
        .http
        .get(url("/api/v1/health"))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::OK);
    assert_eq!(health["ok"], true);
    assert_eq!(health["mode"], "coordinator");
    assert_eq!(health["db_backend"], "sqlite-wal");
    assert!(health["uptime_sec"].is_u64() && health["version"].is_string());

    let (status, _) = fx.get("/api/v1/status").await;
    assert_eq!(status, Status::OK);
    fx.stop().await;
}

#[test]
fn blank_token_is_treated_as_unset_and_exposure_warns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(SqliteStore::open(dir.path().join("s.db")).expect("store"));
    let cfg = FactoryConfig::parse(include_str!("../../../factory.toml"), None).expect("config");
    let state = AppState::new(store, cfg, dir.path().into(), Some("  ".into()), "x");
    assert!(state.server_token.is_none());
    assert!(warn_if_exposed(
        "0.0.0.0:8787".parse().expect("addr"),
        false
    ));
    assert!(!warn_if_exposed(
        "0.0.0.0:8787".parse().expect("addr"),
        true
    ));
    assert!(!warn_if_exposed(
        "127.0.0.1:8787".parse().expect("addr"),
        false
    ));
}

#[tokio::test]
async fn worker_heartbeat_reports_latest_resources_and_accepts_legacy_bodies() {
    let fx = Fx::start(None, |_| {}).await;
    let id = "resource-fixture";
    fx.register(id, &["rust"]).await;
    let path = format!("/api/v1/workers/{id}/heartbeat");
    let mut events = fx.handle.as_ref().unwrap().state.events.subscribe();

    let response = fx.req(reqwest::Method::POST, &path).send().await.unwrap();
    assert_eq!(response.status(), Status::OK);
    assert!(events.try_recv().unwrap().data.get("resources").is_none());
    let (_, workers) = fx.get("/api/v1/workers").await;
    assert!(
        workers
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w.get("resources") == Some(&Value::Null))
    );

    fx.enqueue(json!({"repo": "factory", "task": "Telemetry fixture"}))
        .await;
    let (status, claimed) = fx
        .post(&format!("/api/v1/workers/{id}/claim"), json!({}))
        .await;
    assert_eq!(status, Status::OK, "{claimed}");
    events = events.resubscribe();

    let sample = json!({
        "cpu_cores": 4, "cpu_usage_pct": 12.5,
        "mem_used_bytes": 900, "mem_total_bytes": 1000,
        "disk_free_bytes": 50, "disk_total_bytes": 1000,
    });
    assert_eq!(
        fx.post(&path, json!({"resources": sample})).await.0,
        Status::OK
    );
    let event = events.try_recv().unwrap();
    assert_eq!(event.kind, "worker_heartbeat");
    assert_eq!(event.data, json!({"worker_id": id, "resources": sample}));

    let mut invalid = sample.clone();
    invalid["disk_free_bytes"] = json!(1001);
    for resources in [invalid, json!({"cpu_cores": 4})] {
        let (status, hb) = fx
            .post(
                &path,
                json!({"resources": resources, "leases": [claimed["lease"]]}),
            )
            .await;
        assert_eq!(status, Status::OK, "{hb}");
        assert_eq!(hb["leases"][0]["run_id"], claimed["lease"]["run_id"]);
        assert_eq!(hb["lost_run_ids"], json!([]));
        let event = events.try_recv().unwrap();
        assert_eq!(event.kind, "worker_heartbeat");
        assert_eq!(event.data, json!({"worker_id": id}));
    }
    let response = fx
        .req(reqwest::Method::POST, &path)
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), Status::BAD_REQUEST);
    assert!(events.try_recv().is_err());
    assert_eq!(fx.post(&path, json!({"leases": []})).await.0, Status::OK);
    let (status, workers) = fx.get("/api/v1/workers").await;
    assert_eq!(status, Status::OK);
    let worker = workers
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["worker_id"] == id)
        .unwrap();
    assert_eq!(worker["resources"], sample);
    fx.stop().await;
}

#[tokio::test]
async fn fleet_worker_lifecycle_end_to_end() {
    let fx = Fx::start(Some("tok"), |c| {
        let web = c.repos["factory"].clone();
        c.repos.insert("example-web".into(), web);
    })
    .await;

    // Configured fleet devices appear offline until they register.
    let (_, workers) = fx.get("/api/v1/workers").await;
    assert!(
        workers
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w.get("build_id") == Some(&Value::Null))
    );
    let labels: Vec<_> = workers
        .as_array()
        .expect("array")
        .iter()
        .map(|w| {
            (
                w["label"].as_str().unwrap_or(""),
                w["status"].as_str().unwrap_or(""),
            )
        })
        .collect();
    for label in ["Workstation-macOS", "Workstation-Linux", "Laptop-Windows"] {
        assert!(labels.contains(&(label, "offline")), "{labels:?}");
    }

    fx.register("macbook-pro", &["os:macos", "arch:arm64", "rust", "node"])
        .await;
    fx.register("windows-laptop", &["os:windows"]).await;
    let (status, hb) = fx
        .post("/api/v1/workers/macbook-pro/heartbeat", Value::Null)
        .await;
    assert_eq!(status, Status::OK, "{hb}");
    let (status, _) = fx.post("/api/v1/workers/ghost/heartbeat", json!({})).await;
    assert_eq!(status, Status::NOT_FOUND);

    let (_, workers) = fx.get("/api/v1/workers").await;
    let mac = workers
        .as_array()
        .expect("array")
        .iter()
        .find(|w| w["worker_id"] == "macbook-pro")
        .expect("macbook");
    assert_eq!(mac["status"], "online");
    assert_eq!(mac["label"], "macbook-pro");
    assert_eq!(mac["configured"], true);
    assert_eq!(mac.get("build_id"), Some(&Value::Null));
    assert_eq!(
        workers.as_array().map(Vec::len),
        Some(fx.configured_devices)
    );

    // Validation: unknown repo and unsafe fields are rejected.
    let (status, _) = fx
        .post("/api/v1/runs", json!({"repo": "nope", "task": "x"}))
        .await;
    assert_eq!(status, Status::UNPROCESSABLE_ENTITY);
    let (status, _) = fx
        .post(
            "/api/v1/runs",
            json!({"repo": "factory", "task": "x", "unsafe_no_sandbox": true}),
        )
        .await;
    assert!(status.is_client_error());

    let run = fx
        .enqueue(json!({
            "repo": "Factory", "task": "Fix the flaky lease test", "blueprint": "bugfix",
            "risk_tier": "t0", "draft_pr": false, "required_tags": ["os:macos"]
        }))
        .await;
    let run_id = run["run_id"].as_str().expect("run id").to_owned();
    assert_eq!(run["repo"], "factory");
    assert_eq!(run["status"], "queued");
    assert_eq!(run["risk_tier"], "t2", "risk tier is never lowered");
    assert_eq!(run["required_tags"], json!(["os:macos", "rust"]));
    assert_eq!(run["draft_pr"], false);

    // The Windows laptop lacks the required tags.
    let resp = fx
        .req(
            reqwest::Method::POST,
            "/api/v1/workers/windows-laptop/claim",
        )
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::NO_CONTENT);

    let (status, claimed) = fx
        .post("/api/v1/workers/macbook-pro/claim", json!({}))
        .await;
    assert_eq!(status, Status::OK, "{claimed}");
    let claimed: ClaimedRun = serde_json::from_value(claimed).expect("claimed run");
    assert_eq!(claimed.run.request.run_id.to_string(), run_id);
    assert_eq!(claimed.run.status, RunStatus::Running);
    let lease = claimed.lease;

    let (_, hb) = fx
        .post(
            "/api/v1/workers/macbook-pro/heartbeat",
            json!({ "leases": [lease] }),
        )
        .await;
    assert_eq!(hb["leases"].as_array().map(Vec::len), Some(1));
    assert_eq!(hb["lost_run_ids"], json!([]));
    let (status, _) = fx
        .post(
            "/api/v1/workers/windows-laptop/heartbeat",
            json!({ "leases": [lease] }),
        )
        .await;
    assert_eq!(status, Status::FORBIDDEN);

    let (status, body) = fx
        .post(
            &format!("/api/v1/runs/{run_id}/events"),
            json!({ "lease": lease, "phase": "building", "message": "compiling" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{body}");

    // Live snapshot before completion.
    let (status, live) = fx.get(&format!("/api/v1/runs/{run_id}/proof")).await;
    assert_eq!(status, Status::OK);
    assert_eq!(live["finalized"], false);
    assert_eq!(live["verify"]["mode"], "pending");
    assert_eq!(live["repro"]["required"], true);

    let state = &fx.handle.as_ref().unwrap().state;
    for (provider, id) in [(AgentCli::Codex, "b"), (AgentCli::Claude, "r")] {
        let mut rec = oauth_record(id, providers::now_epoch(), None);
        rec.provider = provider;
        state.store.upsert_provider_instance(&rec).unwrap();
    }
    let builder = Turn {
        account_id: Some("coord:b".into()),
        turn_id: Uuid::new_v4(),
        role: TurnRole::Builder,
        cli: AgentCli::Codex,
        model: "gpt".into(),
        effort: None,
        verdict: None,
        usage: UsageMetrics {
            cost_usd: 0.5,
            input_tokens: 1000,
            cached_input_tokens: 800,
            output_tokens: 200,
        },
    };
    let finding = StructuredFinding {
        severity: FindingSeverity::Block,
        file: "crates/x/src/lib.rs".into(),
        line: 7,
        title: "unwrap in production path".into(),
        detail: "use ?".into(),
    };
    let reviewer = Turn {
        account_id: Some("coord:r".into()),
        turn_id: Uuid::new_v4(),
        role: TurnRole::Reviewer(ReviewRole::Security),
        cli: AgentCli::Claude,
        model: "claude".into(),
        effort: Some("high".into()),
        verdict: Some(ReviewVerdict::Block),
        usage: UsageMetrics {
            cost_usd: 0.25,
            input_tokens: 500,
            cached_input_tokens: 100,
            output_tokens: 50,
        },
    };
    let rec = &claimed.run.request;
    let proof = ProofPacket {
        run_id: rec.run_id,
        repo: rec.repo.clone(),
        blueprint: rec.blueprint,
        risk_tier: rec.risk_tier,
        status: RunStatus::Block,
        branch: Some("factory/bugfix/x".into()),
        base_sha: Some("abc".into()),
        verification_attempts: vec![],
        verified_tree_sha: Some("tree".into()),
        commit_sha: None,
        pr_url: None,
        repro: ReproProof {
            required: true,
            base_failed: Some(true),
            patched_passed: Some(true),
            test_command: Some("cargo test".into()),
            excerpt: None,
        },
        verify: VerifySummary {
            ok: true,
            mode: "full".into(),
            tamper_ok: true,
            secrets_ok: true,
            steps: vec![],
        },
        holdout: HoldoutSummary {
            ok: true,
            skipped: false,
            infra_error: false,
            status: "pass".into(),
            duration_ms: 10,
            symptom_summary: None,
            evidence: vec![EvidenceItem {
                filename: "shot.png".into(),
                media_type: "image/png".into(),
                sha256: "00".into(),
            }],
        },
        review: ReviewSummary {
            ok: false,
            results: vec![ReviewerSummary {
                role: ReviewRole::Security,
                cli: AgentCli::Claude,
                review: Some(StructuredReview {
                    verdict: ReviewVerdict::Block,
                    summary: "blocked".into(),
                    findings: vec![finding.clone()],
                }),
                error: None,
            }],
        },
        cost: CostSummary {
            total_usd: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            budget_usd: None,
        },
        diff_stat: "1 file changed".into(),
        account_events: vec![],
        builder_routing: None,
    };
    let complete = json!({
        "lease": lease,
        "status": "block",
        "proof": proof,
        "turns": [
            { "turn": builder, "findings": [] },
            { "turn": reviewer, "findings": [finding] },
        ],
    });
    // A rejected completion (proof says block, request says pass) must not record any turns.
    let mut mismatched = complete.clone();
    mismatched["status"] = json!("pass");
    let (status, _) = fx
        .post(&format!("/api/v1/runs/{run_id}/complete"), mismatched)
        .await;
    assert!(status.is_client_error(), "{status}");
    let (_, detail) = fx.get(&format!("/api/v1/runs/{run_id}")).await;
    assert_eq!(detail["cost_usd"], 0.0, "{detail}");
    assert_eq!(
        detail["turns"].as_array().map(Vec::len),
        Some(0),
        "{detail}"
    );
    assert_eq!(
        detail["findings"].as_array().map(Vec::len),
        Some(0),
        "{detail}"
    );
    let (status, done) = fx
        .post(&format!("/api/v1/runs/{run_id}/complete"), complete.clone())
        .await;
    assert_eq!(status, Status::OK, "{done}");
    assert_eq!(done["status"], "block");
    assert_eq!(done["cost_usd"], 0.75);
    // A retry after completion loses the lease instead of double-counting.
    let (status, _) = fx
        .post(&format!("/api/v1/runs/{run_id}/complete"), complete)
        .await;
    assert_eq!(status, Status::CONFLICT);

    let (_, detail) = fx.get(&format!("/api/v1/runs/{run_id}")).await;
    assert_eq!(detail["run_id"], run_id.as_str());
    assert!(detail["events"].as_array().map(Vec::len) >= Some(4));
    assert_eq!(detail["turns"][1]["role"], "security");
    assert_eq!(detail["turns"][1]["usage"]["cached_input_tokens"], 100);
    assert_eq!(detail["findings"][0]["role"], "security");
    assert_eq!(detail["findings"][0]["repo"], "factory");

    let (_, p) = fx.get(&format!("/api/v1/runs/{run_id}/proof")).await;
    assert_eq!(p["finalized"], true);
    assert_eq!(p["status"], "block");
    assert_eq!(
        p["cost"]["total_usd"], 0.75,
        "cost comes from metered turns"
    );
    assert_eq!(p["review"]["results"][0]["verdict"], "BLOCK");
    assert_eq!(p["holdout"]["evidence"][0]["mime_type"], "image/png");
    let (status, _) = fx
        .get(&format!("/api/v1/runs/{}/proof", Uuid::new_v4()))
        .await;
    assert_eq!(status, Status::NOT_FOUND);

    let (_, runs) = fx
        .get("/api/v1/runs?repo=factory&status=block&limit=5")
        .await;
    assert_eq!(runs.as_array().map(Vec::len), Some(1));
    let (status, _) = fx.get("/api/v1/runs?status=bogus").await;
    assert_eq!(status, Status::BAD_REQUEST);

    let (_, stats) = fx.get("/api/v1/stats?repo=factory&days=30").await;
    assert_eq!(stats["total_runs"], 1);
    assert_eq!(stats["pass_rate"], 0.0);
    assert_eq!(stats["reviewer_block_rates"]["security"], 1.0);
    assert_eq!(stats["cost_breakdown"]["builder_usd"], 0.5);
    assert_eq!(stats["top_recurring_findings"][0]["count"], 1);

    // Seed the transcript_usage cache for the 2 completed turns (normally populated on transcript upload).
    let store = SqliteStore::open(fx.dir.path().join("state.db")).expect("open store");
    for (t, sha) in [(&builder, "1".repeat(64)), (&reviewer, "2".repeat(64))] {
        store
            .upsert_transcript_usage(&factory_store::TranscriptUsageRecord {
                turn_id: t.turn_id,
                run_id: rec.run_id,
                repo: rec.repo.clone(),
                worker_id: "macbook-pro".into(),
                cli: t.cli,
                model: t.model.clone(),
                effort: t.effort.clone(),
                reported_cost_usd: Some(t.usage.cost_usd),
                cache_creation_1h_tokens: 0,
                speed: None,
                cost_usd: t.usage.cost_usd,
                cache_savings_usd: 0.0,
                fast_usd: 0.0,
                ultrafast_usd: 0.0,
                input_tokens: t.usage.input_tokens,
                cached_input_tokens: t.usage.cached_input_tokens,
                cache_write_tokens: 0,
                output_tokens: t.usage.output_tokens,
                transcript_sha256: sha,
                created_at: None,
            })
            .expect("upsert transcript usage");
    }

    for (window, seconds) in [
        ("24h", 3600),
        ("7d", 86400),
        ("30d", 86400),
        ("90d", 86400),
        ("all", 86400),
    ] {
        let (status, usage) = fx.get(&format!("/api/v1/usage?window={window}")).await;
        assert_eq!(status, Status::OK, "{usage}");
        assert_eq!(usage["window"], window);
        assert_eq!(usage["bucket_seconds"], seconds);
        assert_eq!(
            usage["totals"],
            json!({
                "input_usd": 0.0, "cache_read_usd": 0.0, "cache_write_usd": 0.0,
                "output_usd": 0.0, "speed_premium_usd": 0.0, "unpriced_records": 0,
                "unpriced_tokens": 0, "reasoning_tokens": 0, "t3_records": 0,
                "total_usd": 0.75, "input_tokens": 1500, "cached_input_tokens": 900,
                "cache_write_tokens": 0, "output_tokens": 250, "cache_hit_rate_pct": 60.0,
                "cache_savings_usd": 0.0, "fast_usd": 0.0, "ultrafast_usd": 0.0,
                "run_count": 1, "turn_count": 2,
            })
        );
        let rows = &usage["breakdowns"];
        assert_eq!(rows["provider"][0]["name"], "claude");
        assert_eq!(rows["provider"][1]["total_usd"], 0.5);
        assert_eq!(rows["model"][1]["name"], "gpt");
        assert_eq!(rows["model"][1]["provider"], "codex");
        assert_eq!(rows["repo"][0]["name"], "factory");
        assert_eq!(rows["worker"][0]["name"], "macbook-pro");
    }
    let (_, page) = fx.get("/api/v1/usage/sync/native").await;
    assert!(page["next"].is_null());
    assert_eq!(page["events"].as_array().unwrap().len(), 2);
    for event in page["events"].as_array().unwrap() {
        assert_eq!(event["origin"], "factory");
        assert_eq!(event["event_id"].as_str().unwrap().len(), 64);
        assert_eq!(event["session_id"].as_str().unwrap().len(), 64);
        assert!(
            event.get("repo").is_none()
                && event.get("run_id").is_none()
                && event.get("worker_id").is_none()
        );
    }
    let (_, combined) = fx.get("/api/v1/usage?providers=claude,codex").await;
    assert_eq!(combined["totals"]["run_count"], 1);
    assert_eq!(combined["totals"]["turn_count"], 2);
    assert_eq!(combined["accounts"].as_array().unwrap().len(), 2);
    let (_, none) = fx.get("/api/v1/usage?providers=none").await;
    assert_eq!(none["totals"]["turn_count"], 0);
    assert_eq!(none["accounts"], json!([]));
    for invalid in [
        "providers=bogus",
        "provider=claude&providers=codex",
        "account=bad/path",
        "account=codex:pool:dev:w-tr",
        "account=codex:ambient:acct_example",
    ] {
        assert_eq!(
            fx.get(&format!("/api/v1/usage?{invalid}")).await.0,
            Status::BAD_REQUEST
        );
    }
    let (_, filtered) = fx.get("/api/v1/usage?window=7d&provider=claude").await;
    assert_eq!(filtered["totals"]["turn_count"], 1);
    assert_eq!(filtered["totals"]["run_count"], 1);
    assert_eq!(
        filtered["breakdowns"]["provider"].as_array().unwrap().len(),
        1
    );
    assert_eq!(filtered["breakdowns"]["repo"][0]["total_usd"], 0.25);
    let bucket = filtered["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|bucket| bucket["turn_count"] == 1)
        .unwrap();
    assert_eq!(bucket["cost_by_provider"], json!({"claude": 0.25}));
    assert_eq!(
        fx.get("/api/v1/usage?provider=invalid").await.0,
        Status::BAD_REQUEST
    );
    assert_eq!(fx.get("/api/v1/usage").await.1["window"], "30d");
    assert_eq!(
        fx.get("/api/v1/usage?window=12h").await.0,
        Status::BAD_REQUEST
    );

    let (_, findings) = fx.get("/api/v1/findings?severity=BLOCK&limit=50").await;
    assert_eq!(findings["findings"][0]["repo"], "factory");
    assert_eq!(findings["findings"][0]["severity"], "BLOCK");
    assert_eq!(
        findings["recurring"][0]["title"],
        "unwrap in production path"
    );

    let (status, _) = fx
        .post(&format!("/api/v1/runs/{run_id}/cancel"), Value::Null)
        .await;
    assert_eq!(status, Status::CONFLICT);
    let queued = fx
        .enqueue(json!({"repo": "example-web", "issue": 42}))
        .await;
    assert_eq!(queued["task"], "Resolve issue #42");
    let (status, c) = fx
        .post(
            &format!(
                "/api/v1/runs/{}/cancel",
                queued["run_id"].as_str().expect("id")
            ),
            Value::Null,
        )
        .await;
    assert_eq!(status, Status::OK);
    assert_eq!(c["cancelled"], true);

    let (_, st) = fx.get("/api/v1/status").await;
    assert_eq!(st["coordinator_build_id"], build_id());
    assert_eq!(st.get("target_version"), Some(&Value::Null));
    assert_eq!(
        st["repos"].as_array().map(Vec::len),
        Some(fx.configured_repos)
    );
    assert_eq!(st["workers_online"], 2);
    assert_eq!(st["active_runs"], 0);
    let factory = st["repos"]
        .as_array()
        .expect("repos")
        .iter()
        .find(|r| r["name"] == "factory")
        .expect("factory repo");
    assert_eq!(factory["latest_status"], "block");
    assert_eq!(factory["build_class"], "heavy-rust");
    fx.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn evidence_endpoint_serves_files_and_blocks_traversal() {
    let fx = Fx::start(None, |_| {}).await;
    let run = fx.enqueue(json!({"repo": "factory", "task": "t"})).await;
    let id = run["run_id"].as_str().expect("id").to_owned();
    let evidence = fx.dir.path().join(format!("runs/factory-{id}/evidence"));
    fs::create_dir_all(evidence.join("sub")).expect("evidence dir");
    let png = b"\x89PNG\r\n\x1a\nfake";
    fs::write(evidence.join("shot.png"), png).expect("png");
    fs::write(evidence.join("holdout.log"), "PASS").expect("log");
    fs::write(evidence.join("page.svg"), "<svg onload=alert(1)>").expect("svg");
    fs::write(evidence.join(".env"), "SECRET=1").expect("hidden");
    let secret = fx.dir.path().join("secret.txt");
    fs::write(&secret, "top secret").expect("secret");
    std::os::unix::fs::symlink(&secret, evidence.join("link.png")).expect("symlink");

    let get = |name: &str| {
        fx.http
            .get(format!("{}/api/v1/runs/{id}/evidence/{name}", fx.base))
            .send()
    };
    let resp = get("shot.png").await.expect("send");
    assert_eq!(resp.status(), Status::OK);
    assert_eq!(resp.headers()["content-type"], "image/png");
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    assert_eq!(resp.bytes().await.expect("bytes").as_ref(), png);
    let resp = get("holdout.log").await.expect("send");
    assert_eq!(resp.headers()["content-type"], "text/plain; charset=utf-8");
    let resp = get("page.svg").await.expect("send");
    assert_eq!(resp.headers()["content-type"], "application/octet-stream");

    for (name, want) in [
        (".env", Status::BAD_REQUEST),
        ("..x", Status::BAD_REQUEST),
        ("..%2F..%2Fsecret.txt", Status::BAD_REQUEST),
        ("..%5Csecret.txt", Status::BAD_REQUEST),
        ("a%00b", Status::BAD_REQUEST),
        ("link.png", Status::FORBIDDEN),
        ("sub", Status::FORBIDDEN),
        ("missing.png", Status::NOT_FOUND),
    ] {
        let resp = get(name).await.expect("send");
        assert_eq!(resp.status(), want, "{name}");
    }
    let resp = fx
        .http
        .get(format!(
            "{}/api/v1/runs/{}/evidence/shot.png",
            fx.base,
            Uuid::new_v4()
        ))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::NOT_FOUND);

    // A run directory whose evidence dir is a symlink out of runs_dir is rejected.
    let other = fx.enqueue(json!({"repo": "factory", "task": "t2"})).await;
    let other_id = other["run_id"].as_str().expect("id");
    let outside = fx.dir.path().join("outside");
    fs::create_dir_all(&outside).expect("outside");
    fs::write(outside.join("shot.png"), png).expect("png");
    let run_dir = fx.dir.path().join(format!("runs/factory-{other_id}"));
    fs::create_dir_all(&run_dir).expect("run dir");
    std::os::unix::fs::symlink(&outside, run_dir.join("evidence")).expect("dir symlink");
    let resp = fx
        .http
        .get(format!(
            "{}/api/v1/runs/{other_id}/evidence/shot.png",
            fx.base
        ))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::FORBIDDEN);

    // A run directory symlinked to ANOTHER run inside runs_dir is rejected too (it would
    // otherwise pass a canonical starts_with(runs_dir) check and leak that run's evidence).
    let third = fx.enqueue(json!({"repo": "factory", "task": "t3"})).await;
    let third_id = third["run_id"].as_str().expect("id");
    std::os::unix::fs::symlink(
        fx.dir.path().join(format!("runs/factory-{id}")),
        fx.dir.path().join(format!("runs/factory-{third_id}")),
    )
    .expect("run dir symlink");
    let resp = fx
        .http
        .get(format!(
            "{}/api/v1/runs/{third_id}/evidence/shot.png",
            fx.base
        ))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::FORBIDDEN);
    fx.stop().await;
}

#[tokio::test]
async fn evidence_upload_enforces_lease_digest_and_symlink_guards() {
    let fx = Fx::start(Some("tok"), |_| {}).await;
    fx.register("worker-a", &["rust"]).await;
    let run = fx.enqueue(json!({"repo": "factory", "task": "t"})).await;
    let id = run["run_id"].as_str().expect("id").to_owned();
    let (_, claimed) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    let claimed: ClaimedRun = serde_json::from_value(claimed).expect("claimed");
    let lease_json = serde_json::to_string(&claimed.lease).expect("lease json");
    let png = b"\x89PNG\r\n\x1a\nremote-evidence";
    let digest = factory_core::sha256(png);

    let url = |name: &str| format!("/api/v1/runs/{id}/evidence/{name}");

    // Missing lease header -> 400.
    let resp = fx
        .req(reqwest::Method::PUT, &url("shot.png"))
        .body(png.to_vec())
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::BAD_REQUEST);

    // Forged lease token -> 409 Conflict.
    let mut forged = claimed.lease.clone();
    forged.token = Uuid::new_v4();
    let resp = fx
        .req(reqwest::Method::PUT, &url("shot.png"))
        .header(
            "x-factory-lease",
            serde_json::to_string(&forged).expect("forged"),
        )
        .body(png.to_vec())
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::CONFLICT);

    // Bad digest -> 400.
    let resp = fx
        .req(reqwest::Method::PUT, &url("shot.png"))
        .header("x-factory-lease", &lease_json)
        .header("x-factory-sha256", "0".repeat(64))
        .body(png.to_vec())
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::BAD_REQUEST);

    // Unsafe filenames -> 400.
    for bad in [".hidden", "..%2Fescape.png"] {
        let resp = fx
            .req(reqwest::Method::PUT, &url(bad))
            .header("x-factory-lease", &lease_json)
            .body(png.to_vec())
            .send()
            .await
            .expect("send");
        assert_eq!(resp.status(), Status::BAD_REQUEST, "{bad}");
    }

    // Valid upload persists and is served back via GET.
    let resp = fx
        .req(reqwest::Method::PUT, &url("shot.png"))
        .header("x-factory-lease", &lease_json)
        .header("x-factory-sha256", &digest)
        .body(png.to_vec())
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::OK);
    let body: Value = resp.json().await.expect("json");
    assert_eq!(body["sha256"], digest);
    assert_eq!(body["bytes"], png.len());

    let fetched = fx
        .req(reqwest::Method::GET, &url("shot.png"))
        .send()
        .await
        .expect("get");
    assert_eq!(fetched.status(), Status::OK);
    assert_eq!(fetched.headers()["content-type"], "image/png");
    assert_eq!(fetched.bytes().await.expect("bytes").as_ref(), png);

    #[cfg(unix)]
    {
        // Symlinked target file inside evidence dir is refused -> 403.
        let outside = fx.dir.path().join("outside-target");
        fs::write(&outside, "untouched").expect("outside");
        let link = fx
            .dir
            .path()
            .join(format!("runs/factory-{id}/evidence/link.png"));
        std::os::unix::fs::symlink(&outside, &link).expect("symlink");
        let resp = fx
            .req(reqwest::Method::PUT, &url("link.png"))
            .header("x-factory-lease", &lease_json)
            .body(png.to_vec())
            .send()
            .await
            .expect("send");
        assert_eq!(resp.status(), Status::FORBIDDEN);
        assert_eq!(fs::read_to_string(&outside).expect("read"), "untouched");
    }

    // Once completed, stale lease cannot upload anymore -> 409 Conflict.
    let (st, done) = fx
        .post(
            &format!("/api/v1/runs/{id}/complete"),
            json!({"lease": claimed.lease, "status": "interrupted"}),
        )
        .await;
    assert_eq!(st, Status::OK, "{done}");
    let resp = fx
        .req(reqwest::Method::PUT, &url("late.png"))
        .header("x-factory-lease", &lease_json)
        .body(png.to_vec())
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::CONFLICT);
    fx.stop().await;
}

#[tokio::test]
async fn transcript_upload_reconciles_unknown_model_and_rescan_scans_only_stored_transcripts() {
    let fx = Fx::start(Some("tok"), |_| {}).await;
    fx.register("w-tr", &["rust"]).await;
    fx.handle
        .as_ref()
        .unwrap()
        .state
        .store
        .upsert_provider_instance(&oauth_record("dev", providers::now_epoch(), None))
        .unwrap();
    let run = fx
        .enqueue(json!({"repo":"factory","task":"transcript test"}))
        .await;
    let id = run["run_id"].as_str().expect("run id").to_owned();
    let (_, claim_v) = fx.post("/api/v1/workers/w-tr/claim", json!({})).await;
    let claimed: ClaimedRun = serde_json::from_value(claim_v).expect("claim");
    let lease_json = serde_json::to_string(&claimed.lease).expect("lease json");

    let turn_id = Uuid::new_v4();
    let (st, _) = fx
        .post(
            &format!("/api/v1/runs/{id}/turns"),
            json!({
                "lease": claimed.lease,
                "turn": {
                    "turn_id": turn_id,
                    "role": "builder",
                    "cli": "codex",
                    "model": "unknown",
                    "account_id": "coord:dev",
                    "effort": null,
                    "verdict": null,
                    "usage": { "cost_usd": 0.0, "input_tokens": 0, "output_tokens": 0, "cached_input_tokens": 0 }
                },
                "findings": []
            }),
        )
        .await;
    assert_eq!(st, Status::OK);

    // Before any transcript is uploaded, GET /api/v1/usage ignores raw `turns` rows.
    let (st, empty_usage) = fx.get("/api/v1/usage?window=24h").await;
    assert_eq!(st, Status::OK);
    assert_eq!(empty_usage["totals"]["turn_count"], 0);

    // Non-UUID transcript filename is rejected.
    let resp = fx
        .req(
            reqwest::Method::PUT,
            &format!("/api/v1/runs/{id}/transcripts/not-a-uuid.jsonl"),
        )
        .header("x-factory-lease", &lease_json)
        .body("{}")
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::BAD_REQUEST);

    // Uploading the Codex rollout transcript stores it and reconciles model, effort, and usage.
    let rollout = concat!(
        "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-6.2-sol\",\"effort\":\"high\"}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":1000,\"cached_input_tokens\":600,\"output_tokens\":250}}}}\n"
    );
    let resp = fx
        .req(
            reqwest::Method::PUT,
            &format!("/api/v1/runs/{id}/transcripts/{turn_id}.jsonl"),
        )
        .header("x-factory-lease", &lease_json)
        .header("x-factory-sha256", sha256(rollout.as_bytes()))
        .body(rollout)
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), Status::OK);
    let uploaded: Value = resp.json().await.expect("json");
    assert_eq!(uploaded["reconciled"], true);

    // Stored transcript is retrievable via GET.
    let get_resp = fx
        .req(
            reqwest::Method::GET,
            &format!("/api/v1/runs/{id}/transcripts/{turn_id}.jsonl"),
        )
        .send()
        .await
        .expect("get");
    assert_eq!(get_resp.status(), Status::OK);
    assert_eq!(get_resp.text().await.expect("text"), rollout);

    // Usage endpoint reflects the reconciled model and computes cache_savings_usd.
    let (st, usage) = fx.get("/api/v1/usage?window=24h").await;
    assert_eq!(st, Status::OK);
    assert_eq!(usage["breakdowns"]["model"][0]["name"], "gpt-6.2-sol");
    assert_eq!(
        usage["breakdowns"]["account"][0]["account_id"],
        "codex:coord:dev"
    );
    assert_eq!(usage["totals"]["input_tokens"], 1000);
    assert_eq!(usage["totals"]["cached_input_tokens"], 600);
    assert_eq!(usage["totals"]["output_tokens"], 250);
    assert!(usage["totals"]["cache_savings_usd"].as_f64().unwrap_or(0.0) >= 0.0);

    // POST /api/v1/usage/rescan uses the SHA-256 cache and skips re-parsing unchanged files.
    let (st, rescan) = fx.post("/api/v1/usage/rescan", json!({})).await;
    assert_eq!(st, Status::OK);
    assert_eq!(rescan["scanned"], 1);
    assert_eq!(rescan["cached"], 1);
    assert_eq!(rescan["updated"], 0);
    let (st, _) = fx.post("/api/v1/usage/rescan?force=true", json!({})).await;
    assert_eq!(st, Status::OK);
    let (_, selected) = fx.get("/api/v1/usage?account=codex%3Acoord%3Adev").await;
    assert_eq!(selected["totals"], usage["totals"]);
    let (_, other) = fx.get("/api/v1/usage?account=codex:coord:other").await;
    assert_eq!(other["totals"]["turn_count"], 0);
    assert_eq!(other["accounts"], usage["accounts"]);
    fx.stop().await;
}

fn sentry_payload(event_id: &str) -> Value {
    json!({
        "action": "created",
        "data": {
            "issue": { "id": "4711", "title": "TypeError: x is undefined", "project": { "slug": "factory" } },
            "event": {
                "event_id": event_id,
                "title": "TypeError: x is undefined",
                "culprit": "factory::control in handle",
                "exception": { "values": [{
                    "type": "TypeError", "value": "x is undefined",
                    "stacktrace": { "frames": [
                        { "filename": "vendor/lib.rs", "in_app": false },
                        { "filename": "src/control.rs", "in_app": true }
                    ]}
                }]}
            }
        }
    })
}

#[tokio::test]
async fn intake_deduplicates_and_never_duplicates_runs() {
    let fx = Fx::start(None, |c| {
        let mut gl = c.repos["factory"].clone();
        gl.host = GitHost::Gitlab;
        gl.remote_pattern = Some("example/gitlab-workflow".into());
        c.repos.insert("example-gitlab".into(), gl);
    })
    .await;
    let (status, first) = fx
        .post(
            "/api/v1/intake/sentry?auto_enqueue=true",
            sentry_payload("e1"),
        )
        .await;
    assert_eq!(status, Status::OK, "{first}");
    assert_eq!(first["repo"], "factory");
    assert_eq!(first["queued"], true);
    assert_eq!(first["occurrences"], 1);
    assert_eq!(first["actionability_score"], 100);
    let run_id = first["run_id"].as_str().expect("run").to_owned();

    // Same Sentry issue, different event id.
    let (_, second) = fx
        .post(
            "/api/v1/intake/sentry?auto_enqueue=true",
            sentry_payload("e2"),
        )
        .await;
    assert_eq!(second["queued"], false);
    assert_eq!(second["deduplicated"], true);
    assert_eq!(second["occurrences"], 2);
    assert_eq!(second["fingerprint"], first["fingerprint"]);
    assert_eq!(second["run_id"], run_id.as_str());

    let (_, runs) = fx.get("/api/v1/runs?repo=factory").await;
    let runs = runs.as_array().expect("runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["blueprint"], "bugfix");
    assert_eq!(runs[0]["draft_pr"], false);
    assert_eq!(runs[0]["required_tags"], json!(["rust"]));

    // Transient infra noise is recorded but never enqueued.
    let (_, blip) = fx
        .post(
            "/api/v1/intake/generic",
            json!({"repo": "factory", "title": "upstream failed", "detail": "504 Gateway Timeout",
                   "auto_enqueue": true}),
        )
        .await;
    assert_eq!(blip["transient"], true);
    assert_eq!(blip["queued"], false);

    // Without opt-in nothing is queued.
    let (_, quiet) = fx
        .post(
            "/api/v1/intake/generic",
            json!({"repo": "factory", "title": "panic in parser", "detail": "index out of bounds"}),
        )
        .await;
    assert_eq!(quiet["queued"], false);
    assert_eq!(quiet["actionable"], true);

    // GitLab mapping by remote_pattern; GitHub green checks are ignored.
    let (_, gl) = fx
        .post(
            "/api/v1/intake/gitlab",
            json!({"object_kind": "issue", "project": {"path_with_namespace": "example/gitlab-workflow"},
                   "object_attributes": {"iid": 3, "title": "Sheet append drops rows", "description": "rows lost", "action": "open"}}),
        )
        .await;
    assert_eq!(gl["repo"], "example-gitlab");
    let (_, gh) = fx
        .post(
            "/api/v1/intake/github",
            json!({"check_run": {"name": "ci", "conclusion": "success"}, "repository": {"full_name": "imsobluu/factory"}}),
        )
        .await;
    assert_eq!(gh["ignored"], true);
    // CI failures fingerprint on branch, head SHA and failure detail, so distinct failures of the
    // same check never collapse into one dedupe entry.
    let ci = |key: &str, branch: &str, sha: &str, summary: &str| {
        let mut run = json!({"name": "ci", "conclusion": "failure", "head_sha": sha,
            "output": {"title": "tests failed", "summary": summary}});
        if key == "check_run" {
            run["check_suite"] = json!({"head_branch": branch});
        } else {
            run["head_branch"] = json!(branch);
        }
        json!({key: run, "repository": {"full_name": "imsobluu/factory"}})
    };
    let mut prints = Vec::new();
    for key in ["check_run", "workflow_run"] {
        for (branch, sha, summary) in [
            ("main", "aaa", "parser::test failed"),
            ("main", "aaa", "parser::test failed"),
            ("feature", "aaa", "parser::test failed"),
            ("main", "bbb", "parser::test failed"),
            ("main", "aaa", "lexer::test failed"),
        ] {
            let (status, r) = fx
                .post("/api/v1/intake/github", ci(key, branch, sha, summary))
                .await;
            assert_eq!(status, Status::OK, "{r}");
            prints.push(r["fingerprint"].as_str().expect("fingerprint").to_owned());
        }
    }
    assert_eq!(prints[0], prints[1], "exact redelivery dedupes");
    let mut unique = prints.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 8, "{prints:?}");
    let (status, _) = fx
        .post(
            "/api/v1/intake/generic",
            json!({"repo": "unknown", "title": "x", "detail": "y"}),
        )
        .await;
    assert_eq!(status, Status::UNPROCESSABLE_ENTITY);
    let (status, _) = fx.post("/api/v1/intake/pagerduty", json!({})).await;
    assert_eq!(status, Status::NOT_FOUND);
    fx.stop().await;
}

#[tokio::test]
async fn reaper_requeues_runs_from_sleeping_workers() {
    let fx = Fx::start(None, |c| c.factory.lease_ttl_sec = 1).await;
    fx.register("linux-workstation", &["rust", "intermittent"])
        .await;
    let run = fx.enqueue(json!({"repo": "factory", "task": "t"})).await;
    let id = run["run_id"].as_str().expect("id").to_owned();
    let (status, claimed) = fx
        .post("/api/v1/workers/linux-workstation/claim", Value::Null)
        .await;
    assert_eq!(status, Status::OK);
    assert_eq!(claimed["run"]["status"], "running");

    // The worker "sleeps": no heartbeats. The background reaper must re-queue the run.
    let mut requeued = Value::Null;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (_, r) = fx.get(&format!("/api/v1/runs/{id}")).await;
        if r["status"] == "queued" {
            requeued = r;
            break;
        }
    }
    assert_eq!(requeued["status"], "queued", "lease was never reaped");
    assert_eq!(requeued["attempts"], 1);
    assert!(
        requeued["events"]
            .as_array()
            .expect("events")
            .iter()
            .any(|e| e["message"] == "lease expired")
    );
    // The stale lease can no longer write.
    let (status, _) = fx
        .post(
            &format!("/api/v1/runs/{id}/events"),
            json!({"lease": claimed["lease"], "phase": "building", "message": "late"}),
        )
        .await;
    assert_eq!(status, Status::CONFLICT);
    fx.stop().await;
}

#[tokio::test]
async fn sse_stream_emits_run_updates() {
    let fx = Fx::start(Some("tok"), |_| {}).await;
    let mut stream = fx
        .req(reqwest::Method::GET, "/api/v1/events/stream")
        .header("accept", "text/event-stream")
        .send()
        .await
        .expect("connect");
    assert_eq!(stream.status(), Status::OK);
    assert_eq!(stream.headers()["content-type"], "text/event-stream");

    let run = fx.enqueue(json!({"repo": "factory", "task": "sse"})).await;
    let id = run["run_id"].as_str().expect("id").to_owned();
    let mut seen = String::new();
    let found = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(Some(chunk)) = stream.chunk().await {
            seen.push_str(&String::from_utf8_lossy(&chunk));
            if seen.contains("event: run_updated") && seen.contains(&id) {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(found, Ok(true), "{seen}");
    // Shutdown must end open SSE streams instead of hanging.
    tokio::time::timeout(Duration::from_secs(15), fx.stop())
        .await
        .expect("shutdown with open SSE stream");
}

#[test]
fn merge_matches_configured_devices_by_label_and_hides_inactive_resources() {
    let cfg = FactoryConfig::parse(include_str!("../../../factory.toml"), None).expect("config");
    let mut live = WorkerInfo {
        registration: WorkerRegistration {
            worker_id: "win-box".into(),
            build_id: Some(build_id().into()),
            label: "Laptop-Windows".into(),
            t3_environment_id: None,
            os: "windows".into(),
            arch: "x86_64".into(),
            tags: vec!["os:windows".into()],
            max_concurrency: 1,
        },
        active_run_id: None,
        last_heartbeat_at: 1,
        status: WorkerStatus::Stale,
        resources: Some(WorkerResources {
            cpu_cores: 4,
            cpu_usage_pct: None,
            mem_used_bytes: 900,
            mem_total_bytes: 1000,
            disk_free_bytes: 50,
            disk_total_bytes: 1000,
        }),
    };
    for (status, label) in [
        (WorkerStatus::Stale, "stale"),
        (WorkerStatus::Offline, "offline"),
    ] {
        live.status = status;
        let merged = routes::merge_workers(&cfg, vec![live.clone()]);
        assert_eq!(merged.len(), cfg.fleet.devices.len());
        let laptop = merged
            .iter()
            .find(|w| w["device_id"] == "windows-laptop")
            .expect("laptop");
        assert_eq!(laptop["worker_id"], "win-box");
        assert_eq!(laptop["build_id"], build_id());
        assert_eq!(laptop["status"], label);
        assert_eq!(laptop.get("resources"), Some(&Value::Null));
    }
    assert_eq!(
        routes::parse_name::<RunStatus>("FailVerify"),
        Some(RunStatus::FailVerify)
    );
}

#[tokio::test]
async fn upgrade_advertisement_and_drain_respect_live_leases() {
    let fx = Fx::start_with_release(Some("fixture"), |_| {}, true).await;
    let release = "/api/v1/release";
    let heartbeat = "/api/v1/workers/worker-a/heartbeat";
    let claim = "/api/v1/workers/worker-a/claim";
    let active_build_id = build_id();
    let asset = format!("{release}/{active_build_id}/{}", RELEASE_ASSETS[0]);
    assert_eq!(
        fx.http
            .get(format!("{}{asset}", fx.base))
            .send()
            .await
            .unwrap()
            .status(),
        Status::UNAUTHORIZED
    );
    let (status, manifest) = fx.get(release).await;
    assert_eq!(status, Status::OK);
    assert_eq!(manifest["target_version"], active_build_id);
    assert_eq!(manifest["sha256"].as_object().unwrap().len(), 4);
    let (status, fleet) = fx.get("/api/v1/status").await;
    assert_eq!(status, Status::OK);
    assert_eq!(fleet["coordinator_build_id"], active_build_id);
    assert_eq!(fleet["target_version"], manifest["target_version"]);
    let response = fx.req(reqwest::Method::GET, &asset).send().await.unwrap();
    assert_eq!(response.status(), Status::OK);
    assert_eq!(response.text().await.unwrap(), RELEASE_ASSETS[0]);
    assert_eq!(
        fx.get(&format!("{release}/different/{}", RELEASE_ASSETS[0]))
            .await
            .0,
        Status::NOT_FOUND
    );
    assert_eq!(
        fx.get(&format!("{release}/{active_build_id}/SHA256SUMS"))
            .await
            .0,
        Status::NOT_FOUND
    );

    let mut registration = json!({
        "worker_id": "worker-a", "label": "Worker A", "os": "linux", "arch": "arm64",
        "tags": ["rust"], "max_concurrency": 1, "build_id": "a".repeat(65),
    });
    let register = "/api/v1/workers/register";
    assert_eq!(
        fx.post(register, registration.clone()).await.0,
        Status::BAD_REQUEST
    );
    registration["build_id"] = json!(active_build_id);
    assert_eq!(fx.post(register, registration).await.0, Status::OK);
    let (status, workers) = fx.get("/api/v1/workers").await;
    assert_eq!(status, Status::OK);
    let worker = workers
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["worker_id"] == "worker-a")
        .unwrap();
    assert_eq!(worker["build_id"], active_build_id);
    assert_eq!(fx.post(heartbeat, json!({})).await.1["update"], manifest);
    fx.enqueue(json!({"repo":"factory","task":"fixture A"}))
        .await;
    fx.enqueue(json!({"repo":"factory","task":"fixture B"}))
        .await;
    let (status, claimed) = fx.post(claim, json!({})).await;
    assert_eq!(status, Status::OK, "{claimed}");
    let lease = claimed["lease"].clone();
    // An empty heartbeat cannot hide a lease recorded by the Coordinator.
    assert!(fx.post(heartbeat, json!({})).await.1["update"].is_null());

    let drain = fx.dir.path().join("drain");
    fs::write(&drain, "").unwrap();
    let health = "/api/v1/health";
    let (_, state) = fx.get(health).await;
    assert_eq!(state["draining"], true);
    assert_eq!(state["drained"], false);
    assert_eq!(fx.post(claim, json!({})).await.0, Status::NO_CONTENT);
    assert!(fx.get(release).await.1.is_null());
    assert_eq!(
        fx.get("/api/v1/status").await.1.get("target_version"),
        Some(&Value::Null)
    );
    assert_eq!(fx.get(&asset).await.0, Status::NOT_FOUND);
    let (_, beat) = fx.post(heartbeat, json!({"leases":[lease]})).await;
    assert_eq!(beat["leases"][0]["token"], lease["token"]);
    assert!(beat["update"].is_null());
    let (status, _) = fx
        .post(
            &format!(
                "/api/v1/runs/{}/complete",
                lease["run_id"].as_str().unwrap()
            ),
            json!({"lease":lease,"status":"infra_error"}),
        )
        .await;
    assert_eq!(status, Status::OK);
    assert_eq!(fx.get(health).await.1["drained"], true);

    fs::remove_file(drain).unwrap();
    assert_eq!(fx.post(heartbeat, json!({})).await.1["update"], manifest);
    assert_eq!(fx.post(claim, json!({})).await.0, Status::OK);
    fx.stop().await;
}

#[tokio::test]
async fn catalog_reload_keeps_leases_and_rejects_invalid_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(dir.path().join("state.db")).unwrap());
    let base = concat!(
        include_str!("../../../factory.toml"),
        "\n[builder.codex]\nmodel = 'gpt-catalog-fixture'\neffort = 'high'\n",
        "[[builder.routes]]\nname = 'ui-fixture'\nrepo = 'factory'\nui = true\nrisk_tier = 't2'\ncli = 'claude'\n"
    );
    fs::write(dir.path().join("factory.toml"), base).unwrap();
    fs::write(
        dir.path().join("factory.local.toml"),
        "[factory]\nholdouts_dir = 'holdouts'\n[repos.factory]\npath = 'coordinator-checkout'",
    )
    .unwrap();
    let mut options = ServerOptions::new(
        FactoryConfig::load(dir.path()).unwrap(),
        store.clone(),
        dir.path().join("runs"),
    );
    options.bind = "127.0.0.1:0".parse().unwrap();
    options.config_root = Some(dir.path().into());
    options.server_token = Some("catalog-fixture".into());
    let server = start_server(options).await.unwrap();
    let base_url = format!("http://{}/api/v1", server.addr);
    let http = Client::new();
    assert_eq!(
        http.get(format!("{base_url}/config"))
            .send()
            .await
            .unwrap()
            .status(),
        Status::UNAUTHORIZED
    );
    let catalog = || {
        http.get(format!("{base_url}/config"))
            .bearer_auth("catalog-fixture")
    };
    let reply = catalog().send().await.unwrap().error_for_status().unwrap();
    let etag = reply.headers()["etag"].to_str().unwrap().to_owned();
    let body = reply.text().await.unwrap();
    let digest = sha256(body.as_bytes());
    assert_eq!(etag, format!("\"{digest}\""));
    assert!(!body.contains("coordinator-checkout"));
    let shared = FactoryConfig::parse(&body, None).unwrap();
    let builder = &shared.builder.defaults[&AgentCli::Codex];
    assert_eq!(builder.model.as_deref(), Some("gpt-catalog-fixture"));
    assert_eq!(builder.effort.as_deref(), Some("high"));
    assert_eq!(shared.builder.routes[0].name.as_deref(), Some("ui-fixture"));
    let preview: Value = http.post(format!("{base_url}/runs/plan"))
        .bearer_auth("catalog-fixture")
        .json(&json!({"repo": "factory", "task": "Style fixture", "risk_tier": "t0", "execution": {"ui": true}}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(preview["risk_tier"], "t2");
    assert_eq!(preview["builder"], "claude");
    assert_eq!(preview["options"]["builder_route"]["name"], "ui-fixture");
    assert_eq!(
        catalog()
            .header("if-none-match", &etag)
            .send()
            .await
            .unwrap()
            .status(),
        Status::NOT_MODIFIED
    );

    let registration = WorkerRegistration {
        worker_id: "catalog-worker".into(),
        build_id: None,
        label: "Catalog worker".into(),
        t3_environment_id: None,
        os: "linux".into(),
        arch: "x86_64".into(),
        tags: vec![],
        max_concurrency: 2,
    };
    store.register_worker(&registration).unwrap();
    let run = NewRun::new(
        "factory",
        "catalog test",
        BlueprintKind::Feature,
        RiskTier::T1,
        AgentCli::Codex,
    );
    store.enqueue(&run).unwrap();
    let request = |path: &str| {
        http.post(format!("{base_url}/workers/catalog-worker/{path}"))
            .bearer_auth("catalog-fixture")
    };
    let claim = request("claim")
        .json(&json!({"config_sha256":digest}))
        .send()
        .await
        .unwrap();
    assert_eq!(claim.headers()["x-factory-config-sha256"], digest);
    let claim: ClaimedRun = claim.json().await.unwrap();

    fs::write(
        dir.path().join("factory.toml"),
        base.replace("Coordinator-Linux-ARM64", "Reloaded fixture"),
    )
    .unwrap();
    let new_digest = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let reply = request("heartbeat")
                .json(&json!({"leases":[claim.lease]}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(reply["lost_run_ids"], json!([]));
            assert_eq!(reply["leases"][0]["token"], json!(claim.lease.token));
            let latest = reply["config_sha256"].as_str().unwrap();
            if latest != digest {
                break latest.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        server.state.config().fleet.devices["oracle-arm64"].label,
        "Reloaded fixture"
    );
    assert_eq!(
        server.state.config().repos["factory"].path,
        dir.path().join("coordinator-checkout")
    );
    let queued = NewRun::new(
        "factory",
        "another catalog test",
        BlueprintKind::Feature,
        RiskTier::T1,
        AgentCli::Codex,
    );
    store.enqueue(&queued).unwrap();
    let stale_claim = request("claim")
        .json(&json!({"config_sha256":digest}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_claim.status(), Status::NO_CONTENT);
    assert_eq!(stale_claim.headers()["x-factory-config-sha256"], new_digest);
    assert_eq!(
        store.get_run(queued.run_id).unwrap().unwrap().status,
        RunStatus::Queued
    );
    fs::write(dir.path().join("factory.toml"), "version = 999").unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let last_good = catalog().send().await.unwrap();
    assert_eq!(last_good.headers()["etag"], format!("\"{new_digest}\""));
    assert!(last_good.text().await.unwrap().contains("Reloaded fixture"));
    server.shutdown().await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn holdout_endpoint_requires_authentication_and_observes_changes() {
    use std::os::unix::fs::symlink;

    let fx = Fx::start(Some("holdout-fixture"), |_| {}).await;
    let endpoint = "/api/v1/holdouts/factory";
    let root = fx.dir.path().join("holdouts");
    let suite = root.join("factory");
    fs::create_dir_all(suite.join("fixtures")).unwrap();
    fs::write(suite.join("run.sh"), "exit 0\n").unwrap();
    fs::write(suite.join("fixtures/input"), "fixture").unwrap();
    assert_eq!(
        fx.http
            .get(format!("{}{endpoint}", fx.base))
            .send()
            .await
            .unwrap()
            .status(),
        Status::UNAUTHORIZED
    );
    let request = || fx.req(reqwest::Method::GET, endpoint);
    let response = request().send().await.unwrap().error_for_status().unwrap();
    let digest = response.headers()[holdout_bundle::DIGEST_HEADER]
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(response.headers()["etag"], format!("\"{digest}\""));
    let body = response.bytes().await.unwrap();
    assert_eq!(sha256(&body), digest);
    let bundle = holdout_bundle::Bundle::decode(&body).unwrap();
    assert_eq!(
        bundle.entries()["fixtures/input"].as_ref().unwrap().bytes,
        b"fixture"
    );

    fs::write(suite.join("run.sh"), "exit 77\n").unwrap();
    let changed = request().send().await.unwrap().error_for_status().unwrap();
    assert_ne!(changed.headers()[holdout_bundle::DIGEST_HEADER], digest);

    assert_eq!(
        fx.get("/api/v1/holdouts/factory%2Ffixtures").await.0,
        Status::NOT_FOUND
    );
    symlink(suite.join("run.sh"), suite.join("alias")).unwrap();
    assert_eq!(
        request().send().await.unwrap().status(),
        Status::SERVICE_UNAVAILABLE
    );
    fs::remove_dir_all(&suite).unwrap();
    assert_eq!(request().send().await.unwrap().status(), Status::NOT_FOUND);
    fx.stop().await;
}

#[tokio::test]
async fn only_fresh_observations_for_matching_managed_instances_reach_limits() {
    let fx = Fx::start(Some("token"), |_| {}).await;
    let store = SqliteStore::open(fx.dir.path().join("state.db")).unwrap();
    let now = crate::providers::now_epoch();
    for (priority, id) in [(1, "primary"), (2, "backup")] {
        store
            .upsert_provider_instance(&ProviderInstanceRecord {
                id: id.into(),
                provider: AgentCli::Codex,
                label: format!("Managed {id}"),
                display_name: None,
                accent_color: None,
                auth_kind: AccountKind::OAuth,
                account_fingerprint: None,
                display_identity: None,
                priority,
                enabled: true,
                expires_at: None,
                cooldown_until: (priority == 2).then_some(now + 60),
                last_error: None,
                last_refreshed_at: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
    }
    let (_, initial) = fx.get("/api/v1/limits").await;
    assert!(initial.get("workers").is_none());
    assert_eq!(initial["provider_instances"][0]["label"], "Managed primary");
    assert_eq!(initial["provider_instances"][1]["status"], "cooldown");

    let plan = |provider: &str, instance: Option<&str>, used: u8, age: i64| {
        json!({
            "provider":provider, "instance_id":instance, "checked_at":now - age, "windows":[
                {"id":"primary","label":"Session","kind":"session","used_percent":used}
            ]
        })
    };
    fx.register("one", &[]).await;
    let beat = "/api/v1/workers/one/heartbeat";
    for plans in [
        vec![
            plan("codex", Some("primary"), 25, 0),
            plan("codex", Some("backup"), 80, 0),
        ],
        vec![
            plan("codex", None, 88, 0),
            plan("codex", Some("unknown"), 61, 0),
            plan("claude", Some("primary"), 62, 0),
            plan("codex", Some("backup"), 40, 601),
            plan("codex", Some("backup"), 55, -600),
        ],
    ] {
        assert_eq!(
            fx.post(beat, json!({"plan_limits": plans})).await.0,
            Status::OK
        );
    }
    let (_, report) = fx.get("/api/v1/limits").await;
    let rows = report["provider_instances"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["plan_limits"]["windows"][0]["used_percent"], 25.0);
    assert_eq!(rows[1]["plan_limits"]["windows"][0]["used_percent"], 80.0);
    fx.stop().await;
}

#[derive(Debug, Clone)]
struct RecordedUpstreamReq {
    method: String,
    path_and_query: String,
    authorization: Option<String>,
    x_api_key: Option<String>,
    anthropic_version: Option<String>,
    body: String,
}

async fn spawn_mock_provider_upstream(
    valid_keys: Arc<std::sync::Mutex<Vec<String>>>,
    recorded: Arc<std::sync::Mutex<Vec<RecordedUpstreamReq>>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use axum::{
        body::Bytes,
        http::{HeaderMap, Method, Uri},
        routing::any,
    };

    let app = axum::Router::new().fallback(any(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let valid_keys = valid_keys.clone();
            let recorded = recorded.clone();
            async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let x_api_key = headers
                    .get("x-api-key")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let anthropic_version = headers
                    .get("anthropic-version")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let body_str = String::from_utf8_lossy(&body).into_owned();
                recorded.lock().unwrap().push(RecordedUpstreamReq {
                    method: method.to_string(),
                    path_and_query: uri
                        .path_and_query()
                        .map(|pq| pq.as_str().to_owned())
                        .unwrap_or_else(|| uri.path().to_owned()),
                    authorization: auth.clone(),
                    x_api_key: x_api_key.clone(),
                    anthropic_version,
                    body: body_str,
                });

                let supplied_key = auth
                    .as_deref()
                    .and_then(|v| v.strip_prefix("Bearer "))
                    .or(x_api_key.as_deref())
                    .unwrap_or_default()
                    .to_owned();
                let allowed = valid_keys.lock().unwrap().contains(&supplied_key);
                if uri.path() == "/v1/models" {
                    if allowed {
                        return (
                            axum::http::StatusCode::OK,
                            axum::Json(json!({ "data": [{ "id": "gpt-5" }] })),
                        );
                    }
                    return (
                        axum::http::StatusCode::UNAUTHORIZED,
                        axum::Json(json!({
                            "error": { "message": format!("Invalid API key provided: {supplied_key}") }
                        })),
                    );
                }
                if !allowed {
                    return (
                        axum::http::StatusCode::UNAUTHORIZED,
                        axum::Json(json!({ "error": { "message": "unauthorized" } })),
                    );
                }
                (
                    axum::http::StatusCode::OK,
                    axum::Json(json!({
                        "ok": true,
                        "path": uri.path(),
                        "echo": String::from_utf8_lossy(&body),
                    })),
                )
            }
        },
    )).layer(axum::middleware::map_response(|mut response: axum::response::Response| async move {
        response.headers_mut().insert("x-ratelimit-remaining-requests", "27".parse().unwrap());
        response
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock upstream");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn provider_display_overrides_are_validated_scoped_and_clearable() {
    let fx = Fx::start(Some("coord-tok"), |_| {}).await;
    let store = &fx.handle.as_ref().unwrap().state.store;
    for id in ["blue", "green"] {
        store
            .upsert_provider_instance(&oauth_record(id, providers::now_epoch(), None))
            .unwrap();
    }
    let patch = |body: Value| {
        fx.req(reqwest::Method::PATCH, "/api/v1/providers/blue")
            .json(&body)
    };
    let saved = patch(json!({"display_name":"  Work  ", "accent_color":"#F0Ab00"}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), Status::OK);
    let body: Value = saved.json().await.unwrap();
    assert_eq!(body["provider"]["display_name"], "Work");
    assert_eq!(body["provider"]["accent_color"], "#f0ab00");
    assert_eq!(body["provider"]["label"], "blue");

    for invalid in [
        json!({"display_name":"x".repeat(129)}),
        json!({"display_name":"a\nb"}),
        json!({"accent_color":"#123"}),
        json!({"accent_color":"#12345Z", "display_name":"Rejected"}),
        json!({"accent_color":"rgb(0,0,0)"}),
        json!({"accent_color":"#abcdef00"}),
    ] {
        assert_eq!(
            patch(invalid).send().await.unwrap().status(),
            Status::BAD_REQUEST
        );
    }
    let (_, limits) = fx.get("/api/v1/limits").await;
    let entries = &limits["provider_instances"];
    assert_eq!(entries[0]["id"], "blue");
    assert_eq!(entries[0]["display_name"], "Work");
    assert_eq!(entries[0]["accent_color"], "#f0ab00");
    assert!(entries[1].get("display_name").is_none());
    assert!(entries[1].get("accent_color").is_none());

    let cleared: Value = patch(json!({"display_name":"   "}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(cleared["provider"].get("display_name").is_none());
    assert_eq!(cleared["provider"]["accent_color"], "#f0ab00");
    assert_eq!(
        patch(json!({"accent_color":""}))
            .send()
            .await
            .unwrap()
            .status(),
        Status::OK
    );
    let (_, list) = fx.get("/api/v1/providers").await;
    assert!(list["providers"][0].get("accent_color").is_none());
    assert_eq!(list["providers"][0]["label"], "blue");
    fx.stop().await;
}

#[tokio::test]
async fn provider_api_key_crud_validation_test_and_delete_removes_secret() {
    let valid_keys = Arc::new(std::sync::Mutex::new(vec!["sk-test-0000001234".to_owned()]));
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (upstream_url, upstream_task) =
        spawn_mock_provider_upstream(valid_keys.clone(), recorded.clone()).await;

    let fx = Fx::start(Some("coord-tok"), |_| {}).await;
    let mut events = fx.handle.as_ref().unwrap().state.events.subscribe();

    // Unauthenticated provider list is rejected.
    let unauth = fx
        .http
        .get(format!("{}/api/v1/providers", fx.base))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), Status::UNAUTHORIZED);

    let (status, initial) = fx.get("/api/v1/providers").await;
    assert_eq!(status, Status::OK);
    assert_eq!(initial["providers"], json!([]));

    // Off-host cleartext HTTP base URL is rejected.
    let (status, _) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "codex",
                "label": "Bad URL",
                "api_key": "sk-test-0000001234",
                "base_url": "http://example.com",
                "validate": false
            }),
        )
        .await;
    assert_eq!(status, Status::BAD_REQUEST);

    // Invalid key fails validation with 422 and never leaks raw key in error text.
    let bad_key = "sk-test-0000009999";
    let (status, rejected) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "codex",
                "label": "Rejected Key",
                "api_key": bad_key,
                "base_url": upstream_url
            }),
        )
        .await;
    assert_eq!(status, Status::UNPROCESSABLE_ENTITY, "{rejected}");
    let err_msg = rejected["error"].as_str().unwrap_or("");
    assert!(!err_msg.contains(bad_key), "raw key leaked: {err_msg}");
    assert!(err_msg.contains("REDACTED") || err_msg.contains("rejected"));

    // Valid key is validated, persisted, masked, and broadcasts providers_updated.
    let good_key = "sk-test-0000001234";
    let (status, created) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "codex",
                "label": "Primary OpenAI",
                "api_key": good_key,
                "base_url": upstream_url,
                "priority": 10
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{created}");
    let serialized_created = serde_json::to_string(&created).unwrap();
    assert!(!serialized_created.contains(good_key));
    let id = created["provider"]["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("codex_"));
    assert_eq!(created["provider"]["label"], "Primary OpenAI");
    assert_eq!(created["provider"]["priority"], 10);
    assert_eq!(created["provider"]["enabled"], true);
    assert_eq!(created["provider"]["status"], "connected");
    assert_eq!(created["provider"]["display_identity"], "sk-...1234");
    assert!(
        created["provider"]["account_fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("acct_")
    );

    let secret_path = fx
        .handle
        .as_ref()
        .unwrap()
        .state
        .secrets
        .secret_path(AgentCli::Codex, &id);
    assert!(secret_path.is_file(), "secret file should exist on disk");

    let ev = events.try_recv().expect("providers_updated event");
    assert_eq!(ev.kind, "providers_updated");
    assert_eq!(ev.data["type"], "provider_created");
    assert!(!ev.data.to_string().contains(good_key));

    // GET lists the instance.
    let (status, listed) = fx.get("/api/v1/providers").await;
    assert_eq!(status, Status::OK);
    assert_eq!(listed["providers"].as_array().unwrap().len(), 1);
    assert_eq!(listed["providers"][0]["id"], id);

    // PATCH updates label, priority, and enabled; missing id returns 404.
    let patch_resp = fx
        .req(reqwest::Method::PATCH, &format!("/api/v1/providers/{id}"))
        .json(&json!({ "label": "Renamed OpenAI", "priority": 5, "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), Status::OK);
    let patched: Value = patch_resp.json().await.unwrap();
    assert_eq!(patched["provider"]["label"], "Renamed OpenAI");
    assert_eq!(patched["provider"]["priority"], 5);
    assert_eq!(patched["provider"]["enabled"], false);
    assert_eq!(patched["provider"]["status"], "disabled");

    let missing_patch = fx
        .req(
            reqwest::Method::PATCH,
            "/api/v1/providers/codex_doesnotexist",
        )
        .json(&json!({ "priority": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_patch.status(), Status::NOT_FOUND);

    // Re-enable before testing health endpoint.
    let reenable = fx
        .req(reqwest::Method::PATCH, &format!("/api/v1/providers/{id}"))
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(reenable.status(), Status::OK);

    // POST /test succeeds while key is accepted, then records error when revoked upstream.
    let (status, test_ok) = fx
        .post(&format!("/api/v1/providers/{id}/test"), Value::Null)
        .await;
    assert_eq!(status, Status::OK, "{test_ok}");
    assert_eq!(test_ok["ok"], true);
    assert_eq!(test_ok["provider"]["status"], "connected");

    valid_keys.lock().unwrap().clear();
    let (status, test_fail) = fx
        .post(&format!("/api/v1/providers/{id}/test"), Value::Null)
        .await;
    assert_eq!(status, Status::OK, "{test_fail}");
    assert_eq!(test_fail["ok"], false);
    assert_eq!(test_fail["provider"]["status"], "error");
    assert!(!test_fail.to_string().contains(good_key));

    // DELETE removes both DB metadata and secret file on disk.
    let del_resp = fx
        .req(reqwest::Method::DELETE, &format!("/api/v1/providers/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), Status::OK);
    let del_body: Value = del_resp.json().await.unwrap();
    assert_eq!(del_body["deleted"], true);
    assert!(!secret_path.exists(), "secret file must be deleted");

    let del_again = fx
        .req(reqwest::Method::DELETE, &format!("/api/v1/providers/{id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_again.status(), Status::OK);
    assert_eq!(del_again.json::<Value>().await.unwrap()["deleted"], false);

    upstream_task.abort();
    fx.stop().await;
}

#[tokio::test]
async fn lease_credentials_and_proxy_relay_enforce_leases_tokens_and_key_injection() {
    let openai_key = "sk-test-0000009999";
    let claude_key = "sk-ant-0000008888";
    let valid_keys = Arc::new(std::sync::Mutex::new(vec![
        openai_key.to_owned(),
        claude_key.to_owned(),
    ]));
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (upstream_url, upstream_task) =
        spawn_mock_provider_upstream(valid_keys, recorded.clone()).await;

    let fx = Fx::start(Some("coord-secret"), |_| {}).await;
    fx.register("worker-a", &["rust"]).await;
    fx.register("worker-b", &["rust"]).await;

    let run = fx
        .enqueue(json!({ "repo": "factory", "task": "Relay integration test" }))
        .await;
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let (status, claimed) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::OK, "{claimed}");

    // Non-lease worker is rejected with 403.
    let (status, _) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
            json!({ "worker_id": "worker-b", "provider": "codex" }),
        )
        .await;
    assert_eq!(status, Status::FORBIDDEN);

    // Active lease holder gets 204 when no providers are configured.
    let empty_resp = fx
        .req(
            reqwest::Method::POST,
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
        )
        .json(&json!({ "worker_id": "worker-a", "provider": "codex" }))
        .send()
        .await
        .unwrap();
    assert_eq!(empty_resp.status(), Status::NO_CONTENT);

    // Create Codex and Claude providers pointing at the mock upstream.
    let (status, codex_prov) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "codex",
                "label": "Codex Relay",
                "api_key": openai_key,
                "base_url": upstream_url,
                "validate": false
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{codex_prov}");
    let codex_id = codex_prov["provider"]["id"].as_str().unwrap().to_owned();

    let (status, claude_prov) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "claude",
                "label": "Claude Relay",
                "api_key": claude_key,
                "base_url": upstream_url,
                "validate": false
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{claude_prov}");
    let claude_id = claude_prov["provider"]["id"].as_str().unwrap().to_owned();

    // Active lease holder receives CoordinatorProxy grants with fpl_ lease tokens.
    let (status, codex_grant) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
            json!({ "worker_id": "worker-a", "provider": "codex" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{codex_grant}");
    assert_eq!(codex_grant["kind"], "coordinator_proxy");
    assert_eq!(codex_grant["instance_id"], codex_id);
    assert_eq!(codex_grant["relay_path"], "/api/v1/worker/proxy/openai");
    let codex_token = codex_grant["lease_token"].as_str().unwrap().to_owned();
    assert!(codex_token.starts_with("fpl_"));

    let (status, claude_grant) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
            json!({ "worker_id": "worker-a", "provider": "claude" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{claude_grant}");
    assert_eq!(claude_grant["kind"], "coordinator_proxy");
    assert_eq!(claude_grant["instance_id"], claude_id);
    assert_eq!(claude_grant["relay_path"], "/api/v1/worker/proxy/anthropic");
    let claude_token = claude_grant["lease_token"].as_str().unwrap().to_owned();
    assert!(claude_token.starts_with("fpl_"));

    // Relay forwards OpenAI request using ONLY the fpl_ lease token (no FACTORY_SERVER_TOKEN).
    let openai_resp = fx
        .http
        .post(format!(
            "{}/api/v1/worker/proxy/openai/v1/responses?stream=false",
            fx.base
        ))
        .bearer_auth(&codex_token)
        .json(&json!({ "model": "gpt-5", "input": "hello" }))
        .send()
        .await
        .unwrap();
    assert_eq!(openai_resp.status(), Status::OK);
    let openai_body: Value = openai_resp.json().await.unwrap();
    assert_eq!(openai_body["ok"], true);
    assert_eq!(openai_body["path"], "/v1/responses");
    let (_, limits) = fx.get("/api/v1/limits").await;
    let instances = limits["provider_instances"].as_array().unwrap();
    let api = instances.iter().find(|i| i["id"] == codex_id).unwrap();
    assert_eq!(api["rate_limits"]["requests"]["remaining"], 27);
    assert!(instances.iter().find(|i| i["id"] == claude_id).unwrap()["rate_limits"].is_null());
    assert!(!limits.to_string().contains(openai_key));

    {
        let reqs = recorded.lock().unwrap();
        let last = reqs.last().expect("recorded openai req");
        assert_eq!(last.method, "POST");
        assert_eq!(last.path_and_query, "/v1/responses?stream=false");
        assert!(last.body.contains("\"hello\""));
        assert_eq!(
            last.authorization.as_deref(),
            Some(format!("Bearer {openai_key}").as_str())
        );
        assert!(
            !last
                .authorization
                .as_deref()
                .unwrap_or("")
                .contains(&codex_token)
        );
    }

    // Relay forwards Anthropic request using x-api-key: fpl_... (no FACTORY_SERVER_TOKEN).
    let claude_resp = fx
        .http
        .post(format!(
            "{}/api/v1/worker/proxy/anthropic/v1/messages",
            fx.base
        ))
        .header("x-api-key", &claude_token)
        .json(&json!({ "model": "claude-sonnet-4-5", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(claude_resp.status(), Status::OK);
    {
        let reqs = recorded.lock().unwrap();
        let last = reqs.last().expect("recorded anthropic req");
        assert_eq!(last.path_and_query, "/v1/messages");
        assert_eq!(last.x_api_key.as_deref(), Some(claude_key));
        assert_eq!(
            last.anthropic_version.as_deref(),
            Some(factory_proxy::DEFAULT_ANTHROPIC_VERSION)
        );
    }

    // Missing or invalid lease token -> 401.
    let no_tok = fx
        .http
        .post(format!(
            "{}/api/v1/worker/proxy/openai/v1/responses",
            fx.base
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_tok.status(), Status::UNAUTHORIZED);

    let bad_tok = fx
        .http
        .post(format!(
            "{}/api/v1/worker/proxy/openai/v1/responses",
            fx.base
        ))
        .bearer_auth("fpl_00000000-0000-0000-0000-000000000000")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_tok.status(), Status::UNAUTHORIZED);

    // Provider mismatch (Codex token against Anthropic relay) -> 401.
    let wrong_provider = fx
        .http
        .post(format!(
            "{}/api/v1/worker/proxy/anthropic/v1/messages",
            fx.base
        ))
        .header("x-api-key", &codex_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_provider.status(), Status::UNAUTHORIZED);

    // Disallowed upstream endpoint -> 403.
    let forbidden_endpoint = fx
        .http
        .post(format!("{}/api/v1/worker/proxy/openai/v1/files", fx.base))
        .bearer_auth(&codex_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_endpoint.status(), Status::FORBIDDEN);

    // Revoking the run lease (via cancel) makes the active fpl_ lease token fail with 403.
    let (status, _) = fx
        .post(&format!("/api/v1/runs/{run_id}/cancel"), Value::Null)
        .await;
    assert_eq!(status, Status::OK);

    let revoked = fx
        .http
        .post(format!(
            "{}/api/v1/worker/proxy/openai/v1/responses",
            fx.base
        ))
        .bearer_auth(&codex_token)
        .json(&json!({ "model": "gpt-5", "input": "after-cancel" }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), Status::FORBIDDEN);

    upstream_task.abort();
    fx.stop().await;
}

#[tokio::test]
async fn quota_hit_cooldown_rotates_next_credential_request_to_second_instance() {
    let fx = Fx::start(Some("coord-secret"), |_| {}).await;
    fx.register("worker-a", &["rust"]).await;
    fx.register("worker-b", &["rust"]).await;

    let run = fx
        .enqueue(json!({ "repo": "factory", "task": "Quota rotation test" }))
        .await;
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let (status, _) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::OK);

    let (status, first) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "codex",
                "label": "Codex Primary",
                "api_key": "sk-test-0000001111",
                "priority": 10,
                "validate": false
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{first}");
    let primary_id = first["provider"]["id"].as_str().unwrap().to_owned();

    let (status, second) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "codex",
                "label": "Codex Secondary",
                "api_key": "sk-test-0000002222",
                "priority": 20,
                "validate": false
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{second}");
    let secondary_id = second["provider"]["id"].as_str().unwrap().to_owned();

    // First grant picks the higher-priority primary instance.
    let (status, grant1) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
            json!({ "worker_id": "worker-a", "provider": "codex" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{grant1}");
    assert_eq!(grant1["instance_id"], primary_id);

    // Non-lease worker cannot report quota hits.
    let (status, _) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/quota-hit"),
            json!({
                "worker_id": "worker-b",
                "instance_id": primary_id,
                "cooldown_sec": 120,
                "reason": "429 too many requests"
            }),
        )
        .await;
    assert_eq!(status, Status::FORBIDDEN);

    // Active lease holder records cooldown on primary.
    let (status, hit) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/quota-hit"),
            json!({
                "worker_id": "worker-a",
                "instance_id": primary_id,
                "cooldown_sec": 120,
                "reason": "429 rate limit exceeded"
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{hit}");
    assert_eq!(hit["ok"], true);

    // Provider summary reflects active cooldown.
    let (status, list) = fx.get("/api/v1/providers").await;
    assert_eq!(status, Status::OK);
    let primary_summary = list["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == primary_id)
        .unwrap();
    assert_eq!(primary_summary["status"], "cooldown");
    assert!(
        primary_summary["cooldown_remaining_sec"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );

    // Next credential request automatically rotates to secondary.
    let (status, grant2) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
            json!({ "worker_id": "worker-a", "provider": "codex" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{grant2}");
    assert_eq!(grant2["instance_id"], secondary_id);

    // Once secondary is also in tried_instance_ids, Coordinator returns 204.
    let exhausted = fx
        .req(
            reqwest::Method::POST,
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
        )
        .json(&json!({
            "worker_id": "worker-a",
            "provider": "codex",
            "tried_instance_ids": [secondary_id]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(exhausted.status(), Status::NO_CONTENT);

    fx.stop().await;
}

// ---------------------------------------------------------------- Milestone 1B OAuth tests

fn make_test_jwt(payload: Value) -> String {
    let header = base64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let body = base64url_encode(payload.to_string().as_bytes());
    format!("{header}.{body}.testsig")
}

#[derive(Debug, Default)]
struct MockOAuthState {
    token_requests: Vec<std::collections::BTreeMap<String, String>>,
    device_polls_before_ok: usize,
    device_poll_count: usize,
    device_fail_error: Option<String>,
    exchange_gate: Option<Arc<tokio::sync::Barrier>>,
    refresh_count: usize,
    refresh_delay_ms: u64,
    fail_temporarily: bool,
    earliest_refresh_at: Option<Value>,
    fail_refresh_tokens: Vec<String>,
    next_access_token: String,
    next_refresh_token: String,
    next_email: String,
    next_account_id: String,
}

fn parse_mock_token_params(
    headers: &axum::http::HeaderMap,
    body: &[u8],
) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    let is_json = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("application/json"));
    if is_json {
        if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(body) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    map.insert(k, s.to_owned());
                }
            }
        }
        return map;
    }
    let synthetic = format!("https://mock.invalid/?{}", String::from_utf8_lossy(body));
    if let Ok(parsed) = reqwest::Url::parse(&synthetic) {
        for (k, v) in parsed.query_pairs() {
            map.insert(k.into_owned(), v.into_owned());
        }
    }
    map
}

async fn spawn_mock_oauth_server(
    state: Arc<std::sync::Mutex<MockOAuthState>>,
) -> (String, tokio::task::JoinHandle<()>) {
    use axum::{
        body::Bytes,
        http::{HeaderMap, StatusCode},
        routing::post,
    };

    let device_state = state.clone();
    let openai_device_token_state = state.clone();
    let token_state = state.clone();
    let app = axum::Router::new()
        .route(
            "/device/code",
            post(move || {
                let _ = device_state.clone();
                async move {
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "device_code": "oauth-test-device-0001",
                            "user_code": "ABCD-1234",
                            "verification_uri": "https://auth.example.test/device",
                            "interval": 0,
                            "expires_in": 600
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/accounts/deviceauth/usercode",
            post(|| async {
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "device_auth_id": "oauth-test-devauth-0001",
                        "user_code": "WXYZ-9876",
                        "interval": "0",
                        "expires_in": 600
                    })),
                )
            }),
        )
        .route(
            "/api/accounts/deviceauth/token",
            post(move || {
                let state = openai_device_token_state.clone();
                async move {
                    let mut guard = state.lock().unwrap();
                    if guard.device_polls_before_ok > 0 {
                        guard.device_polls_before_ok -= 1;
                        return (
                            StatusCode::FORBIDDEN,
                            axum::Json(json!({
                                "error": { "code": "deviceauth_authorization_pending" }
                            })),
                        );
                    }
                    (
                        StatusCode::OK,
                        axum::Json(json!({
                            "authorization_code": "openai_dev_auth_code_01",
                            "code_verifier": "openai_dev_verifier_01"
                        })),
                    )
                }
            }),
        )
        .route(
            "/oauth/token",
            post(move |headers: HeaderMap, body: Bytes| {
                let state = token_state.clone();
                async move {
                    let params = parse_mock_token_params(&headers, &body);
                    let grant_type = params.get("grant_type").cloned().unwrap_or_default();
                    let (delay_ms, exchange_gate) = {
                        let mut guard = state.lock().unwrap();
                        guard.token_requests.push(params.clone());
                        let delay = if grant_type == "refresh_token" {
                            guard.refresh_delay_ms
                        } else {
                            0
                        };
                        (delay, guard.exchange_gate.take())
                    };
                    if let Some(gate) = exchange_gate {
                        gate.wait().await;
                        gate.wait().await;
                    }
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }

                    let mut guard = state.lock().unwrap();
                    match grant_type.as_str() {
                        "urn:ietf:params:oauth:grant-type:device_code" => {
                            if let Some(err) = guard.device_fail_error.clone() {
                                return (
                                    StatusCode::BAD_REQUEST,
                                    axum::Json(json!({
                                        "error": err,
                                        "error_description": "simulated device error"
                                    })),
                                );
                            }
                            guard.device_poll_count += 1;
                            if guard.device_poll_count <= guard.device_polls_before_ok {
                                return (
                                    StatusCode::BAD_REQUEST,
                                    axum::Json(json!({
                                        "error": "authorization_pending",
                                        "error_description": "waiting for user approval"
                                    })),
                                );
                            }
                            let id_token = make_test_jwt(json!({
                                "email": guard.next_email,
                                "sub": guard.next_account_id,
                                "https://api.openai.com/auth": {
                                    "chatgpt_account_id": guard.next_account_id
                                }
                            }));
                            (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "access_token": guard.next_access_token,
                                    "refresh_token": guard.next_refresh_token,
                                    "id_token": id_token,
                                    "expires_in": 3600,
                                    "token_type": "Bearer"
                                })),
                            )
                        }
                        "refresh_token" => {
                            guard.refresh_count += 1;
                            if guard.fail_temporarily {
                                return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({"error":"temporarily_unavailable"})));
                            }
                            let supplied = params.get("refresh_token").cloned().unwrap_or_default();
                            if guard.fail_refresh_tokens.contains(&supplied) {
                                return (
                                    StatusCode::UNAUTHORIZED,
                                    axum::Json(json!({
                                        "error": "invalid_grant",
                                        "error_description": format!("refresh token revoked: {supplied}")
                                    })),
                                );
                            }
                            let id_token = make_test_jwt(json!({
                                "email": guard.next_email,
                                "sub": guard.next_account_id,
                            }));
                            (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "access_token": guard.next_access_token,
                                    "refresh_token": guard.next_refresh_token,
                                    "id_token": id_token,
                                    "earliest_refresh_at": guard.earliest_refresh_at,
                                    "expires_in": 3600,
                                    "token_type": "Bearer"
                                })),
                            )
                        }
                        "authorization_code" => {
                            let id_token = make_test_jwt(json!({
                                "email": guard.next_email,
                                "sub": guard.next_account_id,
                                "https://api.openai.com/auth": {
                                    "chatgpt_account_id": guard.next_account_id
                                }
                            }));
                            (
                                StatusCode::OK,
                                axum::Json(json!({
                                    "access_token": guard.next_access_token,
                                    "refresh_token": guard.next_refresh_token,
                                    "id_token": id_token,
                                    "expires_in": 3600,
                                    "token_type": "Bearer"
                                })),
                            )
                        }
                        _ => (
                            StatusCode::BAD_REQUEST,
                            axum::Json(json!({ "error": "unsupported_grant_type" })),
                        ),
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock oauth");
    let addr = listener.local_addr().expect("mock oauth addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

fn mock_oauth_configs(base: &str) -> OAuthConfigMap {
    let mut map = OAuthConfigMap::from_env();
    map.insert(
        AgentCli::Codex,
        OAuthProviderConfig {
            authorize_url: format!("{base}/oauth/authorize"),
            token_url: format!("{base}/oauth/token"),
            device_auth_url: Some(format!("{base}/device/code")),
            device_token_url: None,
            device_client_id: None,
            client_id: "test-codex-client".to_owned(),
            client_secret: None,
            scopes: "openid profile email offline_access".to_owned(),
            resource: None,
            default_method: ProviderAuthMethod::OAuthPkce,
            supports_device_code: true,
            default_redirect_uri: None,
            json_token_requests: false,
            use_cli_login: false,
            cli_login_bin: None,
        },
    );
    map.insert(
        AgentCli::Claude,
        OAuthProviderConfig {
            authorize_url: format!("{base}/oauth/authorize"),
            token_url: format!("{base}/oauth/token"),
            device_auth_url: None,
            device_token_url: None,
            device_client_id: None,
            client_id: "test-claude-client".to_owned(),
            client_secret: None,
            scopes: "user:profile user:inference".to_owned(),
            resource: None,
            default_method: ProviderAuthMethod::OAuthCodePaste,
            supports_device_code: false,
            default_redirect_uri: Some(
                "https://console.anthropic.com/oauth/code/callback".to_owned(),
            ),
            json_token_requests: true,
            use_cli_login: false,
            cli_login_bin: None,
        },
    );
    map.insert(
        AgentCli::Antigravity,
        OAuthProviderConfig {
            authorize_url: format!("{base}/o/oauth2/v2/auth"),
            token_url: format!("{base}/oauth/token"),
            device_auth_url: None,
            device_token_url: None,
            device_client_id: None,
            client_id: "test-agy-client".to_owned(),
            client_secret: None,
            scopes: "openid email profile".to_owned(),
            resource: None,
            default_method: ProviderAuthMethod::OAuthPkce,
            supports_device_code: false,
            default_redirect_uri: None,
            json_token_requests: false,
            use_cli_login: false,
            cli_login_bin: None,
        },
    );
    map
}

#[tokio::test]
async fn oauth_pkce_browser_callback_persists_instance_secret_and_escapes_errors() {
    let mock_state = Arc::new(std::sync::Mutex::new(MockOAuthState {
        next_access_token: "oauth-test-access-0001".to_owned(),
        next_refresh_token: "oauth-test-refresh-0001".to_owned(),
        next_email: "dev@example.com".to_owned(),
        next_account_id: "acct_chatgpt_01".to_owned(),
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let fx = Fx::start_with_oauth(Some("coord-tok"), mock_oauth_configs(&mock_url)).await;
    let mut events = fx.handle.as_ref().unwrap().state.events.subscribe();

    // Unauthenticated start is rejected.
    let unauth = fx
        .http
        .post(format!("{}/api/v1/providers/auth/start", fx.base))
        .json(&json!({ "provider": "codex" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), Status::UNAUTHORIZED);

    // Non-http(s) callback_base_url is rejected.
    let (status, bad_cb) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({
                "provider": "codex",
                "callback_base_url": "javascript:alert(1)"
            }),
        )
        .await;
    assert_eq!(status, Status::BAD_REQUEST, "{bad_cb}");

    // Start PKCE flow for Codex.
    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({
                "provider": "codex",
                "method": "oauth_pkce",
                "label": "Codex Sub",
                "priority": 15,
                "callback_base_url": fx.base
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    let flow = &started["flow"];
    let flow_id = flow["flow_id"].as_str().unwrap().to_owned();
    assert_eq!(flow["method"], "oauth_pkce");
    assert_eq!(flow["status"], "pending_browser");

    let auth_url = reqwest::Url::parse(flow["auth_url"].as_str().unwrap()).unwrap();
    let qp: std::collections::BTreeMap<String, String> = auth_url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(
        qp.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        qp.get("redirect_uri").map(String::as_str),
        Some(format!("{}/api/v1/providers/auth/callback", fx.base).as_str())
    );
    let state_nonce = qp.get("state").unwrap().clone();
    let challenge = qp.get("code_challenge").unwrap().clone();

    // Browser redirect arrives WITHOUT bearer token (exempt in auth.rs, gated by state nonce).
    let cb_resp = fx
        .http
        .get(format!(
            "{}/api/v1/providers/auth/callback?code=auth-code-0001&state={state_nonce}",
            fx.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_resp.status(), Status::OK);
    assert_eq!(
        cb_resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        cb_resp
            .headers()
            .get(reqwest::header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("default-src 'none'; style-src 'unsafe-inline'")
    );
    let html = cb_resp.text().await.unwrap();
    assert!(html.contains("Connected to Factory"), "{html}");
    assert!(
        html.contains("You can close this tab and return to Factory."),
        "{html}"
    );
    assert!(!html.contains("<script"), "{html}");

    // Verify PKCE S256 verifier sent to token endpoint matches the challenge in auth_url.
    {
        let guard = mock_state.lock().unwrap();
        assert_eq!(guard.token_requests.len(), 1);
        let req = &guard.token_requests[0];
        let verifier = req.get("code_verifier").unwrap();
        assert_eq!(pkce_code_challenge_s256(verifier), challenge);
        assert_eq!(req.get("code").map(String::as_str), Some("auth-code-0001"));
    }

    // Flow status now reports completed with instance summary and zero secrets.
    let (status, polled) = fx.get(&format!("/api/v1/providers/auth/{flow_id}")).await;
    assert_eq!(status, Status::OK, "{polled}");
    assert_eq!(polled["flow"]["status"], "completed");
    let instance_id = polled["flow"]["instance"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(polled["flow"]["instance"]["auth_kind"], "oauth");
    assert_eq!(
        polled["flow"]["instance"]["display_identity"],
        "dev@example.com"
    );
    assert_eq!(polled["flow"]["instance"]["priority"], 15);
    let polled_str = polled.to_string();
    assert!(!polled_str.contains("oauth-test-access-0001"));
    assert!(!polled_str.contains("oauth-test-refresh-0001"));

    // Secret file exists on disk in ServerSecretStore.
    let saved_secret = fx
        .handle
        .as_ref()
        .unwrap()
        .state
        .secrets
        .get(AgentCli::Codex, &instance_id)
        .unwrap()
        .expect("saved OAuth secret");
    match saved_secret {
        ProviderSecretPayload::OAuth {
            access_token,
            refresh_token,
            account_id,
            ..
        } => {
            assert_eq!(access_token, "oauth-test-access-0001");
            assert_eq!(refresh_token.as_deref(), Some("oauth-test-refresh-0001"));
            assert_eq!(account_id.as_deref(), Some("acct_chatgpt_01"));
        }
        other => panic!("expected OAuth secret, got {other:?}"),
    }

    // SSE event emitted with zero secrets.
    let ev = tokio::time::timeout(Duration::from_secs(10), events.recv())
        .await
        .expect("sse event")
        .expect("sse ok");
    assert_eq!(ev.kind, "providers_updated");
    assert!(!ev.data.to_string().contains("oauth-test-access-0001"));

    // Error callback escapes untrusted HTML in error_description.
    let (status, err_start) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "codex", "callback_base_url": fx.base }),
        )
        .await;
    assert_eq!(status, Status::CREATED);
    let err_flow_id = err_start["flow"]["flow_id"].as_str().unwrap().to_owned();
    let err_auth_url =
        reqwest::Url::parse(err_start["flow"]["auth_url"].as_str().unwrap()).unwrap();
    let err_state = err_auth_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    let err_cb = fx
        .http
        .get(format!(
            "{}/api/v1/providers/auth/callback?error=access_denied&error_description=%3Cscript%3Ealert(1)%3C/script%3E&state={err_state}",
            fx.base
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(err_cb.status(), Status::BAD_REQUEST);
    let err_html = err_cb.text().await.unwrap();
    assert!(
        !err_html.contains("<script>alert(1)</script>"),
        "{err_html}"
    );
    assert!(
        err_html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{err_html}"
    );
    let (_, err_polled) = fx
        .get(&format!("/api/v1/providers/auth/{err_flow_id}"))
        .await;
    assert_eq!(err_polled["flow"]["status"], "failed");

    fx.stop().await;
    mock_task.abort();
}

#[tokio::test]
async fn oauth_code_paste_rejects_bad_state_completes_and_reconnects_in_place() {
    let mock_state = Arc::new(std::sync::Mutex::new(MockOAuthState {
        next_access_token: "oauth-test-claude-0001".to_owned(),
        next_refresh_token: "oauth-test-claude-ref-0001".to_owned(),
        next_email: "claude-user@example.com".to_owned(),
        next_account_id: "org_claude_01".to_owned(),
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let fx = Fx::start_with_oauth(Some("coord-tok"), mock_oauth_configs(&mock_url)).await;

    // Start Claude flow (defaults to oauth_code_paste).
    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "claude", "label": "Claude Pro" }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    let flow_id = started["flow"]["flow_id"].as_str().unwrap().to_owned();
    assert_eq!(started["flow"]["method"], "oauth_code_paste");
    assert_eq!(started["flow"]["status"], "pending_code_paste");

    let auth_url = reqwest::Url::parse(started["flow"]["auth_url"].as_str().unwrap()).unwrap();
    let state_nonce = auth_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();

    // Mismatched state is rejected with 400 and does NOT consume the flow.
    let (status, bad_state) = fx
        .post(
            &format!("/api/v1/providers/auth/{flow_id}/complete"),
            json!({ "code_or_url": "claude-code-0001#wrong-state-value" }),
        )
        .await;
    assert_eq!(status, Status::BAD_REQUEST, "{bad_state}");

    // Valid code#state completes the flow.
    let (status, completed) = fx
        .post(
            &format!("/api/v1/providers/auth/{flow_id}/complete"),
            json!({ "code_or_url": format!("claude-code-0001#{state_nonce}") }),
        )
        .await;
    assert_eq!(status, Status::OK, "{completed}");
    assert_eq!(completed["flow"]["status"], "completed");
    let instance_id = completed["flow"]["instance"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(completed["flow"]["instance"]["label"], "Claude Pro");
    assert_eq!(
        completed["flow"]["instance"]["display_identity"],
        "claude-user@example.com"
    );

    // Reconnect the SAME instance in place via pasted callback URL.
    {
        let mut guard = mock_state.lock().unwrap();
        guard.next_access_token = "oauth-test-claude-0002".to_owned();
        guard.next_refresh_token = "oauth-test-claude-ref-0002".to_owned();
    }
    let (status, reconnect_start) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({
                "provider": "claude",
                "reconnect_instance_id": instance_id
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{reconnect_start}");
    let re_flow_id = reconnect_start["flow"]["flow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let re_auth_url =
        reqwest::Url::parse(reconnect_start["flow"]["auth_url"].as_str().unwrap()).unwrap();
    let re_state = re_auth_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();

    // A reconnect must keep edits made while browser sign-in was in progress.
    let edit = fx
        .req(
            reqwest::Method::PATCH,
            &format!("/api/v1/providers/{instance_id}"),
        )
        .json(&json!({"display_name":"Work", "accent_color":"#2563eb"}))
        .send()
        .await
        .unwrap();
    assert_eq!(edit.status(), Status::OK);
    let (status, re_done) = fx
        .post(
            &format!("/api/v1/providers/auth/{re_flow_id}/complete"),
            json!({
                "code_or_url": format!("https://console.anthropic.com/oauth/code/callback?code=claude-code-0002&state={re_state}")
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{re_done}");
    assert_eq!(re_done["flow"]["instance"]["id"], instance_id);
    assert_eq!(re_done["flow"]["instance"]["display_name"], "Work");
    assert_eq!(re_done["flow"]["instance"]["accent_color"], "#2563eb");

    // Provider list still has exactly 1 instance and secret was updated in place.
    let (status, list) = fx.get("/api/v1/providers").await;
    assert_eq!(status, Status::OK);
    assert_eq!(list["providers"].as_array().unwrap().len(), 1);
    let secret = fx
        .handle
        .as_ref()
        .unwrap()
        .state
        .secrets
        .get(AgentCli::Claude, &instance_id)
        .unwrap()
        .unwrap();
    match secret {
        ProviderSecretPayload::OAuth {
            access_token,
            refresh_token,
            ..
        } => {
            assert_eq!(access_token, "oauth-test-claude-0002");
            assert_eq!(refresh_token.as_deref(), Some("oauth-test-claude-ref-0002"));
        }
        other => panic!("expected OAuth secret, got {other:?}"),
    }

    fx.stop().await;
    mock_task.abort();
}

#[tokio::test]
async fn oauth_device_code_polls_pending_then_completes_and_handles_expiry() {
    let mock_state = Arc::new(std::sync::Mutex::new(MockOAuthState {
        device_polls_before_ok: 1,
        next_access_token: "oauth-test-device-acc-0001".to_owned(),
        next_refresh_token: "oauth-test-device-ref-0001".to_owned(),
        next_email: "device@example.com".to_owned(),
        next_account_id: "acct_device_01".to_owned(),
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let fx = Fx::start_with_oauth(Some("coord-tok"), mock_oauth_configs(&mock_url)).await;

    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({
                "provider": "codex",
                "method": "oauth_device_code",
                "label": "Codex Device"
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    let flow_id = started["flow"]["flow_id"].as_str().unwrap().to_owned();
    assert_eq!(started["flow"]["status"], "pending_device_code");
    assert_eq!(started["flow"]["user_code"], "ABCD-1234");
    assert_eq!(
        started["flow"]["verification_uri"],
        "https://auth.example.test/device"
    );

    // First poll gets authorization_pending -> stays pending_device_code.
    let (status, poll1) = fx.get(&format!("/api/v1/providers/auth/{flow_id}")).await;
    assert_eq!(status, Status::OK, "{poll1}");
    assert_eq!(poll1["flow"]["status"], "pending_device_code");

    // Second poll succeeds -> completed with persisted OAuth instance.
    let (status, poll2) = fx.get(&format!("/api/v1/providers/auth/{flow_id}")).await;
    assert_eq!(status, Status::OK, "{poll2}");
    assert_eq!(poll2["flow"]["status"], "completed");
    assert_eq!(poll2["flow"]["instance"]["label"], "Codex Device");
    assert_eq!(
        poll2["flow"]["instance"]["display_identity"],
        "device@example.com"
    );

    // Device-code expired_token marks flow expired.
    {
        let mut guard = mock_state.lock().unwrap();
        guard.device_fail_error = Some("expired_token".to_owned());
    }
    let (status, exp_start) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "codex", "method": "oauth_device_code" }),
        )
        .await;
    assert_eq!(status, Status::CREATED);
    let exp_flow_id = exp_start["flow"]["flow_id"].as_str().unwrap().to_owned();
    let (status, exp_poll) = fx
        .get(&format!("/api/v1/providers/auth/{exp_flow_id}"))
        .await;
    assert_eq!(status, Status::OK, "{exp_poll}");
    assert_eq!(exp_poll["flow"]["status"], "expired");

    fx.stop().await;
    mock_task.abort();
}

fn oauth_record(id: &str, now: i64, expires_at: Option<i64>) -> ProviderInstanceRecord {
    ProviderInstanceRecord {
        id: id.into(),
        label: id.into(),
        display_name: None,
        accent_color: None,
        provider: AgentCli::Codex,
        auth_kind: AccountKind::OAuth,
        enabled: true,
        display_identity: None,
        account_fingerprint: None,
        priority: 10,
        expires_at,
        cooldown_until: None,
        last_error: None,
        last_refreshed_at: Some(now - 3600),
        created_at: now - 3600,
        updated_at: now - 3600,
    }
}

#[tokio::test]
async fn oauth_renewal_respects_earliest_time_and_keeps_only_unexpired_tokens_during_outages() {
    let now = providers::now_epoch();
    let mock = Arc::new(Mutex::new(MockOAuthState {
        next_access_token: "fixture-access-fresh".into(),
        next_refresh_token: "fixture-refresh-fresh".into(),
        earliest_refresh_at: Some(json!(
            chrono::DateTime::from_timestamp(now + 3300, 0)
                .unwrap()
                .to_rfc3339()
        )),
        ..Default::default()
    }));
    let (base, upstream) = spawn_mock_oauth_server(mock.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(dir.path().join("state.db")).unwrap());
    let config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let mut state = AppState::new(
        store.clone(),
        config,
        dir.path().join("runs"),
        None,
        "coordinator",
    );
    state.oauth_configs = Arc::new(mock_oauth_configs(&base));
    let id = "idle";
    let seed = |expires_at: i64, earliest: i64| {
        let rec = oauth_record(id, now, Some(expires_at));
        state
            .secrets
            .put(
                AgentCli::Codex,
                id,
                &ProviderSecretPayload::OAuth {
                    access_token: "fixture-access-old".into(),
                    refresh_token: Some("fixture-refresh-old".into()),
                    account_id: None,
                    id_token: None,
                    expires_at: rec.expires_at,
                    extra: BTreeMap::from([("earliest_refresh_at".into(), earliest.to_string())]),
                },
            )
            .unwrap();
        store.upsert_provider_instance(&rec).unwrap();
        rec
    };
    let stored = || store.get_provider_instance(id).unwrap().unwrap();

    let rec = seed(now + 120, now + 60);
    oauth::renew_due(&state).await;
    let fresh = oauth::ensure_fresh_oauth_token(&state, &rec, now)
        .await
        .unwrap();
    assert!(!fresh.renewed);
    assert_eq!(fresh.access_token, "fixture-access-old");
    assert_eq!(mock.lock().unwrap().refresh_count, 0);
    let expired = seed(now - 1, now + 60);
    assert!(
        oauth::ensure_fresh_oauth_token(&state, &expired, now)
            .await
            .is_err()
    );
    assert_eq!(mock.lock().unwrap().refresh_count, 0);

    // The same transient provider failure is safe to ride out only until expiry.
    mock.lock().unwrap().fail_temporarily = true;
    let valid = seed(now + 120, now - 1);
    let fresh = oauth::ensure_fresh_oauth_token(&state, &valid, now)
        .await
        .unwrap();
    assert!(!fresh.renewed);
    assert_eq!(fresh.access_token, "fixture-access-old");
    assert_eq!(stored(), valid);
    let expired = seed(now - 1, now - 2);
    assert!(
        oauth::ensure_fresh_oauth_token(&state, &expired, now)
            .await
            .is_err()
    );
    assert!(stored().last_error.is_some());
    assert_eq!(mock.lock().unwrap().refresh_count, 2);

    mock.lock().unwrap().fail_temporarily = false;
    oauth::renew_due(&state).await;
    assert_eq!(
        mock.lock().unwrap().refresh_count,
        2,
        "an expired session with a recent failure must back off"
    );
    let mut retry = stored();
    retry.last_refreshed_at = Some(now - 301);
    store.upsert_provider_instance(&retry).unwrap();
    oauth::renew_due(&state).await;
    assert_eq!(mock.lock().unwrap().refresh_count, 3);
    assert_eq!(
        stored().summary(now).status,
        ProviderInstanceStatus::Connected
    );
    let Some(ProviderSecretPayload::OAuth { extra, .. }) =
        state.secrets.get(AgentCli::Codex, id).unwrap()
    else {
        panic!("missing credential");
    };
    assert_eq!(extra["earliest_refresh_at"], (now + 3300).to_string());

    // Simulate a restart after the rotated secret was saved but before SQLite
    // received the new expiry. Catch up without using the new refresh token.
    let renewed_expiry = stored().expires_at;
    store.upsert_provider_instance(&expired).unwrap();
    oauth::renew_due(&state).await;
    assert_eq!(stored().expires_at, renewed_expiry);
    assert_eq!(mock.lock().unwrap().refresh_count, 3);
    upstream.abort();
}

#[tokio::test]
async fn periodic_renewal_finishes_rotation_even_if_shutdown_starts_during_the_exchange() {
    let mock = Arc::new(Mutex::new(MockOAuthState {
        next_access_token: "fixture-new-access".into(),
        next_refresh_token: "fixture-new-refresh".into(),
        refresh_delay_ms: 100,
        ..Default::default()
    }));
    let (base, upstream) = spawn_mock_oauth_server(mock.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(dir.path().join("state.db")).unwrap());
    let config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let mut state = AppState::new(
        store.clone(),
        config,
        dir.path().join("runs"),
        None,
        "coordinator",
    );
    state.oauth_configs = Arc::new(mock_oauth_configs(&base));
    let now = providers::now_epoch();
    let rec = oauth_record("periodic", now, Some(now + 60));
    state
        .secrets
        .put(
            rec.provider,
            &rec.id,
            &ProviderSecretPayload::OAuth {
                access_token: "fixture-old-access".into(),
                refresh_token: Some("fixture-old-refresh".into()),
                account_id: None,
                id_token: None,
                expires_at: rec.expires_at,
                extra: BTreeMap::new(),
            },
        )
        .unwrap();
    store.upsert_provider_instance(&rec).unwrap();
    // Hold the account lock for the initial pass. A later tick must retry.
    let guard = state
        .oauth_refresh_locks
        .lock_for(&rec.id)
        .lock_owned()
        .await;
    let task = tokio::spawn(oauth::renewal_loop(
        state.clone(),
        Duration::from_millis(20),
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(mock.lock().unwrap().token_requests.is_empty());
    drop(guard);
    tokio::time::timeout(Duration::from_secs(5), async {
        while mock.lock().unwrap().token_requests.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        state.shutdown.send_replace(true);
        task.await.unwrap();
    })
    .await
    .expect("shutdown should drain the exchange then stop the timer");
    assert_eq!(mock.lock().unwrap().refresh_count, 1);
    let Some(ProviderSecretPayload::OAuth { refresh_token, .. }) =
        state.secrets.get(rec.provider, &rec.id).unwrap()
    else {
        panic!("missing rotated secret");
    };
    assert_eq!(refresh_token.as_deref(), Some("fixture-new-refresh"));
    assert!(
        store
            .get_provider_instance(&rec.id)
            .unwrap()
            .unwrap()
            .expires_at
            > rec.expires_at
    );
    upstream.abort();
}

#[tokio::test]
async fn startup_renews_idle_codex_accounts_and_preserves_quota_cooldown() {
    let mock = Arc::new(Mutex::new(MockOAuthState {
        next_access_token: "fixture-access-rotated".into(),
        next_refresh_token: "fixture-refresh-rotated".into(),
        ..Default::default()
    }));
    let (base, upstream) = spawn_mock_oauth_server(mock.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(dir.path().join("state.db")).unwrap());
    let config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let mut opts = ServerOptions::new(config, store.clone(), dir.path().join("runs"));
    opts.bind = "127.0.0.1:0".parse().unwrap();
    opts.server_token = Some("coord-tok".into());
    opts.oauth_configs = Some(mock_oauth_configs(&base));
    let secrets = ServerSecretStore::new(default_secrets_dir(&opts.runs_dir));
    let now = providers::now_epoch();
    let mut unchanged = Vec::new();
    for (id, expires_at) in [
        ("expired", Some(now - 30)),
        ("cooling", Some(now + 90)),
        ("fresh", Some(now + 3600)),
        ("no_expiry", None),
        ("disabled", Some(now - 30)),
        ("no_refresh", Some(now - 30)),
        ("api_key", Some(now - 30)),
    ] {
        let (auth_kind, payload) = if id == "api_key" {
            (
                AccountKind::ApiKey,
                ProviderSecretPayload::ApiKey {
                    api_key: "fixture-key".into(),
                    base_url: None,
                },
            )
        } else {
            (
                AccountKind::OAuth,
                ProviderSecretPayload::OAuth {
                    access_token: format!("fixture-access-{id}"),
                    refresh_token: (id != "no_refresh").then(|| format!("fixture-refresh-{id}")),
                    id_token: None,
                    account_id: Some(id.into()),
                    expires_at,
                    extra: BTreeMap::from([("client_id".into(), format!("client-{id}"))]),
                },
            )
        };
        secrets.put(AgentCli::Codex, id, &payload).unwrap();
        let rec = ProviderInstanceRecord {
            auth_kind,
            enabled: id != "disabled",
            cooldown_until: (id == "cooling").then_some(now + 900),
            last_error: (id == "cooling").then(|| "quota reached".into()),
            ..oauth_record(id, now, expires_at)
        };
        store.upsert_provider_instance(&rec).unwrap();
        if !matches!(id, "expired" | "cooling") {
            unchanged.push(rec);
        }
    }

    // No worker lease, UI test request or manual sweep initiates these renewals.
    let handle = start_server(opts).await.unwrap();
    let mut events = handle.state.events.subscribe();
    let mut renewed = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while renewed.len() < 2 {
            let event = events.recv().await.unwrap();
            assert_eq!(event.kind, "providers_updated");
            assert_eq!(event.data["type"], "provider_refreshed");
            assert!(!event.data.to_string().contains("fixture-"));
            renewed.push(event.data["id"].as_str().unwrap().to_owned());
        }
    })
    .await
    .expect("the initial sweep renews both accounts");
    renewed.sort();
    assert_eq!(renewed, ["cooling", "expired"]);

    // A second pass must leave fresh credentials alone.
    oauth::renew_due(&handle.state).await;
    let Json(public) = providers::list(axum::extract::State(handle.state.clone()))
        .await
        .unwrap();
    assert!(!public.to_string().contains("fixture-"));
    handle.shutdown().await.unwrap();
    upstream.abort();
    let requests = &mock.lock().unwrap().token_requests;
    assert_eq!(requests.len(), 2);
    for id in renewed {
        assert!(requests.iter().any(|request| {
            request["grant_type"] == "refresh_token"
                && request["client_id"] == format!("client-{id}")
                && request["refresh_token"] == format!("fixture-refresh-{id}")
        }));
        let rec = store.get_provider_instance(&id).unwrap().unwrap();
        let ProviderSecretPayload::OAuth {
            access_token,
            refresh_token,
            expires_at,
            ..
        } = secrets.get(AgentCli::Codex, &id).unwrap().unwrap()
        else {
            panic!("missing OAuth credential")
        };
        assert_eq!(access_token, "fixture-access-rotated");
        assert_eq!(refresh_token.as_deref(), Some("fixture-refresh-rotated"));
        assert_eq!(rec.expires_at, expires_at);
        assert!(rec.expires_at.unwrap() >= now + 3600);
        let status = rec.summary(now).status;
        if id == "cooling" {
            assert_eq!(status, ProviderInstanceStatus::Cooldown);
            assert_eq!(rec.cooldown_until, Some(now + 900));
            assert_eq!(rec.last_error.as_deref(), Some("quota reached"));
        } else {
            assert_eq!(status, ProviderInstanceStatus::Connected);
        }
    }
    for rec in unchanged {
        assert_eq!(store.get_provider_instance(&rec.id).unwrap().unwrap(), rec);
    }
}

#[tokio::test]
async fn lease_credentials_refreshes_expiring_oauth_once_under_lock_and_hides_refresh_token() {
    let mock_state = Arc::new(std::sync::Mutex::new(MockOAuthState {
        refresh_delay_ms: 80,
        next_access_token: "oauth-test-access-0002".to_owned(),
        next_refresh_token: "oauth-test-refresh-0002".to_owned(),
        next_email: "refreshed@example.com".to_owned(),
        next_account_id: "acct_refresh_01".to_owned(),
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let fx = Fx::start_with_oauth(Some("coord-tok"), mock_oauth_configs(&mock_url)).await;
    fx.register("worker-a", &["rust"]).await;
    let run = fx
        .enqueue(json!({ "repo": "factory", "task": "OAuth refresh broker test" }))
        .await;
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let (status, _) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::OK);

    // Seed a near-expiry OAuth instance (expires in 60s, inside 180s refresh window).
    let now = providers::now_epoch();
    let instance_id = "codex_oauth_0001".to_owned();
    let state = &fx.handle.as_ref().unwrap().state;
    state
        .secrets
        .put(
            AgentCli::Codex,
            &instance_id,
            &ProviderSecretPayload::OAuth {
                access_token: "oauth-test-access-0001".to_owned(),
                refresh_token: Some("oauth-test-refresh-0001".to_owned()),
                id_token: Some("oauth-test-id-0001".to_owned()),
                account_id: Some("acct_refresh_01".to_owned()),
                expires_at: Some(now + 60),
                extra: std::collections::BTreeMap::new(),
            },
        )
        .unwrap();
    state
        .store
        .upsert_provider_instance(&ProviderInstanceRecord {
            id: instance_id.clone(),
            provider: AgentCli::Codex,
            label: "Codex Managed OAuth".to_owned(),
            display_name: None,
            accent_color: None,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some("acct_deadbeef0001".to_owned()),
            display_identity: Some("refreshed@example.com".to_owned()),
            priority: 10,
            enabled: true,
            expires_at: Some(now + 60),
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: Some(now - 3000),
            created_at: now - 3000,
            updated_at: now - 3000,
        })
        .unwrap();

    // A scheduled renewal racing four lease requests must rotate the token only once.
    let path = format!("/api/v1/worker/leases/{run_id}/credentials");
    let body = json!({ "worker_id": "worker-a", "provider": "codex" });
    let ((), r1, r2, r3, r4) = tokio::join!(
        oauth::renew_due(state),
        fx.post(&path, body.clone()),
        fx.post(&path, body.clone()),
        fx.post(&path, body.clone()),
        fx.post(&path, body.clone()),
    );
    for (status, grant) in [r1, r2, r3, r4] {
        assert_eq!(status, Status::OK, "{grant}");
        assert_eq!(grant["kind"], "managed_access_token");
        assert_eq!(grant["instance_id"], instance_id);
        assert_eq!(grant["access_token"], "oauth-test-access-0002");
        assert_eq!(grant["account_id"], "acct_refresh_01");
        assert_eq!(grant["email"], "refreshed@example.com");
        assert!(grant.get("refresh_token").is_none());
        assert_eq!(grant["token_mode"], "chatgpt_auth_json");
        assert!(grant["id_token"].as_str().is_some_and(|t| !t.is_empty()));
        let grant_str = grant.to_string();
        assert!(!grant_str.contains("oauth-test-refresh-0001"));
        assert!(!grant_str.contains("oauth-test-refresh-0002"));
        assert!(!grant_str.contains("oauth-test-id-0001"));
    }

    assert_eq!(mock_state.lock().unwrap().refresh_count, 1);

    // Rotated refresh token was persisted to ServerSecretStore.
    let persisted = state
        .secrets
        .get(AgentCli::Codex, &instance_id)
        .unwrap()
        .unwrap();
    match persisted {
        ProviderSecretPayload::OAuth {
            access_token,
            refresh_token,
            expires_at,
            ..
        } => {
            assert_eq!(access_token, "oauth-test-access-0002");
            assert_eq!(refresh_token.as_deref(), Some("oauth-test-refresh-0002"));
            assert!(expires_at.unwrap_or(0) > now + 1800);
        }
        other => panic!("expected OAuth secret, got {other:?}"),
    }

    // POST /api/v1/providers/{id}/test reports ok for fresh OAuth instance.
    let (status, tested) = fx
        .post(&format!("/api/v1/providers/{instance_id}/test"), json!({}))
        .await;
    assert_eq!(status, Status::OK, "{tested}");
    assert_eq!(tested["ok"], true);
    assert_eq!(tested["provider"]["status"], "connected");

    // Failed refresh on priority-5 OAuth records sanitized error (no raw token) and falls back to priority-10.
    let failing_id = "codex_oauth_fail".to_owned();
    let bad_refresh = "oauth-test-refresh-revoked-9999";
    mock_state
        .lock()
        .unwrap()
        .fail_refresh_tokens
        .push(bad_refresh.to_owned());
    state
        .secrets
        .put(
            AgentCli::Codex,
            &failing_id,
            &ProviderSecretPayload::OAuth {
                access_token: "oauth-test-access-old".to_owned(),
                refresh_token: Some(bad_refresh.to_owned()),
                id_token: None,
                account_id: None,
                expires_at: Some(now + 30),
                extra: std::collections::BTreeMap::new(),
            },
        )
        .unwrap();
    state
        .store
        .upsert_provider_instance(&ProviderInstanceRecord {
            id: failing_id.clone(),
            provider: AgentCli::Codex,
            label: "Failing Primary OAuth".to_owned(),
            display_name: None,
            accent_color: None,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some("acct_fail0001".to_owned()),
            display_identity: Some("broken@example.com".to_owned()),
            priority: 5,
            enabled: true,
            expires_at: Some(now + 30),
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: None,
            created_at: now - 100,
            updated_at: now - 100,
        })
        .unwrap();

    let (status, fallback_grant) = fx.post(&path, body).await;
    assert_eq!(status, Status::OK, "{fallback_grant}");
    assert_eq!(fallback_grant["instance_id"], instance_id);

    // Verify failing instance recorded a sanitized error with the raw refresh token redacted.
    let failed_rec = state
        .store
        .get_provider_instance(&failing_id)
        .unwrap()
        .unwrap();
    let err_text = failed_rec.last_error.expect("recorded refresh error");
    assert!(err_text.contains("invalid_grant"), "{err_text}");
    assert!(!err_text.contains(bad_refresh), "{err_text}");

    // A rejected refresh token requires a reconnect, even after later quota
    // reports change the public error and the retry interval passes.
    let attempts = mock_state.lock().unwrap().refresh_count;
    state
        .store
        .record_provider_health(&failing_id, Some("quota reached"), now - 600, false)
        .unwrap();
    oauth::renew_due(state).await;
    assert_eq!(mock_state.lock().unwrap().refresh_count, attempts);

    fx.stop().await;
    mock_task.abort();
}

#[tokio::test]
async fn heartbeat_model_catalog_ingestion_and_provider_models_api_merge_live_and_config() {
    let fx = Fx::start(Some("coord-tok"), |cfg| {
        cfg.builder.defaults.insert(
            AgentCli::Codex,
            BuilderDefaults {
                model: Some("gpt-5.4".into()),
                effort: Some("high".into()),
            },
        );
        cfg.builder.defaults.insert(
            AgentCli::Claude,
            BuilderDefaults {
                model: Some("claude-toml-only".into()),
                effort: None,
            },
        );
        cfg.builder.routes.push(BuilderRoute {
            name: Some("codex-route".into()),
            repo: Some("factory".into()),
            blueprint: None,
            risk_tier: None,
            ui: None,
            cli: Some(AgentCli::Codex),
            model: Some("gpt-route-only".into()),
            effort: None,
            repair_effort: None,
        });
        cfg.builder.routes.push(BuilderRoute {
            name: Some("default-cli-route".into()),
            repo: None,
            blueprint: Some(BlueprintKind::Bugfix),
            risk_tier: None,
            ui: None,
            cli: None,
            model: Some("gpt-default-cli-route".into()),
            effort: None,
            repair_effort: None,
        });
    })
    .await;

    // Endpoint is bearer-protected.
    let unauth = fx
        .http
        .get(format!("{}/api/v1/providers/models", fx.base))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), Status::UNAUTHORIZED);

    fx.register("worker-1", &["rust"]).await;
    fx.register("worker-2", &["rust"]).await;

    let (status, hb1) = fx
        .post(
            "/api/v1/workers/worker-1/heartbeat",
            json!({
                "model_catalogs": [{
                    "provider": "codex",
                    "updated_at": 1_700_000_100,
                    "models": [{
                        "id": "gpt-5.4",
                        "display_name": "GPT-5.4",
                        "is_default": true,
                        "supported_efforts": ["low", "medium"],
                        "default_effort": "medium"
                    }]
                }]
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{hb1}");
    assert_eq!(hb1["managed_telemetry"], true);

    let (status, hb2) = fx
        .post(
            "/api/v1/workers/worker-2/heartbeat",
            json!({
                "model_catalogs": [
                    {
                        "provider": "codex",
                        "updated_at": 1_700_000_200,
                        "models": [
                            {
                                "id": "gpt-5.4",
                                "display_name": "GPT-5.4 Live",
                                "is_default": false,
                                "supported_efforts": ["medium", "high"],
                                "default_effort": "high"
                            },
                            {
                                "id": "o3-mini",
                                "display_name": "o3-mini",
                                "is_default": false,
                                "supported_efforts": ["low"],
                                "default_effort": "low"
                            }
                        ]
                    },
                    {
                        "provider": "antigravity",
                        "updated_at": 1_700_000_200,
                        "models": [{
                            "id": "gemini-2.5-pro",
                            "display_name": "Gemini 2.5 Pro",
                            "is_default": true,
                            "supported_efforts": ["medium"],
                            "default_effort": "medium"
                        }]
                    }
                ]
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{hb2}");
    assert_eq!(hb2["managed_telemetry"], true);

    // Malformed model_catalogs must be ignored leniently without failing heartbeat or wiping valid data.
    let (status, hb_bad) = fx
        .post(
            "/api/v1/workers/worker-1/heartbeat",
            json!({
                "model_catalogs": [{
                    "provider": "codex",
                    "updated_at": 1_700_000_300,
                    "models": [{ "id": "bad\nmodel" }]
                }]
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{hb_bad}");

    let (status, raw) = fx.get("/api/v1/providers/models").await;
    assert_eq!(status, Status::OK, "{raw}");
    let resp: ProviderModelsResponse = serde_json::from_value(raw).expect("ProviderModelsResponse");

    let providers: Vec<AgentCli> = resp.providers.iter().map(|c| c.provider).collect();
    assert_eq!(
        providers,
        vec![AgentCli::Codex, AgentCli::Claude, AgentCli::Antigravity]
    );

    let codex = &resp.providers[0];
    assert_eq!(codex.updated_at, 1_700_000_200);
    let gpt54 = codex
        .models
        .iter()
        .find(|m| m.id == "gpt-5.4")
        .expect("gpt-5.4");
    // Live fleet metadata must be preserved, not overwritten by TOML default.
    assert_eq!(gpt54.display_name.as_deref(), Some("GPT-5.4 Live"));
    assert!(gpt54.is_default);
    assert_eq!(gpt54.default_effort.as_deref(), Some("high"));
    for effort in ["low", "medium", "high"] {
        assert!(
            gpt54.supported_efforts.iter().any(|e| e == effort),
            "missing effort {effort}: {:?}",
            gpt54.supported_efforts
        );
    }
    assert!(codex.models.iter().any(|m| m.id == "o3-mini"));
    for toml_id in ["gpt-route-only", "gpt-default-cli-route"] {
        let model = codex
            .models
            .iter()
            .find(|m| m.id == toml_id)
            .unwrap_or_else(|| panic!("missing TOML model {toml_id}"));
        assert!(model.supported_efforts.is_empty());
        assert_eq!(model.display_name, None);
        assert!(!model.is_default);
    }

    let claude = &resp.providers[1];
    assert_eq!(claude.models.len(), 1);
    assert_eq!(claude.models[0].id, "claude-toml-only");
    assert!(claude.models[0].supported_efforts.is_empty());

    let agy = &resp.providers[2];
    assert_eq!(agy.models.len(), 1);
    assert_eq!(agy.models[0].id, "gemini-2.5-pro");
    assert!(agy.models[0].is_default);

    fx.stop().await;
}

#[tokio::test]
async fn lease_quota_hit_uses_live_resets_at_and_clamps_excessive_timestamps() {
    let fx = Fx::start(Some("coord-tok"), |_| {}).await;
    fx.register("worker-a", &["rust"]).await;

    let run = fx
        .enqueue(json!({ "repo": "factory", "task": "Live resets_at cooldown test" }))
        .await;
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let (status, _) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::OK);

    let (status, created) = fx
        .post(
            "/api/v1/providers",
            json!({
                "provider": "codex",
                "label": "Codex Reset Test",
                "api_key": "dummy-provider-key-0001",
                "priority": 10,
                "validate": false
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{created}");
    let instance_id = created["provider"]["id"].as_str().unwrap().to_owned();
    let quota_path = format!("/api/v1/worker/leases/{run_id}/quota-hit");

    // Future resets_at takes precedence over cooldown_sec.
    let target_resets_at = providers::now_epoch() + 900;
    let (status, hit) = fx
        .post(
            &quota_path,
            json!({
                "worker_id": "worker-a",
                "instance_id": instance_id,
                "cooldown_sec": 60,
                "resets_at": target_resets_at,
                "reason": "usage limit resets in 15m"
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{hit}");
    assert_eq!(hit["ok"], true);
    assert_eq!(hit["cooldown_until"], target_resets_at);

    let (status, list) = fx.get("/api/v1/providers").await;
    assert_eq!(status, Status::OK);
    let summary = list["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == instance_id)
        .unwrap();
    assert_eq!(summary["status"], "cooldown");
    assert_eq!(summary["cooldown_until"], target_resets_at);

    // Huge resets_at is clamped to <= now + 86_400.
    let before = providers::now_epoch();
    let huge_ts = before + 500_000;
    let (status, clamped_hit) = fx
        .post(
            &quota_path,
            json!({
                "worker_id": "worker-a",
                "instance_id": instance_id,
                "resets_at": huge_ts,
                "reason": "far future reset"
            }),
        )
        .await;
    let after = providers::now_epoch();
    assert_eq!(status, Status::OK, "{clamped_hit}");
    let clamped_until = clamped_hit["cooldown_until"].as_i64().unwrap();
    assert!(
        clamped_until >= before + 86_400 && clamped_until <= after + 86_400,
        "expected clamp to now + 86400, got {clamped_until} (before={before}, after={after})"
    );

    // Past resets_at falls back to cooldown_sec.
    let before_fb = providers::now_epoch();
    let (status, fallback_hit) = fx
        .post(
            &quota_path,
            json!({
                "worker_id": "worker-a",
                "instance_id": instance_id,
                "cooldown_sec": 120,
                "resets_at": before_fb - 60,
                "reason": "stale reset timestamp"
            }),
        )
        .await;
    let after_fb = providers::now_epoch();
    assert_eq!(status, Status::OK, "{fallback_hit}");
    let fallback_until = fallback_hit["cooldown_until"].as_i64().unwrap();
    assert!(
        fallback_until >= before_fb + 120 && fallback_until <= after_fb + 120,
        "expected fallback to now + 120, got {fallback_until}"
    );

    fx.stop().await;
}

#[tokio::test]
async fn lease_defer_quota_enforces_lease_blocks_reclaim_and_reaper_auto_wakes() {
    let fx = Fx::start(Some("coord-tok"), |_| {}).await;
    let mut events = fx.handle.as_ref().unwrap().state.events.subscribe();
    fx.register("worker-a", &["rust"]).await;
    fx.register("worker-b", &["rust"]).await;

    let run = fx
        .enqueue(json!({ "repo": "factory", "task": "Quota defer auto-wake test" }))
        .await;
    let run_id = run["run_id"].as_str().unwrap().to_owned();

    let (status, claimed) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::OK, "{claimed}");
    assert_eq!(claimed["run"]["attempts"], 1);
    let lease_token = claimed["lease"]["token"].as_str().unwrap().to_owned();
    let defer_path = format!("/api/v1/worker/leases/{run_id}/defer-quota");

    // Invalid retry_after rejected with 400.
    let (status, _) = fx
        .post(
            &defer_path,
            json!({
                "worker_id": "worker-a",
                "lease_token": lease_token,
                "retry_after": 0
            }),
        )
        .await;
    assert_eq!(status, Status::BAD_REQUEST);

    // Unknown run returns 404.
    let (status, _) = fx
        .post(
            &format!("/api/v1/worker/leases/{}/defer-quota", Uuid::new_v4()),
            json!({
                "worker_id": "worker-a",
                "lease_token": lease_token,
                "retry_after": providers::now_epoch() + 10
            }),
        )
        .await;
    assert_eq!(status, Status::NOT_FOUND);

    // Wrong worker rejected with 403.
    let (status, _) = fx
        .post(
            &defer_path,
            json!({
                "worker_id": "worker-b",
                "lease_token": lease_token,
                "retry_after": providers::now_epoch() + 10
            }),
        )
        .await;
    assert_eq!(status, Status::FORBIDDEN);

    // Wrong lease token rejected with 403.
    let (status, _) = fx
        .post(
            &defer_path,
            json!({
                "worker_id": "worker-a",
                "lease_token": Uuid::new_v4(),
                "retry_after": providers::now_epoch() + 10
            }),
        )
        .await;
    assert_eq!(status, Status::FORBIDDEN);

    // Valid lease defers the run for ~2 seconds.
    let retry_after = providers::now_epoch() + 2;
    let (status, deferred) = fx
        .post(
            &defer_path,
            json!({
                "worker_id": "worker-a",
                "lease_token": lease_token,
                "retry_after": retry_after,
                "reason": "usage limit reached"
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{deferred}");
    assert_eq!(deferred["deferred"], true);
    assert_eq!(deferred["run_id"], run_id);
    let clamped_retry_after = deferred["retry_after"].as_i64().unwrap();
    assert!(clamped_retry_after >= retry_after);

    // Run is queued with retry_after set and attempts decremented back to 0.
    let (status, run_detail) = fx.get(&format!("/api/v1/runs/{run_id}")).await;
    assert_eq!(status, Status::OK, "{run_detail}");
    assert_eq!(run_detail["status"], "queued");
    assert_eq!(run_detail["attempts"], 0);
    assert_eq!(run_detail["retry_after"], clamped_retry_after);
    assert_eq!(run_detail["assigned_worker_id"], Value::Null);

    // Immediate re-claim is blocked while retry_after > now.
    let (status, _) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::NO_CONTENT);

    // Observe run_quota_deferred and then quota_runs_woken from the background reaper.
    let mut saw_deferred = false;
    let mut saw_woken = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !(saw_deferred && saw_woken) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for SSE events (saw_deferred={saw_deferred}, saw_woken={saw_woken})"
        );
        if let Ok(Ok(ev)) = tokio::time::timeout(remaining, events.recv()).await
            && ev.kind == "run_updated"
        {
            if ev.data["type"] == "run_quota_deferred" && ev.data["run_id"] == run_id {
                saw_deferred = true;
            } else if ev.data["type"] == "quota_runs_woken"
                && ev.data["woken"].as_u64().unwrap_or(0) >= 1
            {
                saw_woken = true;
            }
        }
    }

    // After reaper wake, retry_after is cleared and worker can re-claim the run.
    let (status, woken_detail) = fx.get(&format!("/api/v1/runs/{run_id}")).await;
    assert_eq!(status, Status::OK, "{woken_detail}");
    assert!(
        woken_detail.get("retry_after").is_none() || woken_detail["retry_after"].is_null(),
        "{woken_detail}"
    );
    let (status, reclaimed) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::OK, "{reclaimed}");
    assert_eq!(reclaimed["run"]["run_id"], run_id);
    assert_eq!(reclaimed["run"]["attempts"], 1);

    fx.stop().await;
}

#[tokio::test]
async fn codex_dynamic_agent_client_builds_t3_authorize_url_and_exchanges_dynamic_client_id() {
    let mock_state = Arc::new(std::sync::Mutex::new(MockOAuthState {
        next_access_token: "oauth-dyn-access-0001".to_owned(),
        next_refresh_token: "oauth-dyn-refresh-0001".to_owned(),
        next_email: "chatgpt@example.com".to_owned(),
        next_account_id: "acct_dyn_01".to_owned(),
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let mut oauth_configs = mock_oauth_configs(&mock_url);
    oauth_configs.insert(
        AgentCli::Codex,
        OAuthProviderConfig {
            authorize_url: format!("{mock_url}/oauth/authorize"),
            token_url: format!("{mock_url}/oauth/token"),
            device_auth_url: Some(format!("{mock_url}/api/accounts/deviceauth/usercode")),
            device_token_url: Some(format!("{mock_url}/api/accounts/deviceauth/token")),
            device_client_id: Some("app_test_device_client".to_owned()),
            client_id: "dynamic_agent_client".to_owned(),
            client_secret: None,
            scopes: "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
                .to_owned(),
            resource: Some("https://api.openai.com/v1".to_owned()),
            default_method: ProviderAuthMethod::OAuthCodePaste,
            supports_device_code: true,
            default_redirect_uri: None,
            json_token_requests: false,
            use_cli_login: false,
            cli_login_bin: None,
        },
    );

    let fx = Fx::start_with_oauth(Some("coord-tok"), oauth_configs).await;
    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({
                "provider": "codex",
                "method": "oauth_pkce",
                "callback_base_url": "https://coord.example.com"
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    let flow = &started["flow"];
    assert_eq!(flow["status"], "pending_code_paste");
    let flow_id = flow["flow_id"].as_str().unwrap().to_owned();
    let auth_url = reqwest::Url::parse(flow["auth_url"].as_str().unwrap()).unwrap();
    let qp: std::collections::BTreeMap<String, String> = auth_url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(qp["client_id"], "dynamic_agent_client");
    assert_eq!(qp["agent_name_hint"], "Factory");
    assert!(qp["ext_agent_host_id"].starts_with("urn:uuid:"));
    assert_eq!(qp["resource"], "https://api.openai.com/v1");
    assert!(qp["scope"].contains("chatgpt.tokens.use.direct"));
    assert!(qp["redirect_uri"].starts_with("http://127.0.0.1:"));
    assert!(qp["redirect_uri"].ends_with("/auth/callback"));
    assert!(!qp["nonce"].is_empty());

    // Raw code without oaiapp_ client_id is rejected without poisoning the flow.
    let (bad_status, _) = fx
        .post(
            &format!("/api/v1/providers/auth/{flow_id}/complete"),
            json!({ "code_or_url": "only_a_raw_code" }),
        )
        .await;
    assert_eq!(bad_status, Status::BAD_REQUEST);

    // Pasting the full callback URL with oaiapp_ client_id completes the flow.
    let callback_url = format!(
        "{}?code=dyn_code_1&state={}&client_id=oaiapp_test12345",
        qp["redirect_uri"], qp["state"]
    );
    let (status, completed) = fx
        .post(
            &format!("/api/v1/providers/auth/{flow_id}/complete"),
            json!({ "code_or_url": callback_url }),
        )
        .await;
    assert_eq!(status, Status::OK, "{completed}");
    assert_eq!(completed["flow"]["status"], "completed");
    let instance_id = completed["flow"]["instance"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Token exchange used the dynamically registered oaiapp_ client_id + resource.
    {
        let st = mock_state.lock().unwrap();
        let req = st.token_requests.last().unwrap();
        assert_eq!(req["client_id"], "oaiapp_test12345");
        assert_eq!(req["resource"], "https://api.openai.com/v1");
    }

    // Force stored token near expiry to verify refresh reuses the persisted oaiapp_ client_id + resource.
    {
        let secrets = &fx.handle.as_ref().unwrap().state.secrets;
        let mut payload = secrets.get(AgentCli::Codex, &instance_id).unwrap().unwrap();
        if let ProviderSecretPayload::OAuth {
            ref mut expires_at, ..
        } = payload
        {
            *expires_at = Some(chrono::Utc::now().timestamp() + 30);
        }
        secrets
            .put(AgentCli::Codex, &instance_id, &payload)
            .unwrap();
    }
    {
        let mut st = mock_state.lock().unwrap();
        st.next_access_token = "oauth-dyn-access-0002".to_owned();
        st.next_refresh_token = "oauth-dyn-refresh-0002".to_owned();
    }
    let (status, tested) = fx
        .post(
            &format!("/api/v1/providers/{instance_id}/test"),
            Value::Null,
        )
        .await;
    assert_eq!(status, Status::OK, "{tested}");
    assert_eq!(tested["ok"], true);
    {
        let st = mock_state.lock().unwrap();
        let refresh = st.token_requests.last().unwrap();
        assert_eq!(refresh["grant_type"], "refresh_token");
        assert_eq!(refresh["client_id"], "oaiapp_test12345");
        assert_eq!(refresh["resource"], "https://api.openai.com/v1");
    }

    mock_task.abort();
    fx.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn cli_backed_oauth_flows_work_for_claude_and_antigravity() {
    use std::os::unix::fs::PermissionsExt;

    let script_dir = tempfile::tempdir().unwrap();

    // Mock `claude` CLI matching `claude auth login --claudeai`.
    let mock_claude = script_dir.path().join("mock-claude");
    std::fs::write(
        &mock_claude,
        r#"#!/bin/sh
echo "Opening browser to sign in..."
echo "https://claude.ai/oauth/authorize?z-mocktoken123"
read -r code
if [ "$code" != "claude-otp-0001" ]; then
  exit 1
fi
cat > "$CLAUDE_CONFIG_DIR/.credentials.json" <<'EOF'
{"claudeAiOauth":{"accessToken":"claude-cli-access-0001","refreshToken":"claude-cli-refresh-0001","expiresAt":4102444800000,"subscriptionType":"max"}}
EOF
cat > "$CLAUDE_CONFIG_DIR/.claude.json" <<'EOF'
{"oauthAccount":{"emailAddress":"claude-dev@example.com","organizationUuid":"org_claude_001"}}
EOF
"#,
    )
    .unwrap();
    std::fs::set_permissions(&mock_claude, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Mock `agy` CLI matching `agy acp --gemini-dir <dir> --app-data-dir antigravity-acp --login`.
    let mock_agy = script_dir.path().join("mock-agy");
    std::fs::write(
        &mock_agy,
        r#"#!/bin/sh
echo "Open this link in a browser to log in with Google:"
echo "  https://accounts.google.com/o/oauth2/auth?client_id=mock-google-client&state=agy_state_1"
read -r pasted
case "$pasted" in
  *agy_code_0001*) ;;
  *) exit 1 ;;
esac
mkdir -p "$GEMINI_HOME/antigravity-acp"
cat > "$GEMINI_HOME/antigravity-acp/antigravity-oauth-token" <<'EOF'
{"token":{"access_token":"agy-cli-access-0001","refresh_token":"agy-cli-refresh-0001","expiry":"2030-01-01T00:00:00Z","expires_in":3599,"token_type":"Bearer"},"auth_method":"consumer","id_token_email":"agy-dev@example.com"}
EOF
"#,
    )
    .unwrap();
    std::fs::set_permissions(&mock_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut oauth_configs = OAuthConfigMap::from_env();
    let mut claude_cfg = oauth_configs.get(AgentCli::Claude).unwrap().clone();
    claude_cfg.use_cli_login = true;
    claude_cfg.cli_login_bin = Some(mock_claude);
    oauth_configs.insert(AgentCli::Claude, claude_cfg);

    let mut agy_cfg = oauth_configs.get(AgentCli::Antigravity).unwrap().clone();
    agy_cfg.use_cli_login = true;
    agy_cfg.client_id = String::new();
    agy_cfg.cli_login_bin = Some(mock_agy);
    oauth_configs.insert(AgentCli::Antigravity, agy_cfg);

    let fx = Fx::start_with_oauth(Some("coord-tok"), oauth_configs).await;

    // 1. Claude CLI login flow
    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "claude", "method": "oauth_code_paste" }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    assert_eq!(
        started["flow"]["auth_url"],
        "https://claude.ai/oauth/authorize?z-mocktoken123"
    );
    let claude_flow_id = started["flow"]["flow_id"].as_str().unwrap().to_owned();
    let (status, done) = fx
        .post(
            &format!("/api/v1/providers/auth/{claude_flow_id}/complete"),
            json!({ "code_or_url": "claude-otp-0001" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{done}");
    assert_eq!(done["flow"]["status"], "completed");
    assert_eq!(
        done["flow"]["instance"]["display_identity"],
        "claude-dev@example.com"
    );

    // 2. Antigravity CLI login flow (accepting full Google callback URL including agy's state!)
    let (status, agy_started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "antigravity", "method": "oauth_pkce" }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{agy_started}");
    assert_eq!(agy_started["flow"]["status"], "pending_code_paste");
    assert!(
        agy_started["flow"]["auth_url"]
            .as_str()
            .unwrap()
            .starts_with("https://accounts.google.com/")
    );
    let agy_flow_id = agy_started["flow"]["flow_id"].as_str().unwrap().to_owned();
    let (status, agy_done) = fx
        .post(
            &format!("/api/v1/providers/auth/{agy_flow_id}/complete"),
            json!({
                "code_or_url": "https://antigravity.google/oauth-callback?code=agy_code_0001&state=agy_state_1"
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{agy_done}");
    assert_eq!(agy_done["flow"]["status"], "completed");
    assert_eq!(
        agy_done["flow"]["instance"]["display_identity"],
        "agy-dev@example.com"
    );

    fx.stop().await;
}

#[tokio::test]
async fn worker_delegated_cli_oauth_end_to_end_and_error_cases() {
    let mut oauth_configs = OAuthConfigMap::from_env();
    let mut claude_cfg = oauth_configs.get(AgentCli::Claude).unwrap().clone();
    claude_cfg.use_cli_login = true;
    claude_cfg.cli_login_bin = Some(std::path::PathBuf::from(
        "/nonexistent/factory-missing-claude-bin",
    ));
    oauth_configs.insert(AgentCli::Claude, claude_cfg);

    let mut agy_cfg = oauth_configs.get(AgentCli::Antigravity).unwrap().clone();
    agy_cfg.use_cli_login = true;
    agy_cfg.client_id = String::new();
    agy_cfg.cli_login_bin = Some(std::path::PathBuf::from(
        "/nonexistent/factory-missing-agy-bin",
    ));
    oauth_configs.insert(AgentCli::Antigravity, agy_cfg);

    let fx = Fx::start_with_oauth(Some("coord-tok"), oauth_configs).await;

    // 1. With ZERO online workers connected, missing local CLI returns clear 400 error.
    let (status, err_body) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "claude", "method": "oauth_code_paste" }),
        )
        .await;
    assert_eq!(status, Status::BAD_REQUEST, "{err_body}");
    let err_msg = err_body["error"].as_str().unwrap_or_default();
    assert!(
        err_msg.contains("The 'claude' CLI is not installed on the Coordinator and no online workers are connected"),
        "unexpected error: {err_msg}"
    );

    // 2. Worker auth-job endpoints enforce bearer authentication.
    let unauth = fx
        .http
        .post(format!("{}/api/v1/worker/auth-jobs/claim", fx.base))
        .json(&json!({ "worker_id": "worker-cli-1", "available_clis": ["claude"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), Status::UNAUTHORIZED);

    // 3. Register an online worker and run full worker-delegated Claude CLI OAuth end-to-end.
    fx.register("worker-cli-1", &["rust"]).await;

    let base = fx.base.clone();
    let http = fx.http.clone();
    let worker_url_task = tokio::spawn(async move {
        let claim_url = format!("{base}/api/v1/worker/auth-jobs/claim");
        let job: Value = loop {
            let resp = http
                .post(&claim_url)
                .bearer_auth("coord-tok")
                .json(&json!({
                    "worker_id": "worker-cli-1",
                    "available_clis": ["claude", "antigravity"]
                }))
                .send()
                .await
                .unwrap();
            if resp.status() == Status::OK {
                break resp.json().await.unwrap();
            }
            assert_eq!(resp.status(), Status::NO_CONTENT);
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(job["provider"], "claude");
        let flow_id = job["flow_id"].as_str().unwrap().to_owned();

        // A second worker cannot claim the already-assigned flow.
        let second_claim = http
            .post(&claim_url)
            .bearer_auth("coord-tok")
            .json(&json!({
                "worker_id": "worker-cli-2",
                "available_clis": ["claude"]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(second_claim.status(), Status::NO_CONTENT);

        // Wrong worker cannot post URL (403).
        let wrong_worker = http
            .post(format!("{base}/api/v1/worker/auth-jobs/{flow_id}/url"))
            .bearer_auth("coord-tok")
            .json(&json!({
                "worker_id": "worker-cli-2",
                "auth_url": "https://claude.ai/oauth/authorize?code=true&state=wk1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_worker.status(), Status::FORBIDDEN);

        // Disallowed host in auth_url is rejected (400).
        let bad_url = http
            .post(format!("{base}/api/v1/worker/auth-jobs/{flow_id}/url"))
            .bearer_auth("coord-tok")
            .json(&json!({
                "worker_id": "worker-cli-1",
                "auth_url": "https://evil.example.com/oauth/authorize"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_url.status(), Status::BAD_REQUEST);

        // Valid Claude URL transitions flow to pending_code_paste and wakes /start immediately.
        let ok_url = http
            .post(format!("{base}/api/v1/worker/auth-jobs/{flow_id}/url"))
            .bearer_auth("coord-tok")
            .json(&json!({
                "worker_id": "worker-cli-1",
                "auth_url": "https://claude.ai/oauth/authorize?code=true&state=wk1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(ok_url.status(), Status::OK);
        flow_id
    });

    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "claude", "method": "oauth_code_paste" }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    let claimed_flow_id = worker_url_task.await.unwrap();
    assert_eq!(started["flow"]["flow_id"], claimed_flow_id);
    assert_eq!(started["flow"]["status"], "pending_code_paste");
    assert_eq!(
        started["flow"]["auth_url"],
        "https://claude.ai/oauth/authorize?code=true&state=wk1"
    );

    // Before code submission, /code returns 204 No Content (and 403 for wrong worker).
    let (status, _) = fx
        .get(&format!(
            "/api/v1/worker/auth-jobs/{claimed_flow_id}/code?worker_id=worker-cli-1"
        ))
        .await;
    assert_eq!(status, Status::NO_CONTENT);
    let (status, _) = fx
        .get(&format!(
            "/api/v1/worker/auth-jobs/{claimed_flow_id}/code?worker_id=worker-cli-2"
        ))
        .await;
    assert_eq!(status, Status::FORBIDDEN);

    // Worker polls /code and then posts /result while UI awaits /complete.
    let base2 = fx.base.clone();
    let http2 = fx.http.clone();
    let fid2 = claimed_flow_id.clone();
    let worker_complete_task = tokio::spawn(async move {
        let code_url =
            format!("{base2}/api/v1/worker/auth-jobs/{fid2}/code?worker_id=worker-cli-1");
        let code_body: Value = loop {
            let resp = http2
                .get(&code_url)
                .bearer_auth("coord-tok")
                .send()
                .await
                .unwrap();
            if resp.status() == Status::OK {
                break resp.json().await.unwrap();
            }
            assert_eq!(resp.status(), Status::NO_CONTENT);
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        assert_eq!(code_body["code_or_url"], "claude-worker-otp-0001");

        // Code was taken once; immediate second poll returns 204.
        let again = http2
            .get(&code_url)
            .bearer_auth("coord-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(again.status(), Status::NO_CONTENT);

        // Post successful CLI credential result.
        let res = http2
            .post(format!("{base2}/api/v1/worker/auth-jobs/{fid2}/result"))
            .bearer_auth("coord-tok")
            .json(&json!({
                "worker_id": "worker-cli-1",
                "ok": true,
                "access_token": "claude-wk-access-0001",
                "refresh_token": "claude-wk-refresh-0001",
                "expires_at": 4102444800000_i64,
                "account_id": "org_wk_001",
                "email": "worker-claude@example.com",
                "extra": { "subscription_type": "max" }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), Status::OK);
    });

    let (status, completed) = fx
        .post(
            &format!("/api/v1/providers/auth/{claimed_flow_id}/complete"),
            json!({ "code_or_url": "claude-worker-otp-0001" }),
        )
        .await;
    worker_complete_task.await.unwrap();
    assert_eq!(status, Status::OK, "{completed}");
    assert_eq!(completed["flow"]["status"], "completed");
    assert_eq!(
        completed["flow"]["instance"]["display_identity"],
        "worker-claude@example.com"
    );

    // Verify secret persisted in Coordinator ServerSecretStore.
    let instance_id = completed["flow"]["instance"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let stored = fx
        .handle
        .as_ref()
        .unwrap()
        .state
        .secrets
        .get(AgentCli::Claude, &instance_id)
        .unwrap()
        .expect("persisted claude secret");
    match stored {
        ProviderSecretPayload::OAuth {
            access_token,
            refresh_token,
            account_id,
            expires_at,
            extra,
            ..
        } => {
            assert_eq!(access_token, "claude-wk-access-0001");
            assert_eq!(refresh_token.as_deref(), Some("claude-wk-refresh-0001"));
            assert_eq!(account_id.as_deref(), Some("org_wk_001"));
            assert_eq!(expires_at, Some(4_102_444_800));
            assert_eq!(
                extra.get("subscription_type").map(String::as_str),
                Some("max")
            );
        }
        other => panic!("expected OAuth secret payload, got {other:?}"),
    }

    // Polling /code after completion returns 410 Gone.
    let (status, _) = fx
        .get(&format!(
            "/api/v1/worker/auth-jobs/{claimed_flow_id}/code?worker_id=worker-cli-1"
        ))
        .await;
    assert_eq!(status, Status::GONE);

    // 4. Worker error result propagates cleanly as 422 on /complete.
    let base3 = fx.base.clone();
    let http3 = fx.http.clone();
    let worker_fail_task = tokio::spawn(async move {
        let claim_url = format!("{base3}/api/v1/worker/auth-jobs/claim");
        let job: Value = loop {
            let resp = http3
                .post(&claim_url)
                .bearer_auth("coord-tok")
                .json(&json!({
                    "worker_id": "worker-cli-1",
                    "available_clis": ["antigravity"]
                }))
                .send()
                .await
                .unwrap();
            if resp.status() == Status::OK {
                break resp.json().await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        let fid = job["flow_id"].as_str().unwrap().to_owned();
        let url_resp = http3
            .post(format!("{base3}/api/v1/worker/auth-jobs/{fid}/url"))
            .bearer_auth("coord-tok")
            .json(&json!({
                "worker_id": "worker-cli-1",
                "auth_url": "https://accounts.google.com/o/oauth2/auth?client_id=agy-cid-1",
                "captured_client_id": "agy-cid-1"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(url_resp.status(), Status::OK);

        let code_url = format!("{base3}/api/v1/worker/auth-jobs/{fid}/code?worker_id=worker-cli-1");
        loop {
            let resp = http3
                .get(&code_url)
                .bearer_auth("coord-tok")
                .send()
                .await
                .unwrap();
            if resp.status() == Status::OK {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let res = http3
            .post(format!("{base3}/api/v1/worker/auth-jobs/{fid}/result"))
            .bearer_auth("coord-tok")
            .json(&json!({
                "worker_id": "worker-cli-1",
                "ok": false,
                "error": "invalid_grant from worker CLI"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), Status::OK);
    });

    let (status, agy_started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "antigravity", "method": "oauth_pkce" }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{agy_started}");
    assert_eq!(agy_started["flow"]["status"], "pending_code_paste");
    let agy_fid = agy_started["flow"]["flow_id"].as_str().unwrap().to_owned();

    let (status, agy_err) = fx
        .post(
            &format!("/api/v1/providers/auth/{agy_fid}/complete"),
            json!({ "code_or_url": "bad-agy-code" }),
        )
        .await;
    worker_fail_task.await.unwrap();
    assert_eq!(status, Status::UNPROCESSABLE_ENTITY, "{agy_err}");
    assert_eq!(agy_err["error"], "invalid_grant from worker CLI");

    fx.stop().await;
}

#[tokio::test]
async fn codex_lease_credentials_distinguishes_chatgpt_auth_json_and_openai_token_sharing() {
    let mock_state = Arc::new(std::sync::Mutex::new(MockOAuthState {
        next_access_token: "oauth-refreshed-access-01".to_owned(),
        next_refresh_token: "oauth-refreshed-refresh-01".to_owned(),
        next_email: "codex@example.com".to_owned(),
        next_account_id: "acct_codex_mode".to_owned(),
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let fx = Fx::start_with_oauth(Some("coord-tok"), mock_oauth_configs(&mock_url)).await;
    fx.register("worker-a", &["rust"]).await;
    let run = fx
        .enqueue(json!({ "repo": "factory", "task": "Codex token_mode lease test" }))
        .await;
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let (status, _) = fx.post("/api/v1/workers/worker-a/claim", json!({})).await;
    assert_eq!(status, Status::OK);

    let now = providers::now_epoch();
    let state = &fx.handle.as_ref().unwrap().state;

    // 1. Codex Device Code instance (app_EMoamEEZ73f0CkXaXp7hrann) -> chatgpt_auth_json + id_token.
    let device_id = "codex_device_0001".to_owned();
    let mut device_extra = std::collections::BTreeMap::new();
    device_extra.insert(
        "client_id".to_owned(),
        "app_EMoamEEZ73f0CkXaXp7hrann".to_owned(),
    );
    state
        .secrets
        .put(
            AgentCli::Codex,
            &device_id,
            &ProviderSecretPayload::OAuth {
                access_token: "device-access-tok-0001".to_owned(),
                refresh_token: Some("device-refresh-tok-0001".to_owned()),
                id_token: Some("device-id-tok-0001".to_owned()),
                account_id: Some("acct_dev_01".to_owned()),
                expires_at: Some(now + 3600),
                extra: device_extra,
            },
        )
        .unwrap();
    state
        .store
        .upsert_provider_instance(&ProviderInstanceRecord {
            id: device_id.clone(),
            provider: AgentCli::Codex,
            label: "Codex Device".to_owned(),
            display_name: None,
            accent_color: None,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some("acct_fp_dev01".to_owned()),
            display_identity: Some("device@example.com".to_owned()),
            priority: 10,
            enabled: true,
            expires_at: Some(now + 3600),
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: Some(now),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    // 2. Codex Dynamic Agent Client instance (oaiapp_*) -> openai_token_sharing + id_token = None.
    let dyn_id = "codex_dyn_0001".to_owned();
    let mut dyn_extra = std::collections::BTreeMap::new();
    dyn_extra.insert("client_id".to_owned(), "oaiapp_browser_0001".to_owned());
    state
        .secrets
        .put(
            AgentCli::Codex,
            &dyn_id,
            &ProviderSecretPayload::OAuth {
                access_token: "dyn-access-tok-0001".to_owned(),
                refresh_token: Some("dyn-refresh-tok-0001".to_owned()),
                id_token: Some("dyn-id-tok-0001".to_owned()),
                account_id: Some("acct_dyn_01".to_owned()),
                expires_at: Some(now + 3600),
                extra: dyn_extra.clone(),
            },
        )
        .unwrap();
    state
        .store
        .upsert_provider_instance(&ProviderInstanceRecord {
            id: dyn_id.clone(),
            provider: AgentCli::Codex,
            label: "Codex Dynamic".to_owned(),
            display_name: None,
            accent_color: None,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some("acct_fp_dyn01".to_owned()),
            display_identity: Some("dynamic@example.com".to_owned()),
            priority: 20,
            enabled: true,
            expires_at: Some(now + 3600),
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: Some(now),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    // 3. Claude OAuth instance -> token_mode = None, id_token = None.
    let claude_id = "claude_oauth_0001".to_owned();
    state
        .secrets
        .put(
            AgentCli::Claude,
            &claude_id,
            &ProviderSecretPayload::OAuth {
                access_token: "claude-access-tok-0001".to_owned(),
                refresh_token: Some("claude-refresh-tok-0001".to_owned()),
                id_token: Some("claude-id-tok-0001".to_owned()),
                account_id: Some("org_claude_01".to_owned()),
                expires_at: Some(now + 3600),
                extra: std::collections::BTreeMap::new(),
            },
        )
        .unwrap();
    state
        .store
        .upsert_provider_instance(&ProviderInstanceRecord {
            id: claude_id.clone(),
            provider: AgentCli::Claude,
            label: "Claude OAuth".to_owned(),
            display_name: None,
            accent_color: None,
            auth_kind: AccountKind::OAuth,
            account_fingerprint: Some("acct_fp_claude01".to_owned()),
            display_identity: Some("claude@example.com".to_owned()),
            priority: 10,
            enabled: true,
            expires_at: Some(now + 3600),
            cooldown_until: None,
            last_error: None,
            last_refreshed_at: Some(now),
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    let cred_path = format!("/api/v1/worker/leases/{run_id}/credentials");

    // Device Code Codex grant returns chatgpt_auth_json + id_token (and ZERO refresh_token).
    let (status, grant) = fx
        .post(
            &cred_path,
            json!({ "worker_id": "worker-a", "provider": "codex" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{grant}");
    assert_eq!(grant["instance_id"], device_id);
    assert_eq!(grant["token_mode"], "chatgpt_auth_json");
    assert_eq!(grant["id_token"], "device-id-tok-0001");
    assert_eq!(grant["access_token"], "device-access-tok-0001");
    assert!(grant.get("refresh_token").is_none());
    assert!(!grant.to_string().contains("device-refresh-tok-0001"));

    // Dynamic oaiapp_* Codex grant returns openai_token_sharing + id_token = None.
    let (status, grant) = fx
        .post(
            &cred_path,
            json!({
                "worker_id": "worker-a",
                "provider": "codex",
                "tried_instance_ids": [device_id]
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{grant}");
    assert_eq!(grant["instance_id"], dyn_id);
    assert_eq!(grant["token_mode"], "openai_token_sharing");
    assert!(grant.get("id_token").is_none());
    assert!(grant.get("refresh_token").is_none());
    assert!(!grant.to_string().contains("dyn-id-tok-0001"));
    assert!(!grant.to_string().contains("dyn-refresh-tok-0001"));

    // Claude grant returns token_mode = None and id_token = None.
    let (status, grant) = fx
        .post(
            &cred_path,
            json!({ "worker_id": "worker-a", "provider": "claude" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{grant}");
    assert_eq!(grant["instance_id"], claude_id);
    assert!(grant.get("token_mode").is_none());
    assert!(grant.get("id_token").is_none());
    assert!(grant.get("refresh_token").is_none());

    // Force oaiapp_* instance near expiry and verify refresh preserves openai_token_sharing + id_token = None.
    state
        .secrets
        .put(
            AgentCli::Codex,
            &dyn_id,
            &ProviderSecretPayload::OAuth {
                access_token: "dyn-access-tok-0001".to_owned(),
                refresh_token: Some("dyn-refresh-tok-0001".to_owned()),
                id_token: Some("dyn-id-tok-0001".to_owned()),
                account_id: Some("acct_dyn_01".to_owned()),
                expires_at: Some(now + 30),
                extra: dyn_extra,
            },
        )
        .unwrap();
    let (status, grant) = fx
        .post(
            &cred_path,
            json!({
                "worker_id": "worker-a",
                "provider": "codex",
                "tried_instance_ids": [device_id]
            }),
        )
        .await;
    assert_eq!(status, Status::OK, "{grant}");
    assert_eq!(grant["access_token"], "oauth-refreshed-access-01");
    assert_eq!(grant["token_mode"], "openai_token_sharing");
    assert!(grant.get("id_token").is_none());
    assert!(grant.get("refresh_token").is_none());

    mock_task.abort();
    fx.stop().await;
}

#[tokio::test]
async fn codex_dynamic_agent_client_local_loopback_auto_detects_and_completes() {
    let mock_state = Arc::new(std::sync::Mutex::new(MockOAuthState {
        next_access_token: "oauth-loopback-access-01".to_owned(),
        next_refresh_token: "oauth-loopback-refresh-01".to_owned(),
        next_email: "local-chatgpt@example.com".to_owned(),
        next_account_id: "acct_loopback_01".to_owned(),
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let mut oauth_configs = mock_oauth_configs(&mock_url);
    oauth_configs.insert(
        AgentCli::Codex,
        OAuthProviderConfig {
            authorize_url: format!("{mock_url}/oauth/authorize"),
            token_url: format!("{mock_url}/oauth/token"),
            device_auth_url: Some(format!("{mock_url}/api/accounts/deviceauth/usercode")),
            device_token_url: Some(format!("{mock_url}/api/accounts/deviceauth/token")),
            device_client_id: Some("app_EMoamEEZ73f0CkXaXp7hrann".to_owned()),
            client_id: "dynamic_agent_client".to_owned(),
            client_secret: None,
            scopes: "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
                .to_owned(),
            resource: Some("https://api.openai.com/v1".to_owned()),
            default_method: ProviderAuthMethod::OAuthCodePaste,
            supports_device_code: true,
            default_redirect_uri: None,
            json_token_requests: false,
            use_cli_login: false,
            cli_login_bin: None,
        },
    );

    let fx = Fx::start_with_oauth(Some("coord-tok"), oauth_configs).await;
    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({
                "provider": "codex",
                "method": "oauth_pkce",
                "callback_base_url": "http://127.0.0.1:4242"
            }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    let flow = &started["flow"];
    assert_eq!(flow["status"], "pending_browser");
    assert_eq!(flow["method"], "oauth_pkce");
    let flow_id = flow["flow_id"].as_str().unwrap().to_owned();
    let auth_url = reqwest::Url::parse(flow["auth_url"].as_str().unwrap()).unwrap();
    let qp: std::collections::BTreeMap<String, String> = auth_url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let redirect_uri = &qp["redirect_uri"];
    assert!(redirect_uri.starts_with("http://127.0.0.1:"));
    assert!(redirect_uri.ends_with("/auth/callback"));

    // Hit the spawned ephemeral 127.0.0.1:<port>/auth/callback directly (as a local browser would).
    let cb_url = format!(
        "{redirect_uri}?code=loopback_code_01&state={}&client_id=oaiapp_local999",
        qp["state"]
    );
    let cb_resp = fx.http.get(&cb_url).send().await.unwrap();
    assert_eq!(cb_resp.status(), Status::OK);
    assert!(cb_resp.headers().contains_key("content-security-policy"));
    assert!(cb_resp.headers().contains_key("x-content-type-options"));
    let html = cb_resp.text().await.unwrap();
    assert!(html.contains("Connected to Factory"), "{html}");
    assert!(html.contains("local-chatgpt@example.com"), "{html}");

    // Polling GET /api/v1/providers/auth/{flow_id} observes automatic completion.
    let (status, polled) = fx.get(&format!("/api/v1/providers/auth/{flow_id}")).await;
    assert_eq!(status, Status::OK, "{polled}");
    assert_eq!(polled["flow"]["status"], "completed");
    assert_eq!(
        polled["flow"]["instance"]["display_identity"],
        "local-chatgpt@example.com"
    );

    // Token exchange used dynamic oaiapp_local999 client_id + resource.
    {
        let st = mock_state.lock().unwrap();
        let req = st.token_requests.last().unwrap();
        assert_eq!(req["client_id"], "oaiapp_local999");
        assert_eq!(req["resource"], "https://api.openai.com/v1");
    }

    // Lease grant for this dynamic instance returns openai_token_sharing with id_token = None.
    fx.register("worker-loopback", &["rust"]).await;
    let run = fx
        .enqueue(json!({ "repo": "factory", "task": "Loopback dynamic grant check" }))
        .await;
    let run_id = run["run_id"].as_str().unwrap().to_owned();
    let (status, _) = fx
        .post("/api/v1/workers/worker-loopback/claim", json!({}))
        .await;
    assert_eq!(status, Status::OK);
    let (status, grant) = fx
        .post(
            &format!("/api/v1/worker/leases/{run_id}/credentials"),
            json!({ "worker_id": "worker-loopback", "provider": "codex" }),
        )
        .await;
    assert_eq!(status, Status::OK, "{grant}");
    assert_eq!(grant["token_mode"], "openai_token_sharing");
    assert!(grant.get("id_token").is_none());
    assert!(grant.get("refresh_token").is_none());

    mock_task.abort();
    fx.stop().await;
}

fn mock_codex_device_configs(mock_url: &str) -> OAuthConfigMap {
    let mut oauth_configs = mock_oauth_configs(mock_url);
    oauth_configs.insert(
        AgentCli::Codex,
        OAuthProviderConfig {
            authorize_url: format!("{mock_url}/oauth/authorize"),
            token_url: format!("{mock_url}/oauth/token"),
            device_auth_url: Some(format!("{mock_url}/api/accounts/deviceauth/usercode")),
            device_token_url: Some(format!("{mock_url}/api/accounts/deviceauth/token")),
            device_client_id: Some("app_EMoamEEZ73f0CkXaXp7hrann".to_owned()),
            client_id: "dynamic_agent_client".to_owned(),
            client_secret: None,
            scopes: "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
                .to_owned(),
            resource: Some("https://api.openai.com/v1".to_owned()),
            default_method: ProviderAuthMethod::OAuthCodePaste,
            supports_device_code: true,
            default_redirect_uri: None,
            json_token_requests: false,
            use_cli_login: false,
            cli_login_bin: None,
        },
    );

    oauth_configs
}

#[tokio::test]
async fn codex_device_code_finishes_once_when_status_request_is_cancelled() {
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let mock_state = Arc::new(Mutex::new(MockOAuthState {
        exchange_gate: Some(gate.clone()),
        next_access_token: "oauth-test-device-access".to_owned(),
        next_refresh_token: "oauth-test-device-refresh".to_owned(),
        next_email: "device@example.com".to_owned(),
        next_account_id: "acct_device".to_owned(),
        ..Default::default()
    }));
    let (url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;
    let fx = Fx::start_with_oauth(Some("coord-tok"), mock_codex_device_configs(&url)).await;
    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "codex", "method": "oauth_device_code" }),
        )
        .await;
    assert_eq!(status, Status::CREATED);
    let id = started["flow"]["flow_id"].as_str().unwrap().to_owned();
    let path = format!("/api/v1/providers/auth/{id}");
    let state = fx.handle.as_ref().unwrap().state.clone();
    let request = tokio::spawn(oauth::status(
        axum::extract::State(state),
        axum::extract::Path(id),
    ));

    // Drop the HTTP handler after the provider has received the single-use code.
    tokio::time::timeout(Duration::from_secs(3), gate.wait())
        .await
        .unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    let (_, concurrent) = fx.get(&path).await;
    assert_eq!(concurrent["flow"]["status"], "pending_device_code");
    tokio::time::timeout(Duration::from_secs(3), gate.wait())
        .await
        .expect("the coordinator dropped the token request");

    let completed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let (status, reply) = fx.get(&path).await;
            assert_eq!(status, Status::OK);
            if reply["flow"]["status"] != "pending_device_code" {
                break reply;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("device approval stuck after a cancelled status request");
    assert_eq!(completed["flow"]["status"], "completed");
    assert_eq!(fx.get(&path).await.1, completed);
    assert_eq!(
        fx.get("/api/v1/providers").await.1["providers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(mock_state.lock().unwrap().token_requests.len(), 1);
    fx.stop().await;
    mock_task.abort();
}

#[tokio::test]
async fn codex_device_code_flow_omits_resource_indicator_on_exchange_and_refresh() {
    let mock_state = Arc::new(Mutex::new(MockOAuthState {
        next_access_token: "oauth-dev-access-0001".to_owned(),
        next_refresh_token: "oauth-dev-refresh-0001".to_owned(),
        next_email: "device-chatgpt@example.com".to_owned(),
        next_account_id: "acct_device_01".to_owned(),
        device_polls_before_ok: 1,
        ..Default::default()
    }));
    let (mock_url, mock_task) = spawn_mock_oauth_server(mock_state.clone()).await;

    let fx = Fx::start_with_oauth(Some("coord-tok"), mock_codex_device_configs(&mock_url)).await;
    let (status, started) = fx
        .post(
            "/api/v1/providers/auth/start",
            json!({ "provider": "codex", "method": "oauth_device_code" }),
        )
        .await;
    assert_eq!(status, Status::CREATED, "{started}");
    assert_eq!(started["flow"]["status"], "pending_device_code");
    let flow_id = started["flow"]["flow_id"].as_str().unwrap().to_owned();

    // First poll returns pending (403 from OpenAI deviceauth/token).
    let (status, p1) = fx.get(&format!("/api/v1/providers/auth/{flow_id}")).await;
    assert_eq!(status, Status::OK, "{p1}");
    assert_eq!(p1["flow"]["status"], "pending_device_code");

    tokio::time::sleep(Duration::from_millis(1100)).await;

    // Second poll completes authorization_code exchange with app_EMoamEEZ73f0CkXaXp7hrann and NO `resource`.
    let (status, p2) = fx.get(&format!("/api/v1/providers/auth/{flow_id}")).await;
    assert_eq!(status, Status::OK, "{p2}");
    assert_eq!(p2["flow"]["status"], "completed");
    let instance_id = p2["flow"]["instance"]["id"].as_str().unwrap().to_owned();

    {
        let st = mock_state.lock().unwrap();
        let req = st.token_requests.last().unwrap();
        assert_eq!(req["grant_type"], "authorization_code");
        assert_eq!(req["client_id"], "app_EMoamEEZ73f0CkXaXp7hrann");
        assert!(
            !req.contains_key("resource"),
            "device-code exchange must not include resource: {req:?}"
        );
    }

    // Force expiry and verify refresh ALSO omits `resource` for app_EMoamEEZ73f0CkXaXp7hrann.
    {
        let secrets = &fx.handle.as_ref().unwrap().state.secrets;
        let mut payload = secrets.get(AgentCli::Codex, &instance_id).unwrap().unwrap();
        if let ProviderSecretPayload::OAuth {
            ref mut expires_at, ..
        } = payload
        {
            *expires_at = Some(chrono::Utc::now().timestamp() + 30);
        }
        secrets
            .put(AgentCli::Codex, &instance_id, &payload)
            .unwrap();
    }
    let (status, tested) = fx
        .post(
            &format!("/api/v1/providers/{instance_id}/test"),
            Value::Null,
        )
        .await;
    assert_eq!(status, Status::OK, "{tested}");
    assert_eq!(tested["ok"], true);
    {
        let st = mock_state.lock().unwrap();
        let refresh = st.token_requests.last().unwrap();
        assert_eq!(refresh["grant_type"], "refresh_token");
        assert_eq!(refresh["client_id"], "app_EMoamEEZ73f0CkXaXp7hrann");
        assert!(
            !refresh.contains_key("resource"),
            "device-code refresh must not include resource: {refresh:?}"
        );
    }

    mock_task.abort();
    fx.stop().await;
}

#[tokio::test]
async fn idle_limits_poll_each_enabled_connection_and_keep_tokens_on_the_coordinator() {
    use axum::{extract::Request, http::StatusCode, routing::any};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fx = Fx::start(Some("fixture-coordinator"), |_| {}).await;
    let s = &fx.handle.as_ref().unwrap().state;
    let hits = Arc::new(AtomicUsize::new(0));
    let calls = hits.clone();
    let app = Router::new().fallback(any(move |request: Request| {
        let calls = calls.clone();
        async move {
            calls.fetch_add(1, Ordering::Relaxed);
            let path = request.uri().path().to_owned();
            let auth = request.headers()["authorization"].to_str().unwrap();
            let data = match path.as_str() {
                "/backend-api/wham/usage" => {
                    let id = request.headers()["chatgpt-account-id"].to_str().unwrap();
                    assert_eq!(auth, format!("Bearer fixture-{id}"));
                    if id == "denied" {
                        return (StatusCode::FORBIDDEN, "secret upstream response").into_response();
                    }
                    if id == "redirect" {
                        return axum::response::Redirect::temporary("/unexpected").into_response();
                    }
                    assert!(matches!(id, "a" | "b"));
                    json!({"plan_type": "plus", "rate_limit": {
                        "primary_window": {"used_percent": if id == "a" { 20 } else { 70 },
                            "limit_window_seconds": 18000, "reset_at": 4102444800_i64},
                        "secondary_window": {"used_percent": 42, "limit_window_seconds": 604800}
                    }})
                }
                "/backend-api/wham/rate-limit-reset-credits" => {
                    let id = request.headers()["chatgpt-account-id"].to_str().unwrap();
                    assert_eq!(auth, format!("Bearer fixture-{id}"));
                    assert_eq!(request.headers()["openai-beta"], "codex-1");
                    assert_eq!(request.headers()["originator"], "Codex Desktop");
                    if id == "redirect" {
                        return axum::response::Redirect::temporary("/unexpected").into_response();
                    }
                    if id != "a" {
                        return (StatusCode::SERVICE_UNAVAILABLE, "secret upstream")
                            .into_response();
                    }
                    json!({"credits":[{"id":"codex-credit", "status":"available",
                        "reset_type":"codex_rate_limits", "expires_at":"2099-01-01T00:00:00Z"}]})
                }
                "/api/oauth/usage" => {
                    assert_eq!(auth, "Bearer fixture-claude");
                    assert_eq!(request.headers()["anthropic-beta"], "oauth-2025-04-20");
                    if request.uri().query() == Some("cedar_ember=1&skip_spend=1") {
                        return Json(json!({"cedar_ember":{
                            "eligible":true,"next_grant_id":"claude_weekly","grants":[
                                {"id":"claude_weekly","usable_now":true,"resets_left":2,
                                 "type":"weekly"}
                            ]
                        }}))
                        .into_response();
                    }
                    json!({"five_hour":{"utilization":1, "resets_at":"2030-01-01T00:00:00Z"},
                        "seven_day":{"utilization":45}})
                }
                _ => return StatusCode::NOT_FOUND.into_response(),
            };
            Json(data).into_response()
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let now = providers::now_epoch();
    for (id, provider) in [
        ("a", AgentCli::Codex),
        ("b", AgentCli::Codex),
        ("disabled", AgentCli::Codex),
        ("key", AgentCli::Codex),
        ("denied", AgentCli::Codex),
        ("redirect", AgentCli::Codex),
        ("claude", AgentCli::Claude),
        ("sharing", AgentCli::Codex),
    ] {
        let mut rec = oauth_record(id, now, Some(now + 7200));
        rec.provider = provider;
        rec.account_fingerprint = Some(providers::fingerprint_secret(id));
        rec.enabled = id != "disabled";
        let payload = if id == "key" {
            rec.auth_kind = AccountKind::ApiKey;
            ProviderSecretPayload::ApiKey {
                api_key: "fixture-api".into(),
                base_url: None,
            }
        } else {
            ProviderSecretPayload::OAuth {
                access_token: format!("fixture-{id}"),
                refresh_token: Some("fixture-refresh".into()),
                id_token: None,
                account_id: Some(if provider == AgentCli::Claude {
                    Uuid::new_v4().to_string()
                } else {
                    id.into()
                }),
                expires_at: rec.expires_at,
                extra: if id == "sharing" {
                    BTreeMap::from([("client_id".into(), "oaiapp_fixture".into())])
                } else {
                    Default::default()
                },
            }
        };
        s.secrets.put(provider, id, &payload).unwrap();
        s.store.upsert_provider_instance(&rec).unwrap();
    }
    s.limits.origin.set(origin).unwrap();
    // New sign-ins wake the actual background task. No worker has registered.
    s.limits.forget("a");
    let report = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let (_, report) = fx.get("/api/v1/limits").await;
            if report["provider_instances"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row.get("plan_limits").is_some())
                .count()
                == 6
            {
                break report;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(hits.load(Ordering::Relaxed), 10);
    let rows = report["provider_instances"].as_array().unwrap();
    let plan = |id: &str| &rows.iter().find(|row| row["id"] == id).unwrap()["plan_limits"];
    for (id, used) in [("a", 20.0), ("b", 70.0), ("claude", 1.0)] {
        assert_eq!(plan(id)["instance_id"], id);
        assert_eq!(plan(id)["windows"][0]["used_percent"], used);
        assert_eq!(plan(id)["windows"].as_array().unwrap().len(), 2);
    }
    assert_eq!(plan("a")["windows"][0]["resets_at"], 4102444800_i64);
    assert_eq!(plan("a")["reset_credits"]["available_count"], 1);
    assert_eq!(plan("a")["reset_credits"]["next_credit_id"], "codex-credit");
    assert_eq!(plan("b")["windows"][1]["kind"], "weekly");
    assert!(plan("b").get("reset_credits").is_none());
    assert_eq!(plan("claude")["reset_credits"]["available_count"], 2);
    assert_eq!(
        plan("claude")["reset_credits"]["options"][0]["credit_id"],
        "claude_weekly"
    );
    assert_eq!(plan("sharing")["windows"], json!([]));
    assert!(
        plan("sharing")["error"]
            .as_str()
            .unwrap()
            .contains("device code")
    );
    assert!(plan("disabled").is_null() && plan("key").is_null());
    assert!(plan("denied")["error"].is_string() && plan("redirect")["error"].is_string());
    assert!(!report.to_string().contains("fixture-"));
    assert!(!report.to_string().contains("secret upstream"));
    assert_eq!(limits::refresh(s, false).await.unwrap(), 0);
    let (status, result) = fx.post("/api/v1/limits/refresh", json!({})).await;
    assert_eq!(status, Status::OK);
    assert_eq!(result["queued"], 6);
    assert_eq!(hits.load(Ordering::Relaxed), 20);
    // A real observation from this managed session is still usable. The
    // unsupported background poll cannot erase or fabricate quota windows.
    let mut observed: ProviderPlanLimits = serde_json::from_value(plan("a").clone()).unwrap();
    let mut newer = observed.clone();
    newer.checked_at = providers::now_epoch() + 1;
    newer.windows[0].used_percent = 21.0;
    newer.reset_credits = None;
    observed.instance_id = Some("sharing".into());
    s.limits.observe(
        vec![newer, observed],
        &s.store.list_provider_instances().unwrap(),
    );
    let (_, updated) = fx.get("/api/v1/limits").await;
    let updated = updated["provider_instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "a")
        .unwrap();
    assert_eq!(updated["plan_limits"]["windows"][0]["used_percent"], 21.0);
    assert_eq!(
        updated["plan_limits"]["reset_credits"]["available_count"],
        1
    );
    limits::refresh(s, true).await.unwrap();
    let (_, fresh) = fx.get("/api/v1/limits").await;
    let sharing = fresh["provider_instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "sharing")
        .unwrap();
    assert_eq!(sharing["status"], "connected");
    assert!(sharing["plan_limits"]["error"].is_null());
    assert_eq!(sharing["plan_limits"]["windows"][0]["used_percent"], 20.0);
    assert!(sharing["plan_limits"].get("reset_credits").is_none());
    assert_eq!(hits.load(Ordering::Relaxed), 30);
    // An older Claude sign-in may lack an organization. Show the balance but
    // omit grant actions that cannot be redeemed from this connection.
    let mut secret = s.secrets.get(AgentCli::Claude, "claude").unwrap().unwrap();
    if let ProviderSecretPayload::OAuth { account_id, .. } = &mut secret {
        *account_id = None;
    }
    s.secrets.put(AgentCli::Claude, "claude", &secret).unwrap();
    limits::refresh(s, true).await.unwrap();
    let (_, report) = fx.get("/api/v1/limits").await;
    let claude = report["provider_instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "claude")
        .unwrap();
    assert_eq!(
        claude["plan_limits"]["reset_credits"],
        json!({"available_count":2})
    );
    let deleted = fx
        .http
        .delete(format!("{}/api/v1/providers/a", fx.base))
        .bearer_auth("fixture-coordinator")
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), Status::OK);
    let (_, report) = fx.get("/api/v1/limits").await;
    assert!(
        report["provider_instances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["id"] != "a")
    );
    fx.stop().await;
    upstream.abort();
}

#[tokio::test]
async fn standalone_review_grant_is_bound_to_its_command_and_cannot_manage_settings() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(SqliteStore::open(dir.path().join("state.db")).unwrap());
    let config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let id = Uuid::new_v4();
    let local = start_local_providers(
        config,
        store,
        dir.path().join("runs"),
        "local-fixture".into(),
        Some((id, "review".into())),
    )
    .await
    .unwrap();
    let base = format!("http://{}/api/v1", local.addr);
    let client = Client::new();
    for (run, worker, token, status) in [
        (id, "review", "wrong", Status::UNAUTHORIZED),
        (id, "other", "local-fixture", Status::FORBIDDEN),
        (Uuid::new_v4(), "review", "local-fixture", Status::FORBIDDEN),
        (id, "review", "local-fixture", Status::NO_CONTENT),
    ] {
        let resp = client
            .post(format!("{base}/worker/leases/{run}/credentials"))
            .bearer_auth(token)
            .json(&json!({"worker_id":worker, "provider":"codex", "tried_instance_ids":[]}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), status);
    }
    assert_eq!(
        client
            .get(format!("{base}/providers"))
            .bearer_auth("local-fixture")
            .send()
            .await
            .unwrap()
            .status(),
        Status::NOT_FOUND
    );
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_usage_only_sees_the_selected_access_token_and_discards_its_home() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("agy");
    let homes = dir.path().join("homes");
    fs::write(&bin, r#"#!/bin/sh
set -eu
test "$*" = "usage --json"
test "$HOME" = "$USERPROFILE"
test "$HOME" = "$XDG_CONFIG_HOME"
test "$HOME" = "$TMPDIR"
test "$AGY_CLI_DISABLE_AUTO_UPDATE" = true
test "$AGY_ACP_FORCE_FILE_STORAGE" = 1
test -n "$SSH_CONNECTION"
test -z "${FACTORY_SERVER_TOKEN-}${GEMINI_API_KEY-}${GOOGLE_APPLICATION_CREDENTIALS-}"
echo "$HOME" >> "$(dirname "$0")/homes"
file="$HOME/.gemini/antigravity-cli/antigravity-oauth-token"
test -f "$file"
test -z "$(find "$file" ! -perm 600)"
test -z "$(find "$HOME" -maxdepth 0 ! -perm 700)"
grep -q '"auth_method":"consumer"' "$file"
grep -q '"expiry":' "$file"
if grep -Eq 'refresh_token|id_token|fixture-refresh|fixture-private' "$file"; then exit 21; fi
if grep -q 'access-first' "$file"; then
    left=0.75
elif grep -q 'access-second' "$file"; then
    left=0.50
else
    echo "fixture-private" >&2
    echo '{"status":"FAILURE","response":"fixture-private"}'
    exit 1
fi
cat <<EOF
{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
{"name":"Gemini","buckets":[
{"id":"gemini-weekly","window":"weekly","remaining_fraction":$left,"reset_time":"2030-01-01T00:00:00Z"},
{"id":"gemini-5h","window":"5h","remaining_fraction":1,"disabled":true}]},
{"name":"Claude & GPT","buckets":[
{"id":"3p-5h","window":"5h","remaining_fraction":0},
{"id":"3p-weekly","window":"weekly","remaining_fraction":1.5}]}]}}}
EOF
"#).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = mock_oauth_configs("http://127.0.0.1:1");
    let mut agy = config.get(AgentCli::Antigravity).unwrap().clone();
    agy.cli_login_bin = Some(bin);
    config.insert(AgentCli::Antigravity, agy);
    let fx = Fx::start_with_oauth(Some("coordinator"), config).await;
    let s = &fx.handle.as_ref().unwrap().state;
    let now = providers::now_epoch();
    for id in ["first", "second", "failure"] {
        let mut rec = oauth_record(id, now, Some(now + 3600));
        rec.provider = AgentCli::Antigravity;
        s.secrets
            .put(
                rec.provider,
                id,
                &ProviderSecretPayload::OAuth {
                    access_token: format!("access-{id}"),
                    refresh_token: Some("fixture-refresh".into()),
                    id_token: Some("fixture-private".into()),
                    account_id: None,
                    expires_at: rec.expires_at,
                    extra: Default::default(),
                },
            )
            .unwrap();
        s.store.upsert_provider_instance(&rec).unwrap();
    }
    s.limits.origin.set("http://127.0.0.1:1".into()).unwrap();
    limits::refresh(s, true).await.unwrap();
    let (_, report) = fx.get("/api/v1/limits").await;
    let rows = report["provider_instances"].as_array().unwrap();
    let plan = |id: &str| &rows.iter().find(|row| row["id"] == id).unwrap()["plan_limits"];
    for (id, used) in [("first", 25.0), ("second", 50.0)] {
        let windows = &plan(id)["windows"];
        assert_eq!(plan(id)["instance_id"], id);
        assert_eq!(windows.as_array().unwrap().len(), 2, "{report}");
        assert_eq!(windows[0]["kind"], "weekly");
        assert_eq!(windows[0]["used_percent"], used);
        assert_eq!(windows[0]["resets_at"], 1_893_456_000);
        assert_eq!(windows[1]["kind"], "session");
        assert_eq!(windows[1]["used_percent"], 100.0);
    }
    assert!(plan("failure")["error"].is_string());
    assert!(!report.to_string().contains("fixture-"));
    assert!(!report.to_string().contains("access-"));
    let dirs = fs::read_to_string(homes).unwrap();
    let unique = dirs.lines().collect::<std::collections::HashSet<_>>();
    assert!(unique.len() >= 3);
    assert_eq!(unique.len(), dirs.lines().count());
    assert!(unique.iter().all(|home| !Path::new(home).exists()));
    fx.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_native_renewal_persists_rotation_even_when_quota_fails() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("agy");
    fs::write(&bin, r#"#!/bin/sh
set -eu
test "$*" = "usage --json"
file="$HOME/.gemini/antigravity-cli/antigravity-oauth-token"
grep -q '"refresh_token":"old-refresh"' "$file"
echo "$HOME" >> "$(dirname "$0")/homes"
if grep -q '"access_token":"old-access"' "$file"; then
  echo '{"auth_method":"consumer","token":{"access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":3600}}' > "$file"
fi
echo "old-refresh" >&2
exit 1
"#).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = mock_oauth_configs("http://127.0.0.1:1");
    let mut agy = config.get(AgentCli::Antigravity).unwrap().clone();
    agy.use_cli_login = true;
    agy.cli_login_bin = Some(bin);
    config.insert(AgentCli::Antigravity, agy);
    // Control the sweep explicitly, without a concurrent startup timer.
    let mut state = AppState::new(
        Arc::new(SqliteStore::open(dir.path().join("state.db")).unwrap()),
        FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap(),
        dir.path().join("runs"),
        None,
        "coordinator",
    );
    state.oauth_configs = Arc::new(config);
    let s = &state;
    let now = providers::now_epoch();
    for (id, expires_at) in [
        ("due", now + 250),
        ("expired", now - 10),
        ("later", now + 3600),
    ] {
        let mut rec = oauth_record(id, now, Some(expires_at));
        rec.provider = AgentCli::Antigravity;
        rec.display_identity = Some("test@example.com".into());
        let token = if id == "expired" {
            "stale-access"
        } else {
            "old-access"
        };
        s.secrets
            .put(
                rec.provider,
                id,
                &ProviderSecretPayload::OAuth {
                    access_token: token.into(),
                    refresh_token: Some("old-refresh".into()),
                    id_token: None,
                    account_id: None,
                    expires_at: rec.expires_at,
                    extra: BTreeMap::from([("client_id".into(), "native-test".into())]),
                },
            )
            .unwrap();
        s.store.upsert_provider_instance(&rec).unwrap();
    }
    tokio::join!(oauth::renew_due(s), oauth::renew_due(s));
    let rec = s.store.get_provider_instance("due").unwrap().unwrap();
    assert!(rec.expires_at.unwrap() >= now + 3500);
    assert!(rec.last_error.is_none());
    assert_eq!(rec.display_identity.as_deref(), Some("test@example.com"));
    let saved = s
        .secrets
        .get(AgentCli::Antigravity, "due")
        .unwrap()
        .unwrap();
    assert!(
        matches!(saved, ProviderSecretPayload::OAuth { access_token, refresh_token, extra, .. }
        if access_token == "rotated-access" && refresh_token.as_deref() == Some("rotated-refresh")
            && extra.get("client_id").is_some_and(|v| v == "native-test"))
    );
    let expired = s.store.get_provider_instance("expired").unwrap().unwrap();
    assert_eq!(expired.expires_at, Some(now - 10));
    assert!(
        expired
            .last_error
            .is_some_and(|s| !s.contains("old-refresh"))
    );
    let homes = fs::read_to_string(dir.path().join("homes")).unwrap();
    assert_eq!(homes.lines().count(), 2);
    assert!(homes.lines().all(|home| !Path::new(home).exists()));
}

#[tokio::test]
async fn rejected_renewal_drops_cached_resets_and_blocks_an_unexpired_bearer() {
    use axum::extract::Request;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let requests = Arc::new(AtomicUsize::new(0));
    let observed = requests.clone();
    let app = Router::new().fallback(any(move |req: Request| {
        let observed = observed.clone();
        async move {
            if req.uri().path() == "/oauth/token" {
                return (Status::UNAUTHORIZED, Json(json!({"error":"invalid_grant"})))
                    .into_response();
            }
            observed.fetch_add(1, Ordering::Relaxed);
            Json(match req.uri().path() {
                "/backend-api/wham/usage" => json!({"rate_limit":{
                    "primary_window":{"used_percent":25,"limit_window_seconds":18000}
                }}),
                "/backend-api/wham/rate-limit-reset-credits" => json!({"credits":[
                    {"id":"banked", "status":"available", "reset_type":"codex_rate_limits",
                     "expires_at":"2099-01-01T00:00:00Z"}
                ]}),
                _ => json!({"code":"reset"}),
            })
            .into_response()
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fx = Fx::start_full(
        Some("fixture-coordinator"),
        |_| {},
        false,
        Some(mock_oauth_configs(&origin)),
        false,
    )
    .await;
    let s = &fx.handle.as_ref().unwrap().state;
    let now = providers::now_epoch();
    let mut rec = oauth_record("rejected", now, Some(now + 7200));
    rec.account_fingerprint = Some(providers::fingerprint_secret("fixture-account"));
    s.secrets
        .put(
            rec.provider,
            &rec.id,
            &ProviderSecretPayload::OAuth {
                access_token: "fixture-access".into(),
                refresh_token: Some("fixture-refresh".into()),
                id_token: None,
                account_id: Some("workspace".into()),
                expires_at: rec.expires_at,
                extra: Default::default(),
            },
        )
        .unwrap();
    s.store.upsert_provider_instance(&rec).unwrap();
    s.limits.origin.set(origin).unwrap();
    limits::refresh(s, true).await.unwrap();
    let (_, report) = fx.get("/api/v1/limits").await;
    assert_eq!(
        report["provider_instances"][0]["plan_limits"]["reset_credits"]["available_count"],
        1
    );
    let before = requests.load(Ordering::Relaxed);

    // Move the broker clock into the renewal window, keeping the token usable
    // on the polling and redemption paths unless the rejection is honored.
    assert!(
        oauth::ensure_fresh_oauth_token(s, &rec, now + 7100)
            .await
            .is_err()
    );
    let (_, report) = fx.get("/api/v1/limits").await;
    assert!(report["provider_instances"][0]["plan_limits"]["reset_credits"].is_null());
    s.store
        .record_provider_cooldown(&rec.id, now + 600, Some("quota hit"))
        .unwrap();
    limits::refresh(s, true).await.unwrap();
    let (_, report) = fx.get("/api/v1/limits").await;
    let plan = &report["provider_instances"][0]["plan_limits"];
    assert!(plan["error"].as_str().unwrap().contains("Reconnect"));
    assert!(plan["reset_credits"].is_null());
    let (_, reply) = fx.post("/api/v1/providers/rejected/reset-credits/consume", json!({
        "account_fingerprint":rec.account_fingerprint, "credit_id":"banked", "request_id":Uuid::new_v4()
    })).await;
    assert_eq!(reply, json!({"code":"unavailable"}));
    assert_eq!(requests.load(Ordering::Relaxed), before);
    assert_eq!(
        s.store
            .get_provider_instance(&rec.id)
            .unwrap()
            .unwrap()
            .cooldown_until,
        Some(now + 600)
    );
    fx.stop().await;
    upstream.abort();
}

#[tokio::test]
async fn reset_credits_require_a_current_grant_and_one_explicit_confirmation_per_account() {
    use axum::{extract::Request, http::Method};
    use tokio::sync::Notify;

    // Only the two explicit requests below should contend for a debit lock.
    let fx = Fx::start_full(Some("fixture-coordinator"), |_| {}, false, None, false).await;
    let s = &fx.handle.as_ref().unwrap().state;
    let now = providers::now_epoch();
    let org = Uuid::new_v4();
    let fingerprint = providers::fingerprint_secret("fixture-account");
    for (id, provider) in [
        ("codex", AgentCli::Codex),
        ("alias", AgentCli::Codex),
        ("switched", AgentCli::Codex),
        ("disabled", AgentCli::Codex),
        ("claude", AgentCli::Claude),
        ("bad-org", AgentCli::Claude),
        ("other", AgentCli::Antigravity),
    ] {
        let mut rec = oauth_record(id, now, Some(now + 7200));
        rec.provider = provider;
        rec.account_fingerprint = Some(fingerprint.clone());
        rec.enabled = id != "disabled";
        rec.cooldown_until = Some(now + 1800);
        rec.last_error = Some("quota hit".into());
        s.store.upsert_provider_instance(&rec).unwrap();
        s.secrets
            .put(
                provider,
                id,
                &ProviderSecretPayload::OAuth {
                    access_token: format!("fixture-{id}"),
                    refresh_token: None,
                    id_token: None,
                    account_id: Some(match id {
                        "claude" => org.to_string(),
                        "bad-org" => "../malformed".into(),
                        _ => "workspace".into(),
                    }),
                    expires_at: rec.expires_at,
                    extra: Default::default(),
                },
            )
            .unwrap();
    }

    let posts = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let app = Router::new().fallback(any({
        let posts = posts.clone();
        let started = started.clone();
        let release = release.clone();
        move |request: Request| {
            let posts = posts.clone();
            let started = started.clone();
            let release = release.clone();
            async move {
                let path = request.uri().path().to_owned();
                if request.method() == Method::GET {
                    return match path.as_str() {
                        "/backend-api/wham/rate-limit-reset-credits" => Json(json!({"credits": [
                            {"id":"credit-1","reset_type":"codex_rate_limits","status":"available","expires_at":"2099-01-01T00:00:00Z"}
                        ]})).into_response(),
                        "/api/oauth/usage" => Json(json!({"cedar_ember":{"eligible":true,
                            "next_grant_id":"session","grants":[
                                {"id":"session","usable_now":true,"resets_left":1,"type":"session"},
                                {"id":"weekly_01","usable_now":true,"resets_left":2,"type":"weekly"}
                            ]}})).into_response(),
                        _ => Status::NOT_FOUND.into_response(),
                    };
                }
                let (parts, body) = request.into_parts();
                let data: Value = serde_json::from_slice(&axum::body::to_bytes(body, 2048).await.unwrap()).unwrap();
                let is_first = {
                    let mut log = posts.lock().unwrap();
                    log.push((path.clone(), parts.headers, data));
                    log.len() == 1
                };
                if is_first {
                    started.notify_one();
                    release.notified().await;
                    return (Status::BAD_GATEWAY, "private upstream error").into_response();
                }
                if path.contains("/organizations/") {
                    Json(json!({"result":"already_used"})).into_response()
                } else {
                    Json(json!({"code":"reset","extra":"private upstream data"})).into_response()
                }
            }
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    s.limits
        .origin
        .set(format!("http://{}", listener.local_addr().unwrap()))
        .unwrap();
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let path = |id: &str| format!("/api/v1/providers/{id}/reset-credits/consume");
    let request_id = Uuid::new_v4();
    let body =
        json!({"credit_id":"credit-1","request_id":request_id, "account_fingerprint":fingerprint});
    let codex = path("codex");
    let unauthenticated = fx
        .http
        .post(format!("{}{codex}", fx.base))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status(), Status::UNAUTHORIZED);
    // A reconnect can replace the account between opening the dialog and
    // confirming, even when the provider returns the same grant ID.
    let mut switched = s.store.get_provider_instance("switched").unwrap().unwrap();
    switched.account_fingerprint = Some(providers::fingerprint_secret("replacement"));
    s.store.upsert_provider_instance(&switched).unwrap();
    assert_eq!(
        fx.post(&path("switched"), body.clone()).await.1,
        json!({"code":"unavailable"})
    );
    for blank in [None, Some(" "), Some("")] {
        let mut missing = body.clone();
        missing
            .as_object_mut()
            .unwrap()
            .remove("account_fingerprint");
        if let Some(value) = blank {
            missing["account_fingerprint"] = json!(value);
        }
        assert!(fx.post(&codex, missing).await.0.is_client_error());
    }
    for id in ["disabled", "bad-org", "other"] {
        assert_eq!(
            fx.post(&path(id), body.clone()).await.1,
            json!({"code":"unavailable"})
        );
    }
    assert_eq!(
        fx.post(&path("missing"), body.clone()).await.0,
        Status::NOT_FOUND
    );
    assert!(
        fx.post(
            &codex,
            json!({"credit_id":"credit-1","request_id":"bad","account_fingerprint":fingerprint})
        )
        .await
        .0
        .is_client_error()
    );
    assert_eq!(
        fx.post(
            &codex,
            json!({"credit_id":"stale","request_id":request_id,"account_fingerprint":fingerprint})
        )
        .await
        .1,
        json!({"code":"no_credit"})
    );
    assert!(posts.lock().unwrap().is_empty());

    let (first, overlap) = tokio::join!(fx.post(&codex, body.clone()), async {
        tokio::time::timeout(Duration::from_secs(3), started.notified())
            .await
            .unwrap();
        let result = fx.post(&path("alias"), body.clone()).await;
        release.notify_one();
        result
    });
    assert_eq!(first.1, json!({"code":"unavailable"}));
    assert_eq!(overlap.1, json!({"code":"cooldown"}));
    assert_eq!(posts.lock().unwrap().len(), 1);
    let record = |id| s.store.get_provider_instance(id).unwrap().unwrap();
    assert_eq!(record("codex").cooldown_until, Some(now + 1800));

    // A manual retry after an uncertain response must reuse the same idempotency key.
    assert_eq!(fx.post(&codex, body).await.1, json!({"code":"reset"}));
    assert!(record("codex").cooldown_until.is_none());
    assert!(record("codex").last_error.is_none());
    assert!(record("alias").cooldown_until.is_some());
    let claude_request = Uuid::new_v4();
    let chosen = json!({"credit_id":"weekly_01","request_id":claude_request,"account_fingerprint":fingerprint});
    assert_eq!(
        fx.post(&path("claude"), chosen).await.1,
        json!({"code":"already_redeemed"})
    );
    assert!(record("claude").cooldown_until.is_some());

    let log = posts.lock().unwrap().clone();
    assert_eq!(log.len(), 3);
    for (url, headers, body) in &log[..2] {
        assert_eq!(url, "/backend-api/wham/rate-limit-reset-credits/consume");
        assert_eq!(headers["authorization"], "Bearer fixture-codex");
        assert_eq!(headers["chatgpt-account-id"], "workspace");
        assert_eq!(headers["openai-beta"], "codex-1");
        assert_eq!(headers["originator"], "Codex Desktop");
        assert_eq!(
            *body,
            json!({"credit_id":"credit-1","redeem_request_id":request_id})
        );
    }
    let (url, headers, body) = &log[2];
    assert_eq!(url, &format!("/api/organizations/{org}/reset_rate_limits"));
    assert_eq!(headers["authorization"], "Bearer fixture-claude");
    assert_eq!(headers["anthropic-beta"], "oauth-2025-04-20");
    assert!(!headers.contains_key("chatgpt-account-id"));
    assert_eq!(
        *body,
        json!({"program":"cedar_ember","grant_id":"weekly_01","request_id":claude_request})
    );
    mock.abort();
    fx.stop().await;
}
#[tokio::test]
async fn usage_sync_is_private_idempotent_and_never_billed_or_reexported() {
    let fx = Fx::start(Some("test-sync"), |_| {}).await;
    let store = &fx.handle.as_ref().unwrap().state.store;
    let ts = providers::now_epoch();
    let day = ts / 86400;
    store
        .upsert_provider_instance(&oauth_record("one", ts, None))
        .unwrap();
    let source = "a".repeat(64);
    let manifest = format!("/api/v1/usage/sync?source={source}");
    let batch = format!("{manifest}&day={day}");
    let denied = fx
        .http
        .get(format!("{}{manifest}", fx.base))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), Status::UNAUTHORIZED);
    let (_, info) = fx.get(&manifest).await;
    assert_eq!(info["instances"], json!([{"id":"one","provider":"codex"}]));
    let shared = json!({"event_id":"b".repeat(64),"provider":"claude","model":"new-model",
        "instance_id":null,"session_id":"c".repeat(64),"timestamp_ms":ts*1000,"speed":"standard",
        "model_calls":1,"uncached_input_tokens":50,"cached_input_tokens":30,
        "cache_creation_tokens":20,"output_tokens":50,"reasoning_tokens":10});
    let bound = json!({"event_id":"d".repeat(64),"provider":"codex","model":"other",
        "instance_id":"one","session_id":"e".repeat(64),"timestamp_ms":ts*1000,
        "reported_cost_usd":1.0,"speed":"fast","model_calls":1,"output_tokens":2});
    let payload = json!([shared, bound]);
    for _ in 0..2 {
        let (code, res) = fx.post(&batch, payload.clone()).await;
        assert_eq!(code, Status::OK, "{res}");
        assert_eq!(res["count"], 2);
    }
    let (_, info) = fx.get(&manifest).await;
    assert_eq!(
        info["days"][day.to_string()],
        sha256(&serde_json::to_vec(&payload).unwrap())
    );
    let mut replay = shared.clone();
    replay["origin"] = json!("factory");
    let mut invalid = bound.clone();
    invalid["instance_id"] = json!("gone");
    for malformed in [
        json!([]),
        json!([replay]),
        json!([shared, shared]),
        json!([invalid]),
    ] {
        assert_eq!(fx.post(&batch, malformed).await.0, Status::BAD_REQUEST);
    }
    // Another Mac may have an identical copy. The event must count once.
    let duplicate = batch.replace(&source, &"f".repeat(64));
    assert_eq!(fx.post(&duplicate, json!([shared])).await.0, Status::OK);
    let starts = (0..7)
        .rev()
        .map(|n| ts - 60 - n * 86400 - i64::from(n > 3) * 3600)
        .collect::<Vec<_>>();
    let calendar = starts
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let (_, daily) = fx
        .get(&format!("/api/v1/usage?window=7d&day_starts={calendar}"))
        .await;
    assert_eq!(daily["start_at"], starts[0]);
    assert_eq!(daily["buckets"].as_array().unwrap().len(), 7);
    assert_eq!(daily["buckets"][6]["turn_count"], 2);
    assert_eq!(
        fx.get("/api/v1/usage?window=7d&day_starts=0,1").await.0,
        Status::BAD_REQUEST
    );
    let (_, r) = fx.get("/api/v1/usage?environments=%40t3").await;
    assert_eq!(r["totals"]["t3_records"], 2);
    assert_eq!(r["totals"]["unpriced_tokens"], 150);
    assert_eq!(r["totals"]["reasoning_tokens"], 10);
    assert_eq!(r["totals"]["fast_usd"], 1.0);
    assert_eq!(r["totals"]["total_usd"], 1.0);
    assert_eq!(r["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(
        fx.get("/api/v1/usage?environments=local").await.1["totals"]["turn_count"],
        0
    );
    assert_eq!(
        fx.get("/api/v1/usage?account=codex:coord:one").await.1["totals"]["turn_count"],
        1
    );
    assert_eq!(
        fx.get("/api/v1/usage/sync/native").await.1,
        json!({"events":[],"next":null})
    );
    assert_eq!(fx.get("/api/v1/runs").await.1, json!([]));
    let settings = json!({"usage_model_aliases":{"new-model":"canonical"},
        "usage_price_overrides":{"canonical":{"input_cost_per_million_tokens":10.0,
        "cache_read_cost_per_million_tokens":1.0,"cache_write_cost_per_million_tokens":20.0,
        "output_cost_per_million_tokens":40.0}}});
    let save = fx
        .req(reqwest::Method::PUT, "/api/v1/usage/pricing")
        .json(&settings)
        .send()
        .await
        .unwrap();
    assert_eq!(save.status(), Status::OK);
    let (_, r) = fx.get("/api/v1/usage?account=claude:t3").await;
    assert_eq!(r["pricing"]["settings"], settings);
    assert_eq!(r["totals"]["unpriced_tokens"], 0);
    assert_eq!(r["breakdowns"]["model"][0]["name"], "canonical");
    assert!((r["totals"]["total_usd"].as_f64().unwrap() - 0.00293).abs() < 1e-12);
    let mut cheaper = bound;
    cheaper["reported_cost_usd"] = json!(0.5);
    assert_eq!(
        fx.post(&batch, json!([shared, cheaper])).await.0,
        Status::OK
    );
    assert_eq!(
        fx.get("/api/v1/usage?provider=codex").await.1["totals"]["total_usd"],
        0.5
    );
    fx.stop().await;
}

#[tokio::test]
async fn usage_pricing_loads_cached_rates_and_rejects_negative_overrides() {
    let fx = Fx::start(Some("test-rates"), |_| {}).await;
    let store = &fx.handle.as_ref().unwrap().state.store;
    store
        .set_usage_price_data(
            "catalog",
            br#"{"model":{"input_cost_per_token":0.000003,"output_cost_per_token":0.000004}}"#,
        )
        .unwrap();
    let db = fx.dir.path().join("state.db");
    let saved = factory_store::SqliteStore::open(&db).unwrap();
    assert!(saved.usage_price_data("catalog").unwrap().is_some());
    let (_, info) = fx.post("/api/v1/usage/rates/refresh", Value::Null).await;
    assert_eq!(info["known_models"], 1);
    assert_eq!(info["status"], "fresh");
    let bad = json!({"usage_price_overrides":{"bad":{"input_cost_per_million_tokens":-1,"output_cost_per_million_tokens":1}}});
    assert_eq!(
        fx.req(reqwest::Method::PUT, "/api/v1/usage/pricing")
            .json(&bad)
            .send()
            .await
            .unwrap()
            .status(),
        Status::BAD_REQUEST
    );
    fx.stop().await;
}
#[tokio::test]
async fn usage_profiles_match_by_session_and_remap_history_without_reuploading() {
    const PATH: &str = "/api/v1/usage/sync/profiles";
    let fx = Fx::start(Some("test-sync"), |_| {}).await;
    let db = &fx.handle.as_ref().unwrap().state.store;
    let ts = providers::now_epoch();
    for (id, provider) in [
        ("one", AgentCli::Codex),
        ("two", AgentCli::Codex),
        ("other", AgentCli::Claude),
    ] {
        let mut record = oauth_record(id, ts, None);
        record.provider = provider;
        record.display_identity = Some(format!("{id}@example.org"));
        record.account_fingerprint = Some(providers::fingerprint_secret(&format!("codex:{id}")));
        db.upsert_provider_instance(&record).unwrap();
    }
    assert_eq!(
        fx.http
            .get(format!("{}{PATH}", fx.base))
            .send()
            .await
            .unwrap()
            .status(),
        Status::UNAUTHORIZED
    );
    let source = "a".repeat(64);
    let folder = "b".repeat(64);
    let second = "c".repeat(64);
    let manifest = format!("/api/v1/usage/sync?source={source}");
    let (_, info) = fx.get(&manifest).await;
    assert_eq!(info["profile_mapping"], 1);
    assert!(!info.to_string().contains("@example.org"));
    let version = |id: &str| {
        info["identity_keys"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["id"] == id)
            .unwrap()["version"]
            .clone()
    };
    let shared = json!({"profile_id":folder,"provider":"codex","name":"Shared Codex",
        "configured":true,"shared":true,"session_matching":true});
    let single = json!({"profile_id":second,"provider":"codex","name":"Two",
        "configured":true,"shared":false,"session_matching":false});
    let scan = json!({"source":source,"profiles":[shared,single]});
    let (status, registry) = fx.post(PATH, scan.clone()).await;
    assert_eq!(status, Status::OK, "{registry}");
    assert_eq!(registry["profiles"][0]["reason"], "shared");
    assert_eq!(registry["profiles"][1]["reason"], "name");
    assert_eq!(registry["profiles"][1]["suggested_instance_id"], "two");
    assert!(registry["profiles"][1]["instance_id"].is_null());
    let event = |key: &str| {
        json!({"event_id":key.repeat(64),"provider":"codex","profile_id":folder,
        "model":"model","session_id":key.repeat(64),"timestamp_ms":ts*1000,"speed":"standard",
        "model_calls":1,"uncached_input_tokens":100})
    };
    let mut first = event("1");
    first["instance_id"] = json!("one");
    first["session_version"] = version("one");
    let mut next = event("2");
    next["instance_id"] = json!("two");
    next["session_version"] = version("two");
    let mut unnamed = event("4");
    unnamed["profile_id"] = json!(second);
    let payload = json!([first, next, event("3"), unnamed]);
    let url = format!("{manifest}&day={}", ts / 86400);
    assert_eq!(fx.post(&url, payload.clone()).await.0, Status::OK);
    let mut bad = payload;
    bad[1]["session_version"] = version("one");
    assert_eq!(fx.post(&url, bad).await.0, Status::BAD_REQUEST);
    let counts = |r: &Value| {
        r["breakdowns"]["account"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                (
                    a["account_id"].as_str().unwrap().to_string(),
                    a["turn_count"].as_u64().unwrap(),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let report = "/api/v1/usage?environments=%40t3";
    let initial = counts(&fx.get(report).await.1);
    assert_eq!(initial["codex:coord:one"], 1);
    assert_eq!(initial["codex:coord:two"], 1);
    assert_eq!(initial["codex:t3"], 2);
    let patch = |profile: &str, mode: &str, id: Option<&str>| {
        fx.req(reqwest::Method::PUT, PATH).json(&json!({
            "source":source,"profile_id":profile,"mode":mode,"instance_id":id
        }))
    };
    assert_eq!(
        patch(&folder, "manual", Some("other"))
            .send()
            .await
            .unwrap()
            .status(),
        Status::BAD_REQUEST
    );
    assert_eq!(
        patch(&folder, "manual", Some("one"))
            .send()
            .await
            .unwrap()
            .status(),
        Status::OK
    );
    assert_eq!(
        patch(&second, "manual", Some("one"))
            .send()
            .await
            .unwrap()
            .status(),
        Status::BAD_REQUEST
    );
    assert_eq!(fx.post(PATH, scan.clone()).await.0, Status::OK);
    assert_eq!(counts(&fx.get(report).await.1)["codex:coord:one"], 3);
    assert_eq!(
        patch(&folder, "unmapped", None)
            .send()
            .await
            .unwrap()
            .status(),
        Status::OK
    );
    assert_eq!(counts(&fx.get(report).await.1)["codex:t3"], 4);
    assert_eq!(
        patch(&folder, "auto", None).send().await.unwrap().status(),
        Status::OK
    );
    assert_eq!(counts(&fx.get(report).await.1), initial);
    let mut rec = db.get_provider_instance("one").unwrap().unwrap();
    rec.account_fingerprint = Some("different-account".into());
    db.upsert_provider_instance(&rec).unwrap();
    assert_eq!(counts(&fx.get(report).await.1)["codex:t3"], 3);
    let other_source = "f".repeat(64);
    let mut other = scan;
    other["source"] = json!(other_source);
    assert_eq!(fx.post(PATH, other).await.0, Status::OK);
    assert_eq!(
        fx.get(PATH).await.1["profiles"].as_array().unwrap().len(),
        4
    );
    assert_eq!(
        fx.get(&manifest).await.1["profiles"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        fx.get("/api/v1/usage/sync/native").await.1["events"],
        json!([])
    );
    fx.stop().await;
}

#[tokio::test]
async fn usage_profile_identity_conflicts_overrides_and_inactive_folders_are_safe() {
    let fx = Fx::start(Some("test-sync"), |_| {}).await;
    let db = &fx.handle.as_ref().unwrap().state.store;
    let ts = providers::now_epoch();
    let source = "b".repeat(64);
    let folder = "a".repeat(64);
    let second = "c".repeat(64);
    let mut one = oauth_record("one", ts, None);
    one.display_identity = Some("one@example.org".into());
    db.upsert_provider_instance(&one).unwrap();
    let key = factory_store::usage_profiles::identity_key(&one).unwrap();
    assert_eq!(key.display_hash, Some(sha256(b"one@example.org")));
    let profile = json!({"profile_id":folder,"provider":"codex","name":"Different name",
        "configured":true,"shared":false,"session_matching":false,
        "detection":{"kind":"identity","instance_id":"one","version":key.version}});
    let scan = |items: Value| {
        db.register_usage_profiles(
            serde_json::from_value(json!({
                "source":source,"profiles":items
            }))
            .unwrap(),
        )
    };
    let patch = |mode: &str, id: Option<&str>| {
        db.set_usage_profile(
            &serde_json::from_value(json!({
                "source":source,"profile_id":second,"mode":mode,"instance_id":id
            }))
            .unwrap(),
        )
    };
    assert_eq!(scan(json!([profile])).unwrap().0[0].reason, "identity");
    assert!(!scan(json!([profile])).unwrap().1);
    let mut another = profile.clone();
    another["profile_id"] = json!(second);
    let pair = json!([profile, another]);
    let initial = scan(pair.clone()).unwrap().0;
    assert!(
        initial
            .iter()
            .all(|m| m.instance_id.is_none() && m.reason == "conflict")
    );
    assert_eq!(patch("manual", Some("one")).unwrap()[1].reason, "manual");
    let after = scan(pair).unwrap().0;
    assert_eq!(after[0].reason, "conflict");
    assert_eq!(after[1].instance_id.as_deref(), Some("one"));
    let mut gone = profile.clone();
    gone["detection"] = json!({"kind":"none"});
    let inactive = scan(json!([gone])).unwrap().0;
    assert!(!inactive[1].active);
    assert!(patch("manual", Some("one")).is_err());
    assert!(patch("auto", None).is_ok());
    one.display_identity = Some("changed@example.org".into());
    db.upsert_provider_instance(&one).unwrap();
    assert!(scan(json!([profile])).is_err());
    let mut switched = profile;
    switched["detection"]["version"] = json!(
        factory_store::usage_profiles::identity_key(&one)
            .unwrap()
            .version
    );
    let mapped = scan(json!([switched])).unwrap().0;
    assert_eq!(mapped[0].reason, "shared");
    assert_eq!(mapped[0].instance_id, None);
    fx.stop().await;
}

#[tokio::test]
async fn pause_holds_new_claims_until_operator_resume() {
    let fx = Fx::start(None, |_| {}).await;
    fx.register("worker-a", &["rust"]).await;
    let run = fx.enqueue(json!({"repo":"factory","task":"pending"})).await;
    let path = automation_marker(fx.dir.path());
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, []).unwrap();
    let route = "/api/v1/workers/worker-a/claim";
    assert_eq!(fx.post(route, Value::Null).await.0, Status::NO_CONTENT);
    fs::remove_file(path).unwrap();
    let (status, claim) = fx.post(route, Value::Null).await;
    assert_eq!(status, Status::OK);
    assert_eq!(claim["run"]["run_id"], run["run_id"]);
}
