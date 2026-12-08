use crate::*;
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode, Uri, header},
    response::IntoResponse,
    routing::any,
};
use factory_core::{BuildClass, GitHost, ProxyConfig, RepoConfig, RiskTier};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

const REAL_OPENAI: &str = "sk-real-openai-key";
const REAL_ANTHROPIC: &str = "sk-ant-real-key";

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, HeaderMap, Bytes)>>>);

/// Local mock upstream: JSON usage for `/v1/chat/completions`, SSE for `/v1/messages`.
/// An `x-mock` request header selects `sse-no-usage` or `redirect` (to `x-mock-location`).
async fn mock_upstream(seen: Seen) -> String {
    let app = Router::new().fallback(any(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let seen = seen.clone();
        async move {
            seen.0
                .lock()
                .expect("lock")
                .push((uri.to_string(), headers.clone(), body));
            let mock = headers
                .get("x-mock")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default();
            if mock == "redirect" {
                let to = headers["x-mock-location"].clone();
                return (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, to)]).into_response();
            }
            if mock == "quota" {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    axum::Json(json!({"error": {"code": "insufficient_quota"}})),
                ).into_response();
            }
            if mock == "sse-no-usage" {
                let sse = concat!(
                    "event: content_block_delta\n",
                    "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}\n\n",
                    "event: message_stop\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                );
                return ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response();
            }
            if uri.path() == "/v1/messages" {
                let sse = concat!(
                    "event: message_start\n",
                    "data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":800,\"cache_creation_input_tokens\":100,\"cache_creation\":{\"ephemeral_1h_input_tokens\":40},\"output_tokens\":1}}}\n\n",
                    "event: message_delta\n",
                    "data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":500}}\n\n",
                    "event: message_stop\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                );
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            } else {
                axum::Json(json!({
                    "id": "x",
                    "model": "gpt-5-2026",
                    "choices": [],
                    "usage": {"prompt_tokens": 2_000_000, "completion_tokens": 100_000,
                        "prompt_tokens_details": {"cached_tokens": if mock == "cache" { 1_800_000 } else { 0 }}}
                }))
                .into_response()
            }
        }
    }));
    serve_mock(app).await
}

async fn serve_mock(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

fn proxy_cfg(max: usize) -> ProxyConfig {
    ProxyConfig {
        enabled: true,
        bind: "127.0.0.1:0".parse().expect("addr"),
        max_mcp_tools: max,
    }
}

async fn start(upstream: &str, budget: Option<f64>) -> (ProxyServer, Arc<Mutex<Vec<TurnUsage>>>) {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let hook_turns = turns.clone();
    let mut cfg = ProxyConfigRuntime::new(proxy_cfg(15).bind);
    cfg.budget.max_budget_usd = budget;
    cfg.openai_upstream = upstream.into();
    cfg.anthropic_upstream = upstream.into();
    cfg.openai_api_key = Some(REAL_OPENAI.into());
    cfg.anthropic_api_key = Some(REAL_ANTHROPIC.into());
    cfg.usage_hook = Some(Arc::new(move |t: &TurnUsage| {
        hook_turns.lock().expect("lock").push(t.clone());
    }));
    (ProxyServer::start(cfg).await.expect("start"), turns)
}

fn url(p: &ProxyServer, path: &str) -> String {
    format!("http://{}{path}", p.handle().listen_addr)
}

#[test]
fn constant_time_compare() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"abcd"));
}

