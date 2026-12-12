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

const OPENAI_LEASE: &str = "fixture-openai-relay-lease";
const ANTHROPIC_LEASE: &str = "fixture-anthropic-relay-lease";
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

async fn start(budget: Option<f64>) -> (ProxyServer, Arc<Mutex<Vec<TurnUsage>>>) {
    let turns = Arc::new(Mutex::new(Vec::new()));
    let hook_turns = turns.clone();
    let mut cfg = ProxyConfigRuntime::new(proxy_cfg(15).bind);
    cfg.budget.max_budget_usd = budget;
    cfg.usage_hook = Some(Arc::new(move |t: &TurnUsage| {
        hook_turns.lock().expect("lock").push(t.clone());
    }));
    (ProxyServer::start(cfg).await.expect("start"), turns)
}

fn relay(proxy: &ProxyServer, provider: Provider, upstream: String) -> ProxySession {
    let (id, token) = match provider {
        Provider::OpenAi => ("coord:codex", OPENAI_LEASE),
        Provider::Anthropic => ("coord:claude", ANTHROPIC_LEASE),
    };
    proxy
        .open_session_with_upstream(provider, id.into(), token.into(), upstream, false)
        .unwrap()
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
    config.rate_limit_hook = Some(Arc::new(move |provider, id, limits, quota| {
        send.send((provider, id.map(str::to_owned), limits, quota))
            .unwrap();
    }));
    let proxy = ProxyServer::start(config).await.unwrap();
    let session = relay(&proxy, Provider::OpenAi, upstream);
    let result = reqwest::Client::new()
        .post(url(&proxy, "/openai/v1/chat/completions"))
        .bearer_auth(&session.sandbox_env_overrides()["OPENAI_API_KEY"])
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::TOO_MANY_REQUESTS);
    let (provider, id, limits, quota) = received.try_recv().unwrap();
    assert_eq!(provider, Provider::OpenAi);
    assert_eq!(id.as_deref(), Some("coord:codex"));
    assert_eq!(limits.unwrap().requests.unwrap().remaining, 0);
    assert!(quota);
}

#[tokio::test]
async fn account_sessions_isolate_keys_and_share_one_budget() {
    let seen = Seen::default();
    let (proxy, _) = start(Some(0.4)).await;
    let upstream = mock_upstream(seen.clone()).await;
    let primary = proxy
        .open_session_with_upstream(
            Provider::OpenAi,
            "coord:primary".into(),
            "fixture-primary".into(),
            upstream.clone(),
            true,
        )
        .unwrap();
    let backup = proxy
        .open_session_with_upstream(
            Provider::OpenAi,
            "coord:backup".into(),
            "fixture-backup".into(),
            upstream,
            false,
        )
        .unwrap();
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
        StatusCode::FORBIDDEN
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
    let (p, _) = start(None).await;
    let _session = relay(&p, Provider::OpenAi, mock_upstream(seen.clone()).await);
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
async fn openai_injects_lease_token_and_meters_usage() {
    let seen = Seen::default();
    let (p, turns) = start(None).await;
    let session = relay(&p, Provider::OpenAi, mock_upstream(seen.clone()).await);
    let env = session.sandbox_env_overrides();
    let nonce = env["FACTORY_PROXY_NONCE"].clone();
    assert_ne!(nonce, p.handle().nonce);
    assert_eq!(env["OPENAI_API_KEY"], nonce);
    assert!(!env.contains_key("ANTHROPIC_API_KEY"));
    assert!(env["OPENAI_BASE_URL"].ends_with("/openai/v1"));
    assert!(
        !env.values()
            .any(|v| v.contains(OPENAI_LEASE) || v.contains(ANTHROPIC_LEASE))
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
    assert!(!body.contains(OPENAI_LEASE) && !headers.contains(OPENAI_LEASE));

    let seen = seen.0.lock().expect("lock").clone();
    let (uri, h, _) = &seen[0];
    assert_eq!(uri, "/v1/chat/completions?x=1");
    assert_eq!(
        h[header::AUTHORIZATION],
        format!("Bearer {OPENAI_LEASE}").as_str()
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
    let (p, turns) = start(None).await;
    let session = relay(&p, Provider::Anthropic, mock_upstream(seen.clone()).await);
    let env = session.sandbox_env_overrides();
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
    assert_eq!(h["x-api-key"], ANTHROPIC_LEASE);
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
    let (p, _) = start(Some(0.5)).await;
    let session = relay(&p, Provider::OpenAi, mock_upstream(seen.clone()).await);
    let nonce = session.sandbox_env_overrides()["OPENAI_API_KEY"].clone();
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
async fn rejects_path_traversal_and_run_wide_nonce_for_inference() {
    let seen = Seen::default();
    let upstream = mock_upstream(seen.clone()).await;
    let (p, _) = start(None).await;
    let session = relay(&p, Provider::OpenAi, upstream);
    // reqwest normalizes dot segments client-side, so speak raw HTTP like a hostile client would.
    for path in ["/openai/v1/%2E%2E/admin", "/openai/v1/../admin"] {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut sock = tokio::net::TcpStream::connect(p.handle().listen_addr)
            .await
            .expect("connect");
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            session.sandbox_env_overrides()["OPENAI_API_KEY"]
        );
        sock.write_all(req.as_bytes()).await.expect("write");
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.expect("read");
        assert!(resp.starts_with("HTTP/1.1 400"), "{path}: {resp}");
    }

    let base_env = p.sandbox_env_overrides();
    assert_eq!(base_env.len(), 2);
    assert!(base_env.contains_key("FACTORY_MCP_URL"));
    assert_eq!(base_env["FACTORY_PROXY_NONCE"], p.handle().nonce);
    for path in ["/openai/v1/chat/completions", "/anthropic/v1/messages"] {
        let response = reqwest::Client::new()
            .post(url(&p, path))
            .bearer_auth(p.handle().nonce)
            .send()
            .await
            .expect("send");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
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

#[tokio::test]
async fn only_allowlisted_inference_endpoints_get_credentials() {
    let seen = Seen::default();
    let (p, _) = start(None).await;
    let upstream = mock_upstream(seen.clone()).await;
    let openai = relay(&p, Provider::OpenAi, upstream.clone());
    let anthropic = relay(&p, Provider::Anthropic, upstream);
    let c = reqwest::Client::new();
    let nonce = |path: &str| {
        let session = if path.starts_with("/openai/") {
            &openai
        } else {
            &anthropic
        };
        session.sandbox_env_overrides()["FACTORY_PROXY_NONCE"].clone()
    };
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
            .bearer_auth(nonce(path))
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
            .bearer_auth(nonce(path))
            .send()
            .await
            .expect("send");
        assert_eq!(r.status(), 200, "{path}");
    }
    for path in [
        "/openai/v1/embeddings",
        "/anthropic/v1/messages/count_tokens",
    ] {
        let r = c
            .post(url(&p, path))
            .bearer_auth(nonce(path))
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
    let (p, _) = start(None).await;
    let session = relay(&p, Provider::Anthropic, mock_upstream(seen.clone()).await);
    let no_follow = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let r = no_follow
        .post(url(&p, "/anthropic/v1/messages"))
        .header(
            "x-api-key",
            &session.sandbox_env_overrides()["ANTHROPIC_API_KEY"],
        )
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
    let (p, _) = start(Some(0.1)).await;
    let session = relay(&p, Provider::OpenAi, upstream);
    let env = session.sandbox_env_overrides();
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("client");
    let send = || {
        client
            .post(url(&p, "/openai/v1/chat/completions"))
            .bearer_auth(&env["OPENAI_API_KEY"])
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
    let (p, turns) = start(Some(1.0)).await;
    let session = relay(&p, Provider::Anthropic, mock_upstream(seen.clone()).await);
    let body = reqwest::Client::new()
        .post(url(&p, "/anthropic/v1/messages"))
        .header(
            "x-api-key",
            &session.sandbox_env_overrides()["ANTHROPIC_API_KEY"],
        )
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
    let (p, _) = start(None).await;
    let session = relay(&p, Provider::OpenAi, mock_upstream(seen.clone()).await);
    let env = session.sandbox_env_overrides();
    for req in [
        json!({"model": "gpt-5-mini", "stream": true}),
        json!({"model": "gpt-5-mini", "stream": true, "stream_options": {"include_usage": false}}),
        json!({"model": "gpt-5-mini"}),
    ] {
        reqwest::Client::new()
            .post(url(&p, "/openai/v1/chat/completions"))
            .bearer_auth(&env["OPENAI_API_KEY"])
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

#[test]
fn validate_upstream_url_enforces_scheme_host_and_no_credentials() {
    for valid in [
        "http://127.0.0.1:8080",
        "http://127.0.0.1:8080/api/v1/relay/codex/",
        "http://localhost:9000/relay",
        "http://[::1]:8080/relay",
        "https://coordinator.example.com/api/v1/relay/claude",
    ] {
        let normalized = validate_upstream_url(valid).expect(valid);
        assert!(!normalized.ends_with('/'), "{normalized}");
    }
    for invalid in [
        "",
        "   ",
        "http://example.com/relay",
        "http://192.168.1.5:8080/relay",
        "http://localhost.evil.com/relay",
        "http://127.0.0.1.evil.com/relay",
        "http://127.0.0.2:8080/relay",
        "https://user:pass@example.com/relay",
        "https://user@example.com/relay",
        "https://@example.com/relay",
        "http://user:pass@127.0.0.1:8080/relay",
        "ftp://127.0.0.1:8080/relay",
        "file:///etc/passwd",
        "https://example.com/relay?key=secret",
        "https://example.com/relay#frag",
        "https://example.com/relay\nX-Inject: 1",
    ] {
        assert!(
            matches!(
                validate_upstream_url(invalid),
                Err(ProxyError::InvalidUpstream(_))
            ),
            "expected InvalidUpstream for {invalid:?}"
        );
    }
}

#[tokio::test]
async fn open_session_with_upstream_routes_to_mock_relay_with_lease_token_and_budget() {
    let relay_seen = Seen::default();
    let relay_base = format!(
        "{}/api/v1/relay/codex",
        mock_upstream(relay_seen.clone()).await
    );
    let (proxy, _) = start(Some(0.5)).await;

    // Invalid relay targets and grants fail closed.
    assert!(matches!(
        proxy.open_session_with_upstream(
            Provider::OpenAi,
            "coord:bad".into(),
            "fpl_unused".into(),
            "http://evil.example.com/relay".into(),
            false,
        ),
        Err(ProxyError::InvalidUpstream(_))
    ));

    for (id, token) in [
        ("default", "fixture"),
        ("coord:", "fixture"),
        ("coord:team", ""),
        ("coord:team", "invalid\nheader"),
    ] {
        assert!(matches!(
            proxy.open_session_with_upstream(
                Provider::OpenAi,
                id.into(),
                token.into(),
                relay_base.clone(),
                false,
            ),
            Err(ProxyError::InvalidGrant)
        ));
    }
    let lease_token = "fpl_11111111-2222-3333-4444-555555555555";
    let session = proxy
        .open_session_with_upstream(
            Provider::OpenAi,
            "coord:acct-1".into(),
            lease_token.into(),
            format!("{relay_base}/"),
            false,
        )
        .expect("valid relay session");

    let env = session.sandbox_env_overrides();
    assert!(!env.contains_key("FACTORY_MCP_URL"));
    assert!(
        !env.values()
            .any(|v| v.contains(lease_token) || v.contains("/api/v1/relay")),
        "sandbox env must never expose lease token or relay URL"
    );

    let client = reqwest::Client::new();
    // Non-allowlisted endpoint is still blocked before hitting the relay.
    let blocked = client
        .post(url(&proxy, "/openai/v1/files"))
        .bearer_auth(&env["OPENAI_API_KEY"])
        .body("{}")
        .send()
        .await
        .expect("send");
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    assert!(relay_seen.0.lock().expect("lock").is_empty());

    // Allowed inference request goes to `{relay_base}/v1/chat/completions?foo=1` with lease token.
    let ok = client
        .post(format!("{}/chat/completions?foo=1", env["OPENAI_BASE_URL"]))
        .bearer_auth(&env["OPENAI_API_KEY"])
        .json(&json!({"model": "gpt-5-mini", "messages": []}))
        .send()
        .await
        .expect("send");
    assert_eq!(ok.status(), StatusCode::OK);

    let recorded = relay_seen.0.lock().expect("lock").clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].0,
        "/api/v1/relay/codex/v1/chat/completions?foo=1"
    );
    assert_eq!(
        recorded[0].1[header::AUTHORIZATION],
        format!("Bearer {lease_token}").as_str()
    );
    assert!(
        !format!("{:?}", recorded[0].1).contains(&env["OPENAI_API_KEY"]),
        "sandbox nonce must not leak to relay"
    );

    // Budget metering still enforces the $0.50 cap on the scoped session.
    assert!(session.usage().cost_usd >= 0.5);
    let over_budget = client
        .post(format!("{}/chat/completions", env["OPENAI_BASE_URL"]))
        .bearer_auth(&env["OPENAI_API_KEY"])
        .json(&json!({"model": "gpt-5-mini", "messages": []}))
        .send()
        .await
        .expect("send");
    assert_eq!(over_budget.status(), StatusCode::PAYMENT_REQUIRED);
    assert_eq!(relay_seen.0.lock().expect("lock").len(), 1);

    // Anthropic session injects x-api-key lease token as well.
    let claude_seen = Seen::default();
    let claude_relay = format!(
        "{}/api/v1/relay/claude",
        mock_upstream(claude_seen.clone()).await
    );
    let (claude_proxy, _) = start(None).await;
    let claude_session = claude_proxy
        .open_session_with_upstream(
            Provider::Anthropic,
            "coord:claude-1".into(),
            lease_token.into(),
            claude_relay,
            true,
        )
        .expect("valid claude relay session");
    let claude_env = claude_session.sandbox_env_overrides();
    let claude_resp = client
        .post(format!("{}/v1/messages", claude_env["ANTHROPIC_BASE_URL"]))
        .header("x-api-key", &claude_env["ANTHROPIC_API_KEY"])
        .header("anthropic-version", "2023-06-01")
        .json(&json!({"model": "claude-opus-5-5", "messages": []}))
        .send()
        .await
        .expect("send");
    assert_eq!(claude_resp.status(), StatusCode::OK);
    let claude_recorded = claude_seen.0.lock().expect("lock").clone();
    assert_eq!(claude_recorded.len(), 1);
    assert_eq!(claude_recorded[0].0, "/api/v1/relay/claude/v1/messages");
    assert_eq!(claude_recorded[0].1["x-api-key"], lease_token);

    claude_proxy.shutdown().await;
    proxy.shutdown().await;
}

#[tokio::test]
async fn relay_provider_request_enforces_allowlist_strips_auth_blocks_redirects_and_streams_sse() {
    use factory_core::AgentCli;

    let seen = Seen::default();
    let thief = Seen::default();
    let thief_url = mock_upstream(thief.clone()).await;

    // Mock upstream that echoes headers/cookies check, sets ratelimit + set-cookie, and streams SSE
    // incrementally using a channel to verify non-buffering streaming.
    let (chunk_tx, chunk_rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let chunk_rx = Arc::new(tokio::sync::Mutex::new(Some(chunk_rx)));
    let seen_for_app = seen.clone();
    let upstream_url = serve_mock(Router::new().fallback(any(
        move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let seen = seen_for_app.clone();
            let chunk_rx = chunk_rx.clone();
            let thief_url = thief_url.clone();
            async move {
                seen.0
                    .lock()
                    .expect("lock")
                    .push((uri.to_string(), headers.clone(), body));
                let mode = headers
                    .get("x-test-mode")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                if mode == "redirect" {
                    return (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, format!("{thief_url}/steal"))],
                    )
                        .into_response();
                }
                if mode == "sse-stream" {
                    let rx = chunk_rx
                        .lock()
                        .await
                        .take()
                        .expect("single stream test consumer");
                    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                        let item = rx.recv().await?;
                        Some((item, rx))
                    });
                    return (
                        StatusCode::OK,
                        [
                            (header::CONTENT_TYPE.as_str(), "text/event-stream"),
                            ("x-ratelimit-remaining-requests", "42"),
                            ("anthropic-ratelimit-tokens-remaining", "9000"),
                            ("retry-after", "3"),
                            ("set-cookie", "session=secret-cookie"),
                        ],
                        axum::body::Body::from_stream(stream),
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE.as_str(), "application/json"),
                        ("x-ratelimit-remaining-requests", "9"),
                        ("retry-after", "2"),
                        ("set-cookie", "leak=nope"),
                    ],
                    r#"{"ok":true}"#,
                )
                    .into_response()
            }
        },
    )))
    .await;

    let client = build_relay_client().expect("relay client");

    // Verify Debug redacts api_key.
    let target_codex = RelayTarget {
        provider: AgentCli::Codex,
        api_key: REAL_OPENAI.into(),
        custom_base_url: Some(upstream_url.clone()),
    };
    let debug = format!("{target_codex:?}");
    assert!(debug.contains("[REDACTED]") && !debug.contains(REAL_OPENAI));

    // 1. Disallowed endpoints and path traversals are rejected before reaching upstream.
    for (provider, method, path, expected) in [
        (
            AgentCli::Codex,
            axum::http::Method::POST,
            "v1/files",
            StatusCode::FORBIDDEN,
        ),
        (
            AgentCli::Codex,
            axum::http::Method::DELETE,
            "v1/responses",
            StatusCode::FORBIDDEN,
        ),
        (
            AgentCli::Claude,
            axum::http::Method::POST,
            "v1/messages/batches",
            StatusCode::FORBIDDEN,
        ),
        (
            AgentCli::Antigravity,
            axum::http::Method::POST,
            "v1beta/files",
            StatusCode::FORBIDDEN,
        ),
        (
            AgentCli::Antigravity,
            axum::http::Method::DELETE,
            "v1beta/models/gemini-2.5-pro",
            StatusCode::FORBIDDEN,
        ),
        (
            AgentCli::Antigravity,
            axum::http::Method::POST,
            "v1beta/models/gemini-2.5-pro/permissions:create",
            StatusCode::FORBIDDEN,
        ),
        (
            AgentCli::Codex,
            axum::http::Method::GET,
            "v1/../admin",
            StatusCode::BAD_REQUEST,
        ),
        (
            AgentCli::Antigravity,
            axum::http::Method::GET,
            "v1beta/models/%2e%2e/files",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let t = RelayTarget {
            provider,
            api_key: REAL_OPENAI.into(),
            custom_base_url: Some(upstream_url.clone()),
        };
        let resp = relay_provider_request(
            &client,
            &t,
            method,
            path,
            None,
            &HeaderMap::new(),
            Bytes::new(),
        )
        .await;
        assert_eq!(resp.status(), expected, "{provider:?} {path}");
    }
    assert!(
        seen.0.lock().expect("lock").is_empty(),
        "rejected requests must never reach upstream"
    );

    // 2. Auth/cookie/host/connection-nominated hop headers are stripped and real key injected.
    let mut dirty = HeaderMap::new();
    dirty.insert(
        header::AUTHORIZATION,
        "Bearer fpl_worker_lease".parse().unwrap(),
    );
    dirty.insert("x-api-key", "fpl_worker_lease".parse().unwrap());
    dirty.insert("x-goog-api-key", "fpl_worker_lease".parse().unwrap());
    dirty.insert(header::COOKIE, "sid=bad".parse().unwrap());
    dirty.insert(header::HOST, "evil.host".parse().unwrap());
    dirty.insert(header::CONNECTION, "x-hop-secret".parse().unwrap());
    dirty.insert("x-hop-secret", "drop-me".parse().unwrap());
    dirty.insert("x-custom-ok", "keep-me".parse().unwrap());

    for (provider, api_key, method, path, query, expected_hdr, expected_val) in [
        (
            AgentCli::Codex,
            REAL_OPENAI,
            axum::http::Method::POST,
            "v1/responses",
            Some("a=1"),
            header::AUTHORIZATION.as_str(),
            format!("Bearer {REAL_OPENAI}"),
        ),
        (
            AgentCli::Claude,
            REAL_ANTHROPIC,
            axum::http::Method::POST,
            "v1/messages",
            None,
            "x-api-key",
            REAL_ANTHROPIC.to_owned(),
        ),
        (
            AgentCli::Antigravity,
            "AIza-real-gemini-key",
            axum::http::Method::POST,
            "v1beta/models/gemini-2.5-pro:generateContent",
            Some("alt=sse"),
            "x-goog-api-key",
            "AIza-real-gemini-key".to_owned(),
        ),
    ] {
        let t = RelayTarget {
            provider,
            api_key: api_key.into(),
            custom_base_url: Some(upstream_url.clone()),
        };
        let resp = relay_provider_request(
            &client,
            &t,
            method,
            path,
            query,
            &dirty,
            Bytes::from_static(b"{}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{provider:?}");
        assert_eq!(resp.headers()["x-ratelimit-remaining-requests"], "9");
        assert_eq!(resp.headers()["retry-after"], "2");
        assert!(resp.headers().get("set-cookie").is_none());

        let last = seen.0.lock().expect("lock").last().cloned().expect("seen");
        assert_eq!(last.1[expected_hdr], expected_val.as_str());
        assert_eq!(last.1["x-custom-ok"], "keep-me");
        assert!(last.1.get(header::COOKIE).is_none());
        assert!(last.1.get("x-hop-secret").is_none());
        assert!(
            !format!("{:?}", last.1).contains("fpl_worker_lease"),
            "incoming worker lease token must never leak upstream"
        );
        if provider == AgentCli::Claude {
            assert_eq!(last.1["anthropic-version"], DEFAULT_ANTHROPIC_VERSION);
        }
    }

    // 3. Upstream redirects are never followed.
    let mut redir_headers = HeaderMap::new();
    redir_headers.insert("x-test-mode", "redirect".parse().unwrap());
    let redir_resp = relay_provider_request(
        &client,
        &target_codex,
        axum::http::Method::POST,
        "v1/chat/completions",
        None,
        &redir_headers,
        Bytes::from_static(b"{}"),
    )
    .await;
    assert_eq!(redir_resp.status(), StatusCode::TEMPORARY_REDIRECT);
    assert!(
        thief.0.lock().expect("lock").is_empty(),
        "real key leaked via redirect"
    );

    // 4. SSE responses stream incrementally without waiting for stream completion.
    let mut sse_headers = HeaderMap::new();
    sse_headers.insert("x-test-mode", "sse-stream".parse().unwrap());
    chunk_tx
        .send(Ok(Bytes::from_static(b"data: {\"chunk\":1}\n\n")))
        .await
        .expect("send chunk 1");
    let sse_resp = relay_provider_request(
        &client,
        &target_codex,
        axum::http::Method::POST,
        "v1/responses",
        None,
        &sse_headers,
        Bytes::from_static(b"{}"),
    )
    .await;
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(
        sse_resp.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    assert_eq!(sse_resp.headers()["x-ratelimit-remaining-requests"], "42");
    assert_eq!(
        sse_resp.headers()["anthropic-ratelimit-tokens-remaining"],
        "9000"
    );
    assert_eq!(sse_resp.headers()["retry-after"], "3");
    assert!(sse_resp.headers().get("set-cookie").is_none());

    let mut data_stream = sse_resp.into_body().into_data_stream();
    use futures_util::StreamExt;
    let first = tokio::time::timeout(Duration::from_secs(2), data_stream.next())
        .await
        .expect("chunk 1 arrived without buffering entire stream")
        .expect("some")
        .expect("ok");
    assert_eq!(first, Bytes::from_static(b"data: {\"chunk\":1}\n\n"));

    chunk_tx
        .send(Ok(Bytes::from_static(b"data: [DONE]\n\n")))
        .await
        .expect("send chunk 2");
    drop(chunk_tx);
    let second = tokio::time::timeout(Duration::from_secs(2), data_stream.next())
        .await
        .expect("chunk 2")
        .expect("some")
        .expect("ok");
    assert_eq!(second, Bytes::from_static(b"data: [DONE]\n\n"));
}

#[tokio::test]
async fn validate_provider_api_key_checks_all_providers_and_redacts_secrets_on_error() {
    use factory_core::AgentCli;

    let thief = Seen::default();
    let thief_url = mock_upstream(thief.clone()).await;
    let seen = Seen::default();
    let seen_for_app = seen.clone();
    let mock_url = serve_mock(
        Router::new().fallback(any(move |uri: Uri, headers: HeaderMap| {
            let seen = seen_for_app.clone();
            let thief_url = thief_url.clone();
            async move {
                seen.0
                    .lock()
                    .expect("lock")
                    .push((uri.to_string(), headers.clone(), Bytes::new()));
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                let x_api = headers
                    .get("x-api-key")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                let goog = headers
                    .get("x-goog-api-key")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                if auth.contains("redirect") {
                    return (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, format!("{thief_url}/steal"))],
                    )
                        .into_response();
                }
                if auth == format!("Bearer {REAL_OPENAI}") && uri.path() == "/v1/models" {
                    return (StatusCode::OK, axum::Json(json!({"data": []}))).into_response();
                }
                if x_api == REAL_ANTHROPIC
                    && headers
                        .get("anthropic-version")
                        .and_then(|v| v.to_str().ok())
                        == Some(DEFAULT_ANTHROPIC_VERSION)
                    && uri.path() == "/v1/models"
                {
                    return (StatusCode::OK, axum::Json(json!({"data": []}))).into_response();
                }
                if goog == "AIza-valid-gemini" && uri.path() == "/v1beta/models" {
                    return (StatusCode::OK, axum::Json(json!({"models": []}))).into_response();
                }
                // Deliberately echo the provided secret back in the upstream error body to verify
                // redaction.
                let echoed = if !auth.is_empty() {
                    auth.trim_start_matches("Bearer ")
                } else if !x_api.is_empty() {
                    x_api
                } else {
                    goog
                };
                (
                    StatusCode::UNAUTHORIZED,
                    axum::Json(json!({
                        "error": {"message": format!("invalid api key: {echoed}")}
                    })),
                )
                    .into_response()
            }
        })),
    )
    .await;

    let client = build_relay_client().expect("relay client");

    assert_eq!(
        validate_provider_api_key(&client, AgentCli::Codex, REAL_OPENAI, Some(&mock_url))
            .await
            .expect("openai ok"),
        Some("Valid OpenAI API key".into())
    );
    assert_eq!(
        validate_provider_api_key(&client, AgentCli::Claude, REAL_ANTHROPIC, Some(&mock_url))
            .await
            .expect("anthropic ok"),
        Some("Valid Anthropic API key".into())
    );
    assert_eq!(
        validate_provider_api_key(
            &client,
            AgentCli::Antigravity,
            "AIza-valid-gemini",
            Some(&mock_url)
        )
        .await
        .expect("gemini ok"),
        Some("Valid Gemini API key".into())
    );

    // 401 error never contains the raw secret even when echoed by upstream.
    let bad_secret = "sk-secret-must-never-appear-in-error";
    let err = validate_provider_api_key(&client, AgentCli::Codex, bad_secret, Some(&mock_url))
        .await
        .expect_err("expected 401");
    assert!(err.contains("401"), "{err}");
    assert!(err.contains("[REDACTED]"), "{err}");
    assert!(!err.contains(bad_secret), "raw secret leaked: {err}");

    // Redirects are refused and never followed.
    let redir_secret = "sk-redirect-secret";
    let redir_err =
        validate_provider_api_key(&client, AgentCli::Codex, redir_secret, Some(&mock_url))
            .await
            .expect_err("expected redirect error");
    assert!(redir_err.contains("307"), "{redir_err}");
    assert!(!redir_err.contains(redir_secret));
    assert!(thief.0.lock().expect("lock").is_empty());

    // Empty key and invalid custom base URL fail cleanly before any request.
    let before = seen.0.lock().expect("lock").len();
    assert!(
        validate_provider_api_key(&client, AgentCli::Codex, "   ", Some(&mock_url))
            .await
            .is_err()
    );
    assert!(
        validate_provider_api_key(
            &client,
            AgentCli::Codex,
            REAL_OPENAI,
            Some("http://evil.example.com")
        )
        .await
        .is_err()
    );
    assert_eq!(seen.0.lock().expect("lock").len(), before);
}