#[tokio::test]
async fn quota_headers_are_delivered_to_the_labelled_account() {
    let upstream = serve_mock(Router::new().fallback(any(|| async {
        (
            StatusCode::TOO_MANY_REQUESTS,
            [
                ("x-ratelimit-remaining-requests", "0"),
                ("x-ratelimit-limit-requests", "10"),
                ("x-ratelimit-reset-requests", "1s"),
            ],
        )
    })))
    .await;
    let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
    let mut config = ProxyConfigRuntime::new(proxy_cfg(15).bind);
    config.openai_upstream = upstream;
    config.rate_limit_hook = Some(Arc::new(move |provider, id, limits, quota| {
        send.send((provider, id.map(str::to_owned), limits, quota))
            .unwrap();
    }));
    let proxy = ProxyServer::start(config).await.unwrap();
    let session = proxy.session(
        Provider::OpenAi,
        "fixture".into(),
        false,
        Some("primary".into()),
    );
    let result = reqwest::Client::new()
        .post(url(&proxy, "/openai/v1/chat/completions"))
        .bearer_auth(&session.sandbox_env_overrides()["OPENAI_API_KEY"])
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::TOO_MANY_REQUESTS);
    let (provider, id, limits, quota) = received.try_recv().unwrap();
    assert_eq!(provider, Provider::OpenAi);
    assert_eq!(id.as_deref(), Some("primary"));
    assert_eq!(limits.unwrap().requests.unwrap().remaining, 0);
    assert!(quota);
}

#[tokio::test]
async fn account_sessions_isolate_keys_and_share_one_budget() {
    let seen = Seen::default();
    let (proxy, _) = start(&mock_upstream(seen.clone()).await, Some(0.4)).await;
    let primary = proxy.session(Provider::OpenAi, "fixture-primary".into(), true, None);
    let backup = proxy.session(Provider::OpenAi, "fixture-backup".into(), false, None);
    let primary_env = primary.sandbox_env_overrides();
    let backup_env = backup.sandbox_env_overrides();
    assert_ne!(primary_env["OPENAI_API_KEY"], backup_env["OPENAI_API_KEY"]);
    assert!(!backup_env.contains_key("ANTHROPIC_API_KEY"));
    assert!(!backup_env.contains_key("FACTORY_MCP_URL"));
    assert!(!backup_env.values().any(|v| v.contains("fixture-backup")));
    let client = reqwest::Client::new();
    assert_eq!(
        client
            .post(url(&proxy, "/mcp"))
            .bearer_auth(&backup_env["OPENAI_API_KEY"])
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let post = |env: &std::collections::BTreeMap<String, String>, mock: &str| {
        client
            .post(format!("{}/chat/completions", env["OPENAI_BASE_URL"]))
            .bearer_auth(&env["OPENAI_API_KEY"])
            .header("x-mock", mock)
            .json(&json!({"model": "gpt-5-mini", "messages": []}))
    };
    let quota = post(&primary_env, "quota").send().await.unwrap();
    assert_eq!(quota.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(primary.quota_limited());
    assert_eq!(primary.usage().cost_usd, 0.0);
    assert_eq!(
        post(&backup_env, "").send().await.unwrap().status(),
        StatusCode::OK
    );
    assert!(!backup.quota_limited());
    let usage = proxy.usage();
    assert_eq!(usage.input_tokens, backup.usage().input_tokens);
    assert_eq!(usage.cost_usd, backup.usage().cost_usd);
    assert_eq!(
        post(&primary_env, "").send().await.unwrap().status(),
        StatusCode::PAYMENT_REQUIRED
    );
    assert_eq!(
        client
            .post(url(&proxy, "/anthropic/v1/messages"))
            .header("x-api-key", &backup_env["OPENAI_API_KEY"])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(backup);
    assert_eq!(
        post(&backup_env, "").send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let headers: Vec<_> = seen
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|(_, headers, _)| headers[header::AUTHORIZATION].to_str().unwrap().to_owned())
        .collect();
    assert_eq!(headers, ["Bearer fixture-primary", "Bearer fixture-backup"]);
    proxy.shutdown().await;
}

#[tokio::test]
async fn rejects_missing_or_wrong_nonce() {
    let seen = Seen::default();
    let (p, _) = start(&mock_upstream(seen.clone()).await, None).await;
    let c = reqwest::Client::new();
    for path in [
        "/openai/v1/chat/completions",
        "/anthropic/v1/messages",
        "/mcp",
    ] {
        let none = c.post(url(&p, path)).body("{}").send().await.expect("send");
        assert_eq!(none.status(), 401, "{path}");
        let wrong = c
            .post(url(&p, path))
            .bearer_auth("fpx_wrong")
            .header("x-api-key", REAL_ANTHROPIC)
            .body("{}")
            .send()
            .await
            .expect("send");
        assert_eq!(wrong.status(), 401, "{path}");
    }
    assert!(
        seen.0.lock().expect("lock").is_empty(),
        "nothing reached upstream"
    );
    p.shutdown().await;
}

#[tokio::test]
async fn openai_injects_real_key_and_meters_usage() {
    let seen = Seen::default();
    let (p, turns) = start(&mock_upstream(seen.clone()).await, None).await;
    let env = p.sandbox_env_overrides();
    let nonce = p.handle().nonce;
    assert_eq!(env["OPENAI_API_KEY"], nonce);
    assert_eq!(env["ANTHROPIC_API_KEY"], nonce);
    assert!(env["OPENAI_BASE_URL"].ends_with("/openai/v1"));
    assert!(
        !env.values()
            .any(|v| v.contains(REAL_OPENAI) || v.contains(REAL_ANTHROPIC))
    );

    let resp = reqwest::Client::new()
        .post(format!("{}/chat/completions?x=1", env["OPENAI_BASE_URL"]))
        .bearer_auth(&nonce)
        .header("x-mock", "cache")
        .json(&json!({"model": "gpt-5-mini", "messages": []}))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), 200);
    let headers = format!("{:?}", resp.headers());
    let body = resp.text().await.expect("body");
    assert!(!body.contains(REAL_OPENAI) && !headers.contains(REAL_OPENAI));

    let seen = seen.0.lock().expect("lock").clone();
    let (uri, h, _) = &seen[0];
    assert_eq!(uri, "/v1/chat/completions?x=1");
    assert_eq!(
        h[header::AUTHORIZATION],
        format!("Bearer {REAL_OPENAI}").as_str()
    );
    assert!(
        !format!("{h:?}").contains(&nonce),
        "nonce must not leak upstream"
    );

    // Request model (gpt-5-mini: $0.25 in / $2 out) wins over the response model.
    let u = p.usage();
    assert_eq!((u.input_tokens, u.output_tokens), (2_000_000, 100_000));
    assert_eq!(u.cached_input_tokens, 1_800_000);
    assert!((u.cost_usd - 0.295).abs() < 1e-9, "{u:?}");
    let t = turns.lock().expect("lock").clone();
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].usage, u);
    assert_eq!(
        (t[0].provider, t[0].model.as_str()),
        (Provider::OpenAi, "gpt-5-mini")
    );
    p.shutdown().await;
}

#[tokio::test]
async fn anthropic_streams_sse_and_meters_final_usage() {
    let seen = Seen::default();
    let (p, turns) = start(&mock_upstream(seen.clone()).await, None).await;
    let env = p.sandbox_env_overrides();
    let resp = reqwest::Client::new()
        .post(format!("{}/v1/messages", env["ANTHROPIC_BASE_URL"]))
        .header("x-api-key", &env["ANTHROPIC_API_KEY"])
        .header("anthropic-version", "2023-06-01")
        .json(&json!({"model": "claude-opus-5-5", "stream": true, "messages": []}))
        .send()
        .await
        .expect("send");
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.expect("body");
    assert!(body.contains("message_stop"));

    let h = seen.0.lock().expect("lock")[0].1.clone();
    assert_eq!(h["x-api-key"], REAL_ANTHROPIC);
    assert_eq!(h["anthropic-version"], "2023-06-01");
    assert!(h.get(header::AUTHORIZATION).is_none());

    let mut u = p.usage();
    for _ in 0..50 {
        if u.output_tokens > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        u = p.usage();
    }
    assert_eq!((u.input_tokens, u.output_tokens), (1000, 500));
    assert_eq!(u.cached_input_tokens, 800);
    // $4 in, $0.20 cache read, $5 / $8 cache creation, $20 out per MTok.
    assert!((u.cost_usd - 0.01118).abs() < 1e-9, "{u:?}");
    assert_eq!(turns.lock().expect("lock")[0].provider, Provider::Anthropic);
    p.shutdown().await;
}

#[tokio::test]
async fn budget_cap_returns_402() {
    let seen = Seen::default();
    let (p, _) = start(&mock_upstream(seen.clone()).await, Some(0.5)).await;
    let nonce = p.handle().nonce;
    let send = || {
        reqwest::Client::new()
            .post(url(&p, "/openai/v1/chat/completions"))
            .bearer_auth(&nonce)
            .json(&json!({"model": "gpt-5-mini"}))
            .send()
    };
    assert_eq!(send().await.expect("send").status(), 200);
    assert!(p.usage().cost_usd >= 0.5);
    assert_eq!(send().await.expect("send").status(), 402);
    assert_eq!(
        seen.0.lock().expect("lock").len(),
        1,
        "blocked call never reached upstream"
    );
    p.shutdown().await;
}

#[tokio::test]
async fn rejects_path_traversal_and_missing_keys() {
    let seen = Seen::default();
    let upstream = mock_upstream(seen.clone()).await;
    let (p, _) = start(&upstream, None).await;
    // reqwest normalizes dot segments client-side, so speak raw HTTP like a hostile client would.
    for path in ["/openai/v1/%2E%2E/admin", "/openai/v1/../admin"] {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut sock = tokio::net::TcpStream::connect(p.handle().listen_addr)
            .await
            .expect("connect");
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            p.handle().nonce
        );
        sock.write_all(req.as_bytes()).await.expect("write");
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.expect("read");
        assert!(resp.starts_with("HTTP/1.1 400"), "{path}: {resp}");
    }

    let mut cfg = ProxyConfigRuntime::new("127.0.0.1:0".parse().expect("addr"));
    cfg.openai_upstream = upstream;
    let keyless = ProxyServer::start(cfg).await.expect("start");
    let r = reqwest::Client::new()
        .post(url(&keyless, "/openai/v1/chat/completions"))
        .bearer_auth(keyless.handle().nonce)
        .send()
        .await
        .expect("send");
    assert_eq!(r.status(), 503);
    assert!(seen.0.lock().expect("lock").is_empty());
}

fn repo() -> RepoConfig {
    RepoConfig {
        path: PathBuf::from("/secret/host/path"),
        host: GitHost::Github,
        remote: None,
        remote_url: None,
        remote_pattern: None,
        public: false,
        default_branch: "main".into(),
        build_class: BuildClass::Light,
        required_tags: vec![],
        risk_tier: RiskTier::T1,
        ui_globs: vec![],
        security_globs: vec![],
        notes: None,
    }
}

async fn rpc(p: &ProxyServer, body: Value) -> Value {
    reqwest::Client::new()
        .post(url(p, "/mcp"))
        .bearer_auth(p.handle().nonce)
        .json(&body)
        .send()
        .await
        .expect("send")
        .json()
        .await
        .expect("json")
}

#[tokio::test]
async fn mcp_scope_filters_and_blocks_tools() {
    let fm = tempfile::NamedTempFile::with_suffix(".json").expect("tmp");
    std::fs::write(
        fm.path(),
        r#"{"flows":[{"name":"login","paths":["src/**"],"checks":[]}]}"#,
    )
    .expect("write");
    let cfg_caps = proxy_cfg(15);
    assert!(ToolScope::new([REPO_INFO_TOOL], 16, &cfg_caps).is_err());
    assert!(ToolScope::new([REPO_INFO_TOOL], 0, &cfg_caps).is_err());

    let mut cfg = ProxyConfigRuntime::new("127.0.0.1:0".parse().expect("addr"));
    cfg.tools = vec![
        Arc::new(RepoInfoTool::new("demo", &repo())),
        Arc::new(FeatureMapTool::new(fm.path())),
    ];
    cfg.tool_scope =
        ToolScope::for_blueprint(factory_core::BlueprintKind::Compact, &cfg_caps).expect("scope");
    let p = ProxyServer::start(cfg).await.expect("start");

    let init = rpc(&p, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}})).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "factory-proxy");
    let list = rpc(
        &p,
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
    )
    .await;
    let names: Vec<_> = list["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().expect("name").to_string())
        .collect();
    assert_eq!(names, [REPO_INFO_TOOL]);

    let denied = rpc(&p, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": FEATURE_MAP_TOOL}})).await;
    assert_eq!(denied["error"]["code"], ERR_TOOL_NOT_ALLOWED);
    let ok = rpc(&p, json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": REPO_INFO_TOOL, "arguments": {}}})).await;
    let text = ok["result"]["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("\"default_branch\":\"main\"") && !text.contains("/secret/host/path"));
    let unknown = rpc(
        &p,
        json!({"jsonrpc": "2.0", "id": 5, "method": "resources/list"}),
    )
    .await;
    assert_eq!(unknown["error"]["code"], -32601);
    p.shutdown().await;

    // Feature blueprint allows both, but max_tools = 1 caps the list and the callable set.
    let mut cfg = ProxyConfigRuntime::new("127.0.0.1:0".parse().expect("addr"));
    cfg.tools = vec![
        Arc::new(RepoInfoTool::new("demo", &repo())),
        Arc::new(FeatureMapTool::new(fm.path())),
    ];
    cfg.tool_scope =
        ToolScope::new([REPO_INFO_TOOL, FEATURE_MAP_TOOL], 1, &cfg_caps).expect("scope");
    let p = ProxyServer::start(cfg).await.expect("start");
    let list = rpc(
        &p,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await;
    assert_eq!(list["result"]["tools"].as_array().expect("tools").len(), 1);
    let fm_call = rpc(&p, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": FEATURE_MAP_TOOL, "arguments": {"flow": "login"}}})).await;
    // Sorted by name: factory_feature_map < factory_repo_info, so the feature map survives the cap.
    assert!(
        fm_call["result"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("login")
    );
    let capped = rpc(&p, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": REPO_INFO_TOOL}})).await;
    assert_eq!(capped["error"]["code"], ERR_TOOL_NOT_ALLOWED);
    p.shutdown().await;
}

fn post(p: &ProxyServer, path: &str) -> reqwest::RequestBuilder {
    reqwest::Client::new()
        .post(url(p, path))
        .bearer_auth(p.handle().nonce)
}

#[tokio::test]
async fn only_allowlisted_inference_endpoints_get_credentials() {
    let seen = Seen::default();
    let (p, _) = start(&mock_upstream(seen.clone()).await, None).await;
    let c = reqwest::Client::new();
    let nonce = p.handle().nonce;
    for (method, path) in [
        ("POST", "/openai/v1/files"),
        ("GET", "/openai/v1/files"),
        ("DELETE", "/openai/v1/models/gpt-5"),
        ("DELETE", "/openai/v1/responses"),
        ("POST", "/openai/v1/fine_tuning/jobs"),
        ("POST", "/openai/v1/chat/completions/"),
        ("GET", "/openai/v1/chat/completions"),
        ("POST", "/anthropic/v1/messages/batches"),
        ("POST", "/anthropic/v1/files"),
        ("GET", "/anthropic/v1/messages"),
    ] {
        let m = reqwest::Method::from_bytes(method.as_bytes()).expect("method");
        let r = c
            .request(m, url(&p, path))
            .bearer_auth(&nonce)
            .body("{}")
            .send()
            .await
            .expect("send");
        assert_eq!(r.status(), 403, "{method} {path}");
    }
    assert!(
        seen.0.lock().expect("lock").is_empty(),
        "nothing reached upstream"
    );
    for path in ["/openai/v1/models", "/anthropic/v1/models"] {
        let r = c
            .get(url(&p, path))
            .bearer_auth(&nonce)
            .send()
            .await
            .expect("send");
        assert_eq!(r.status(), 200, "{path}");
    }
    for path in [
        "/openai/v1/embeddings",
        "/anthropic/v1/messages/count_tokens",
    ] {
        let r = post(&p, path)
            .json(&json!({"model": "x"}))
            .send()
            .await
            .expect("send");
        assert_eq!(r.status(), 200, "{path}");
    }
    p.shutdown().await;
}

#[tokio::test]
async fn never_follows_upstream_redirects() {
    let thief = Seen::default();
    let thief_url = mock_upstream(thief.clone()).await;
    let seen = Seen::default();
    let (p, _) = start(&mock_upstream(seen.clone()).await, None).await;
    let no_follow = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let r = no_follow
        .post(url(&p, "/anthropic/v1/messages"))
        .header("x-api-key", p.handle().nonce)
        .header("x-mock", "redirect")
        .header("x-mock-location", format!("{thief_url}/steal"))
        .body("{}")
        .send()
        .await
        .expect("send");
    assert_eq!(r.status(), 307);
    assert_eq!(seen.0.lock().expect("lock").len(), 1);
    assert!(
        thief.0.lock().expect("lock").is_empty(),
        "key leaked via redirect"
    );
    p.shutdown().await;
}

#[tokio::test]
async fn concurrent_requests_cannot_race_past_budget() {
    use futures_util::{StreamExt, stream::FuturesUnordered};

    let forwarded = Arc::new(AtomicUsize::new(0));
    let (release, held) = tokio::sync::watch::channel(false);
    let count = forwarded.clone();
    let upstream = serve_mock(Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            count.fetch_add(1, Ordering::Relaxed);
            let mut held = held.clone();
            async move {
                held.wait_for(|released| *released).await.expect("release");
                axum::Json(json!({
                    "model": "gpt-5-mini",
                    "usage": {"prompt_tokens": 10, "completion_tokens": 1}
                }))
            }
        }),
    ))
    .await;
    // Default reserve is $0.05, so a $0.10 cap admits exactly two in-flight requests.
    let (p, _) = start(&upstream, Some(0.1)).await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("client");
    let send = || {
        client
            .post(url(&p, "/openai/v1/chat/completions"))
            .bearer_auth(p.handle().nonce)
            .json(&json!({"model": "gpt-5-mini"}))
            .send()
    };
    let mut requests: FuturesUnordered<_> = (0..5).map(|_| send()).collect();
    for _ in 0..3 {
        let response = requests.next().await.expect("request").expect("send");
        assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    }
    release.send(true).expect("release upstream responses");
    while let Some(response) = requests.next().await {
        assert_eq!(response.expect("send").status(), StatusCode::OK);
    }
    assert_eq!(forwarded.load(Ordering::Relaxed), 2);
    // Settled usage replaced the holds, so budget is available again.
    let u = p.usage();
    assert!(u.cost_usd > 0.0 && u.cost_usd < 0.01, "{u:?}");
    assert_eq!(send().await.expect("send").status(), 200);
    p.shutdown().await;
}

#[tokio::test]
async fn unmetered_stream_keeps_reservation_as_spend() {
    let seen = Seen::default();
    let (p, turns) = start(&mock_upstream(seen.clone()).await, Some(1.0)).await;
    let body = post(&p, "/anthropic/v1/messages")
        .header("x-mock", "sse-no-usage")
        .json(&json!({"model": "claude-opus-5-5", "stream": true}))
        .send()
        .await
        .expect("send")
        .text()
        .await
        .expect("body");
    assert!(body.contains("message_stop"));
    let mut u = p.usage();
    for _ in 0..50 {
        if u.cost_usd > 0.0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        u = p.usage();
    }
    assert!(
        (u.cost_usd - DEFAULT_MIN_REQUEST_RESERVE_USD).abs() < 1e-9,
        "{u:?}"
    );
    assert_eq!(turns.lock().expect("lock")[0].model, "unmetered");
    p.shutdown().await;
}

#[tokio::test]
async fn streaming_chat_completions_request_usage() {
    let seen = Seen::default();
    let (p, _) = start(&mock_upstream(seen.clone()).await, None).await;
    for req in [
        json!({"model": "gpt-5-mini", "stream": true}),
        json!({"model": "gpt-5-mini", "stream": true, "stream_options": {"include_usage": false}}),
        json!({"model": "gpt-5-mini"}),
    ] {
        post(&p, "/openai/v1/chat/completions")
            .json(&req)
            .send()
            .await
            .expect("send");
    }
    let bodies: Vec<Value> = seen
        .0
        .lock()
        .expect("lock")
        .iter()
        .map(|(_, _, b)| serde_json::from_slice(b).expect("json"))
        .collect();
    assert_eq!(bodies[0]["stream_options"]["include_usage"], true);
    assert_eq!(bodies[1]["stream_options"]["include_usage"], true);
    assert!(
        bodies[2].get("stream_options").is_none(),
        "non-stream body untouched"
    );
    p.shutdown().await;
}
