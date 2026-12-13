//! Worker-side delegated CLI OAuth login runner.
//!
//! When a Coordinator runs in a minimal container without provider CLIs (`claude`, `agy`),
//! connected remote workers that have those CLIs installed can claim pending auth jobs,
//! run the interactive CLI login inside an ephemeral `0o700` tempdir, relay the live
//! sign-in URL and user-pasted code/URL with the Coordinator, upload the extracted OAuth
//! credentials once, and immediately wipe the tempdir.

use crate::upgrade::endpoint;
use factory_core::{
    AgentCli, WorkerAuthJobClaimRequest, WorkerAuthJobClaimResponse, WorkerAuthJobCodeResponse,
    WorkerAuthJobResultRequest, WorkerAuthJobUrlRequest,
};
use reqwest::{Client, StatusCode, Url};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const CLI_LOGIN_URL_TIMEOUT: Duration = Duration::from_secs(15);
const CLI_LOGIN_CODE_POLL_INTERVAL: Duration = Duration::from_secs(1);
const CLI_LOGIN_TTL: Duration = Duration::from_secs(15 * 60);
const CLI_LOGIN_COMPLETE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CLI_CREDENTIAL_BYTES: u64 = 256 * 1024;
const MAX_CLI_STDERR_BYTES: usize = 4_096;
const MAX_CODE_LEN: usize = 8_192;

pub(crate) const AUTH_JOB_POLL_INTERVAL: Duration = Duration::from_secs(2);
pub(crate) const MAX_CONCURRENT_AUTH_JOBS: usize = 2;

/// Detect CLI-backed OAuth providers installed on this worker host.
pub(crate) fn detect_cli_auth_providers() -> Vec<AgentCli> {
    let mut providers = Vec::new();
    if factory_sandbox::find_on_path("claude").is_some() {
        providers.push(AgentCli::Claude);
    }
    if factory_sandbox::find_on_path("agy").is_some() {
        providers.push(AgentCli::Antigravity);
    }
    providers
}

pub(crate) enum AuthJobClaimOutcome {
    Claimed(WorkerAuthJobClaimResponse),
    NoneAvailable,
    Unsupported,
    Error(String),
}

pub(crate) async fn claim_auth_job(
    client: &Client,
    base: &Url,
    token: Option<&str>,
    worker_id: &str,
    available_clis: &[AgentCli],
) -> AuthJobClaimOutcome {
    let url = match endpoint(base, &["worker", "auth-jobs", "claim"]) {
        Ok(url) => url,
        Err(err) => return AuthJobClaimOutcome::Error(err.to_string()),
    };
    let req = authenticate(
        client.post(url).json(&WorkerAuthJobClaimRequest {
            worker_id: worker_id.to_owned(),
            available_clis: available_clis.to_vec(),
        }),
        token,
    );
    match req.send().await {
        Ok(resp) => match resp.status() {
            StatusCode::NO_CONTENT => AuthJobClaimOutcome::NoneAvailable,
            StatusCode::NOT_FOUND => AuthJobClaimOutcome::Unsupported,
            StatusCode::OK => match resp.json::<WorkerAuthJobClaimResponse>().await {
                Ok(job) => AuthJobClaimOutcome::Claimed(job),
                Err(err) => AuthJobClaimOutcome::Error(err.without_url().to_string()),
            },
            status => AuthJobClaimOutcome::Error(format!("HTTP {}", status.as_u16())),
        },
        Err(err) => AuthJobClaimOutcome::Error(err.without_url().to_string()),
    }
}

/// Execute a Coordinator-delegated CLI OAuth login job in an isolated `0o700` tempdir.
pub(crate) async fn run_delegated_cli_auth_job(
    client: Client,
    base_url: String,
    token: Option<String>,
    worker_id: String,
    job: WorkerAuthJobClaimResponse,
    bin_override: Option<PathBuf>,
) {
    run_delegated_cli_auth_job_with_timeouts(
        client,
        base_url,
        token,
        worker_id,
        job,
        bin_override,
        CLI_LOGIN_CODE_POLL_INTERVAL,
        CLI_LOGIN_TTL,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn run_delegated_cli_auth_job_with_timeouts(
    client: Client,
    base_url: String,
    token: Option<String>,
    worker_id: String,
    job: WorkerAuthJobClaimResponse,
    bin_override: Option<PathBuf>,
    poll_interval: Duration,
    code_ttl: Duration,
) {
    let Ok(base) = Url::parse(&base_url) else {
        tracing::warn!(flow_id = %job.flow_id, "invalid coordinator URL for delegated CLI auth job");
        return;
    };
    if !valid_flow_id(&job.flow_id) {
        tracing::warn!("invalid flow_id in delegated CLI auth job");
        return;
    }
    if !matches!(job.provider, AgentCli::Claude | AgentCli::Antigravity) {
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            "delegated CLI auth is only supported for Claude and Antigravity",
        )
        .await;
        return;
    }

    let temp_dir = match tempfile::Builder::new().prefix("factory-wauth-").tempdir() {
        Ok(dir) => dir,
        Err(_) => {
            post_failure(
                &client,
                &base,
                token.as_deref(),
                &worker_id,
                &job.flow_id,
                "failed to create private temporary directory for CLI sign-in",
            )
            .await;
            return;
        }
    };
    if let Err(err) = set_dir_mode_0700(temp_dir.path()) {
        drop(temp_dir);
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            &err,
        )
        .await;
        return;
    }

    let allow_loopback = bin_override.is_some();
    let binary = bin_override.unwrap_or_else(|| PathBuf::from(job.provider.binary()));

    let mut cmd = tokio::process::Command::new(&binary);
    factory_core::configure_provider_login(cmd.as_std_mut(), job.provider, temp_dir.path());
    cmd.current_dir(temp_dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    match job.provider {
        AgentCli::Claude => {
            cmd.args(["auth", "login", "--claudeai"]);
        }
        AgentCli::Antigravity => {
            cmd.args([
                "acp",
                "--gemini-dir",
                &temp_dir.path().to_string_lossy(),
                "--app-data-dir",
                "antigravity-acp",
                "--login",
            ])
            .env("GEMINI_HOME", temp_dir.path())
            .env("AGY_ACP_FORCE_FILE_STORAGE", "1")
            .env("SSH_CONNECTION", "127.0.0.1 1 127.0.0.1 22");
        }
        AgentCli::Codex => return,
    }

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let msg = if err.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "provider CLI '{}' not found on worker",
                    job.provider.binary()
                )
            } else {
                format!("failed to start {} CLI sign-in", job.provider.binary())
            };
            drop(temp_dir);
            post_failure(
                &client,
                &base,
                token.as_deref(),
                &worker_id,
                &job.flow_id,
                &msg,
            )
            .await;
            return;
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        drop(temp_dir);
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            "provider CLI stdin pipe unavailable",
        )
        .await;
        return;
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        drop(temp_dir);
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            "provider CLI stdout pipe unavailable",
        )
        .await;
        return;
    };
    let stderr_tail: Arc<StdMutex<String>> = Arc::new(StdMutex::new(String::new()));
    let stderr_notify = Arc::new(tokio::sync::Notify::new());
    if let Some(mut err_pipe) = child.stderr.take() {
        let stderr_buf = stderr_tail.clone();
        let notify = stderr_notify.clone();
        tokio::spawn(async move {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = err_pipe.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&chunk[..n]);
                if let Ok(mut guard) = stderr_buf.lock() {
                    guard.push_str(&text);
                    if guard.len() > MAX_CLI_STDERR_BYTES {
                        let excess = guard.len() - MAX_CLI_STDERR_BYTES;
                        let cut = guard
                            .char_indices()
                            .find(|(idx, _)| *idx >= excess)
                            .map_or(guard.len(), |(idx, _)| idx);
                        guard.drain(..cut);
                    }
                }
                notify.notify_waiters();
            }
        });
    }

    let mut lines = BufReader::new(stdout).lines();
    let found_url = tokio::time::timeout(CLI_LOGIN_URL_TIMEOUT, async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(url) = extract_sign_in_url_from_line(job.provider, &line, allow_loopback) {
                return Some(url);
            }
        }
        None
    })
    .await
    .ok()
    .flatten();

    let Some(auth_url) = found_url else {
        let _ = child.kill().await;
        drop(temp_dir);
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            &format!(
                "{} CLI stopped before printing an OAuth sign-in URL",
                provider_display_name(job.provider)
            ),
        )
        .await;
        return;
    };

    // Keep draining stdout in the background so the CLI never blocks on a full pipe.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });

    let captured_client_id = extract_callback_client_id(&auth_url);
    match post_auth_url(
        &client,
        &base,
        token.as_deref(),
        &worker_id,
        &job.flow_id,
        auth_url,
        captured_client_id.clone(),
    )
    .await
    {
        UrlPostOutcome::Accepted => {}
        UrlPostOutcome::Cancelled => {
            let _ = child.kill().await;
            drop(temp_dir);
            return;
        }
        UrlPostOutcome::Failed(err) => {
            let _ = child.kill().await;
            drop(temp_dir);
            post_failure(
                &client,
                &base,
                token.as_deref(),
                &worker_id,
                &job.flow_id,
                &err,
            )
            .await;
            return;
        }
    }

    let deadline = tokio::time::Instant::now() + code_ttl;
    let code_or_url = loop {
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill().await;
            drop(temp_dir);
            return;
        }
        match poll_auth_code(&client, &base, token.as_deref(), &worker_id, &job.flow_id).await {
            CodePollOutcome::Ready(code) => break code,
            CodePollOutcome::Cancelled => {
                let _ = child.kill().await;
                drop(temp_dir);
                return;
            }
            CodePollOutcome::Waiting => {}
            CodePollOutcome::TransientError(err) => {
                tracing::debug!(
                    flow_id = %job.flow_id,
                    error = %err,
                    "transient error polling delegated auth code"
                );
            }
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            let _ = child.kill().await;
            drop(temp_dir);
            return;
        }
        tokio::time::sleep(poll_interval.min(remaining)).await;
    };

    let trimmed = code_or_url.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CODE_LEN || trimmed.chars().any(char::is_control) {
        let _ = child.kill().await;
        drop(temp_dir);
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            "invalid authorization code or callback URL",
        )
        .await;
        return;
    }

    let input_line = format!("{trimmed}\n");
    if stdin.write_all(input_line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
        let _ = child.kill().await;
        if job.provider == AgentCli::Claude {
            cleanup_claude_keychain(temp_dir.path());
        }
        drop(temp_dir);
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            "sign-in session ended before the code could be delivered",
        )
        .await;
        return;
    }
    // Keep stdin open until the CLI exits (matches T3 Code Nightly ClaudeAuth.ts;
    // closing stdin early can cause interactive CLI prompts to abort mid-exchange).
    let wait_outcome = wait_for_cli_completion(
        job.provider,
        &mut child,
        &stderr_tail,
        &stderr_notify,
        CLI_LOGIN_COMPLETE_TIMEOUT,
    )
    .await;
    drop(stdin);

    let status = match wait_outcome {
        CliWaitOutcome::Exited(status) => status,
        CliWaitOutcome::IncompleteClaudeCode => {
            let _ = child.kill().await;
            cleanup_claude_keychain(temp_dir.path());
            drop(temp_dir);
            post_failure(
                &client,
                &base,
                token.as_deref(),
                &worker_id,
                &job.flow_id,
                "Paste the full Claude code including the '#' character in the middle, then start sign-in again",
            )
            .await;
            return;
        }
        CliWaitOutcome::WaitError => {
            let _ = child.kill().await;
            if job.provider == AgentCli::Claude {
                cleanup_claude_keychain(temp_dir.path());
            }
            drop(temp_dir);
            post_failure(
                &client,
                &base,
                token.as_deref(),
                &worker_id,
                &job.flow_id,
                "sign-in process failed unexpectedly",
            )
            .await;
            return;
        }
        CliWaitOutcome::TimedOut => {
            let _ = child.kill().await;
            if job.provider == AgentCli::Claude {
                cleanup_claude_keychain(temp_dir.path());
            }
            drop(temp_dir);
            post_failure(
                &client,
                &base,
                token.as_deref(),
                &worker_id,
                &job.flow_id,
                "timed out waiting for provider CLI to finish sign-in",
            )
            .await;
            return;
        }
    };

    if !status.success() {
        let stderr_hint = summarize_cli_stderr(&stderr_tail, trimmed);
        if job.provider == AgentCli::Claude {
            cleanup_claude_keychain(temp_dir.path());
        }
        drop(temp_dir);
        let msg = match stderr_hint {
            Some(hint) => format!(
                "{} sign-in failed: {hint}",
                provider_display_name(job.provider)
            ),
            None => format!(
                "{} sign-in rejected the pasted code or URL; start sign-in again",
                provider_display_name(job.provider)
            ),
        };
        post_failure(
            &client,
            &base,
            token.as_deref(),
            &worker_id,
            &job.flow_id,
            &msg,
        )
        .await;
        return;
    }

    let extracted = match job.provider {
        AgentCli::Claude => read_claude_cli_credentials(temp_dir.path()),
        AgentCli::Antigravity => {
            read_antigravity_cli_credentials(temp_dir.path(), captured_client_id.as_deref())
        }
        AgentCli::Codex => Err("unsupported CLI auth provider".to_owned()),
    };

    // Delete ephemeral credentials from worker disk (and macOS Keychain for Claude) immediately.
    if job.provider == AgentCli::Claude {
        cleanup_claude_keychain(temp_dir.path());
    }
    drop(temp_dir);

    let result_body = match extracted {
        Ok(creds) => WorkerAuthJobResultRequest {
            worker_id,
            ok: true,
            access_token: Some(creds.access_token),
            refresh_token: creds.refresh_token,
            id_token: creds.id_token,
            expires_at: creds.expires_at,
            account_id: creds.account_id,
            email: creds.email,
            extra: creds.extra,
            error: None,
        },
        Err(err) => WorkerAuthJobResultRequest {
            worker_id,
            ok: false,
            access_token: None,
            refresh_token: None,
            id_token: None,
            expires_at: None,
            account_id: None,
            email: None,
            extra: BTreeMap::new(),
            error: Some(sanitize_error(&err)),
        },
    };

    post_result(&client, &base, token.as_deref(), &job.flow_id, &result_body).await;
}

enum UrlPostOutcome {
    Accepted,
    Cancelled,
    Failed(String),
}

async fn post_auth_url(
    client: &Client,
    base: &Url,
    token: Option<&str>,
    worker_id: &str,
    flow_id: &str,
    auth_url: String,
    captured_client_id: Option<String>,
) -> UrlPostOutcome {
    let url = match endpoint(base, &["worker", "auth-jobs", flow_id, "url"]) {
        Ok(url) => url,
        Err(err) => return UrlPostOutcome::Failed(err.to_string()),
    };
    let req = authenticate(
        client.post(url).json(&WorkerAuthJobUrlRequest {
            worker_id: worker_id.to_owned(),
            auth_url,
            captured_client_id,
        }),
        token,
    );
    match req.send().await {
        Ok(resp) if resp.status().is_success() => UrlPostOutcome::Accepted,
        Ok(resp) if matches!(resp.status(), StatusCode::NOT_FOUND | StatusCode::GONE) => {
            UrlPostOutcome::Cancelled
        }
        Ok(resp) => UrlPostOutcome::Failed(format!(
            "coordinator rejected sign-in URL with HTTP {}",
            resp.status().as_u16()
        )),
        Err(err) => {
            UrlPostOutcome::Failed(format!("failed to post sign-in URL: {}", err.without_url()))
        }
    }
}

enum CodePollOutcome {
    Ready(String),
    Waiting,
    Cancelled,
    TransientError(String),
}

async fn poll_auth_code(
    client: &Client,
    base: &Url,
    token: Option<&str>,
    worker_id: &str,
    flow_id: &str,
) -> CodePollOutcome {
    let mut url = match endpoint(base, &["worker", "auth-jobs", flow_id, "code"]) {
        Ok(url) => url,
        Err(err) => return CodePollOutcome::TransientError(err.to_string()),
    };
    url.query_pairs_mut().append_pair("worker_id", worker_id);
    let req = authenticate(client.get(url), token);
    match req.send().await {
        Ok(resp) => match resp.status() {
            StatusCode::NO_CONTENT => CodePollOutcome::Waiting,
            StatusCode::NOT_FOUND | StatusCode::GONE => CodePollOutcome::Cancelled,
            StatusCode::OK => match resp.json::<WorkerAuthJobCodeResponse>().await {
                Ok(payload) => CodePollOutcome::Ready(payload.code_or_url),
                Err(err) => CodePollOutcome::TransientError(err.without_url().to_string()),
            },
            status => CodePollOutcome::TransientError(format!("HTTP {}", status.as_u16())),
        },
        Err(err) => CodePollOutcome::TransientError(err.without_url().to_string()),
    }
}

async fn post_failure(
    client: &Client,
    base: &Url,
    token: Option<&str>,
    worker_id: &str,
    flow_id: &str,
    error: &str,
) {
    let body = WorkerAuthJobResultRequest {
        worker_id: worker_id.to_owned(),
        ok: false,
        access_token: None,
        refresh_token: None,
        id_token: None,
        expires_at: None,
        account_id: None,
        email: None,
        extra: BTreeMap::new(),
        error: Some(sanitize_error(error)),
    };
    post_result(client, base, token, flow_id, &body).await;
}

async fn post_result(
    client: &Client,
    base: &Url,
    token: Option<&str>,
    flow_id: &str,
    body: &WorkerAuthJobResultRequest,
) {
    let Ok(url) = endpoint(base, &["worker", "auth-jobs", flow_id, "result"]) else {
        return;
    };
    let req = authenticate(client.post(url).json(body), token);
    match req.send().await {
        Ok(resp) if resp.status().is_success() => {}
        Ok(resp) => {
            tracing::warn!(
                flow_id,
                status = %resp.status(),
                "coordinator rejected delegated CLI auth result"
            );
        }
        Err(err) => {
            tracing::warn!(
                flow_id,
                error = %err.without_url(),
                "failed to post delegated CLI auth result"
            );
        }
    }
}

fn authenticate(req: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match token {
        Some(tok) => req.bearer_auth(tok),
        None => req,
    }
}

fn valid_flow_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn provider_display_name(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Codex => "Codex",
        AgentCli::Claude => "Claude",
        AgentCli::Antigravity => "Antigravity",
    }
}

fn sanitize_error(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        "delegated CLI sign-in failed".to_owned()
    } else {
        trimmed.chars().take(240).collect()
    }
}

fn clean_identity_field(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.chars().take(160).collect())
}

fn validate_cli_sign_in_url(provider: AgentCli, raw: &str, allow_loopback: bool) -> Option<String> {
    let token = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | ',' | ';'));
    if token.is_empty() || token.len() > 16_384 || token.chars().any(char::is_whitespace) {
        return None;
    }
    let parsed = Url::parse(token).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if parsed.scheme() == "http" {
        if allow_loopback && matches!(host.as_str(), "127.0.0.1" | "localhost") {
            return Some(token.to_owned());
        }
        return None;
    }
    if parsed.scheme() != "https" {
        return None;
    }
    let allowed = match provider {
        AgentCli::Claude => {
            host == "claude.ai"
                || host.ends_with(".claude.ai")
                || host == "claude.com"
                || host.ends_with(".claude.com")
                || host == "anthropic.com"
                || host.ends_with(".anthropic.com")
        }
        AgentCli::Antigravity => {
            host == "accounts.google.com" || host.ends_with(".accounts.google.com")
        }
        AgentCli::Codex => false,
    };
    allowed.then(|| token.to_owned())
}

fn extract_sign_in_url_from_line(
    provider: AgentCli,
    line: &str,
    allow_loopback: bool,
) -> Option<String> {
    for part in line.split_whitespace() {
        if (part.starts_with("https://") || (allow_loopback && part.starts_with("http://")))
            && let Some(valid) = validate_cli_sign_in_url(provider, part, allow_loopback)
        {
            return Some(valid);
        }
    }
    None
}

fn extract_callback_client_id(auth_url: &str) -> Option<String> {
    let parsed = Url::parse(auth_url.trim()).ok()?;
    parsed
        .query_pairs()
        .find(|(k, _)| k == "client_id")
        .map(|(_, v)| v.trim().to_owned())
        .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
}

#[cfg(unix)]
fn set_dir_mode_0700(path: &Path) -> std::result::Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .map_err(|_| "failed to set private permissions on CLI sign-in directory".to_owned())
}

#[cfg(not(unix))]
fn set_dir_mode_0700(_path: &Path) -> std::result::Result<(), String> {
    Ok(())
}

fn read_regular_json_file(path: &Path) -> std::result::Result<Value, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| "provider CLI finished without writing credentials".to_owned())?;
    if !meta.file_type().is_file() {
        return Err("provider CLI credential path is not a regular file".to_owned());
    }
    if meta.len() > MAX_CLI_CREDENTIAL_BYTES {
        return Err("provider CLI credential file exceeds maximum allowed size".to_owned());
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|_| "failed to open provider CLI credential file".to_owned())?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_CLI_CREDENTIAL_BYTES) as usize);
    file.take(MAX_CLI_CREDENTIAL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "failed to read provider CLI credential file".to_owned())?;
    if bytes.len() as u64 > MAX_CLI_CREDENTIAL_BYTES {
        return Err("provider CLI credential file exceeds maximum allowed size".to_owned());
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| "provider CLI credential file is not valid JSON".to_owned())
}

struct ExtractedCliCredentials {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_at: Option<i64>,
    account_id: Option<String>,
    email: Option<String>,
    extra: BTreeMap<String, String>,
}

enum CliWaitOutcome {
    Exited(std::process::ExitStatus),
    IncompleteClaudeCode,
    WaitError,
    TimedOut,
}

fn has_incomplete_claude_code_notice(stderr_tail: &Arc<StdMutex<String>>) -> bool {
    stderr_tail.lock().is_ok_and(|buf| {
        let lower = buf.to_ascii_lowercase();
        lower.contains("doesn't look like the full code") || lower.contains("including the #")
    })
}

async fn wait_for_cli_completion(
    provider: AgentCli,
    child: &mut tokio::process::Child,
    stderr_tail: &Arc<StdMutex<String>>,
    stderr_notify: &Arc<tokio::sync::Notify>,
    timeout: Duration,
) -> CliWaitOutcome {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if provider == AgentCli::Claude && has_incomplete_claude_code_notice(stderr_tail) {
            return CliWaitOutcome::IncompleteClaudeCode;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return CliWaitOutcome::TimedOut;
        }
        let notified = stderr_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if provider == AgentCli::Claude && has_incomplete_claude_code_notice(stderr_tail) {
            return CliWaitOutcome::IncompleteClaudeCode;
        }
        tokio::select! {
            res = child.wait() => {
                return match res {
                    Ok(status) => CliWaitOutcome::Exited(status),
                    Err(_) => CliWaitOutcome::WaitError,
                };
            }
            _ = &mut notified, if provider == AgentCli::Claude => {
                if has_incomplete_claude_code_notice(stderr_tail) {
                    return CliWaitOutcome::IncompleteClaudeCode;
                }
            }
            _ = tokio::time::sleep(remaining) => {
                return CliWaitOutcome::TimedOut;
            }
        }
    }
}

fn summarize_cli_stderr(stderr_tail: &Arc<StdMutex<String>>, secret_code: &str) -> Option<String> {
    let raw = stderr_tail.lock().ok()?.clone();
    let redacted = if !secret_code.is_empty() {
        raw.replace(secret_code, "[REDACTED]")
    } else {
        raw
    };
    let line = redacted
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("http://") && !l.starts_with("https://"))?;
    let clean: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(180).collect())
    }
}

#[cfg(any(target_os = "macos", test))]
fn claude_keychain_service_names(dir: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    let raw = dir.to_string_lossy().into_owned();
    if !raw.is_empty() {
        paths.push(raw);
    }
    if let Ok(canon) = dir.canonicalize() {
        let canon_str = canon.to_string_lossy().into_owned();
        if !canon_str.is_empty() && !paths.iter().any(|p| p == &canon_str) {
            paths.push(canon_str);
        }
    }
    paths
        .into_iter()
        .map(|p| {
            let digest = factory_core::sha256(p.as_bytes());
            let prefix = digest.get(..8).unwrap_or(&digest);
            format!("Claude Code-credentials-{prefix}")
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn read_claude_keychain_json(dir: &Path) -> Option<Value> {
    for service in claude_keychain_service_names(dir) {
        let out = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", &service, "-w"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok();
        let Some(out) = out else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if out.stdout.len() as u64 <= MAX_CLI_CREDENTIAL_BYTES
            && let Ok(val) = serde_json::from_slice::<Value>(&out.stdout)
        {
            return Some(val);
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
fn read_claude_keychain_json(_dir: &Path) -> Option<Value> {
    None
}

#[cfg(target_os = "macos")]
fn cleanup_claude_keychain(dir: &Path) {
    for service in claude_keychain_service_names(dir) {
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(target_os = "macos"))]
fn cleanup_claude_keychain(_dir: &Path) {}

fn read_claude_cli_credentials(dir: &Path) -> std::result::Result<ExtractedCliCredentials, String> {
    let creds = match read_regular_json_file(&dir.join(".credentials.json")) {
        Ok(val) => val,
        Err(file_err) => match read_claude_keychain_json(dir) {
            Some(val) => val,
            #[cfg(target_os = "macos")]
            None if matches!(std::fs::symlink_metadata(dir.join(".credentials.json")), Err(e) if e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Err(factory_core::CLAUDE_KEYCHAIN_ERROR.to_owned());
            }
            None => return Err(file_err),
        },
    };
    let oauth = creds
        .get("claudeAiOauth")
        .ok_or_else(|| "Claude login did not produce claudeAiOauth credentials".to_owned())?;
    let access_token = oauth
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| "Claude credentials missing accessToken".to_owned())?;
    let refresh_token = oauth
        .get("refreshToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned);
    let expires_at = oauth
        .get("expiresAt")
        .and_then(Value::as_i64)
        .filter(|&v| v > 0)
        .map(|v| if v > 10_000_000_000 { v / 1000 } else { v });

    let mut email = None;
    let mut account_id = None;
    let claude_json = dir.join(".claude.json");
    if let Ok(meta_json) = read_regular_json_file(&claude_json)
        && let Some(acct) = meta_json.get("oauthAccount")
    {
        email = clean_identity_field(acct.get("emailAddress").and_then(Value::as_str));
        account_id = clean_identity_field(
            acct.get("organizationUuid")
                .or_else(|| acct.get("accountUuid"))
                .and_then(Value::as_str),
        );
    }

    let mut extra = BTreeMap::new();
    if let Some(sub_type) = oauth.get("subscriptionType").and_then(Value::as_str)
        && !sub_type.trim().is_empty()
        && !sub_type.chars().any(char::is_control)
    {
        extra.insert("subscription_type".to_owned(), sub_type.trim().to_owned());
    }
    Ok(ExtractedCliCredentials {
        access_token,
        refresh_token,
        id_token: None,
        expires_at,
        account_id,
        email,
        extra,
    })
}

fn parse_expiry_timestamp(val: &Value) -> Option<i64> {
    if let Some(n) = val.as_i64().filter(|&v| v > 0) {
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty())
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
    {
        let ts = dt.timestamp();
        if ts > 0 {
            return Some(ts);
        }
    }
    None
}

fn read_antigravity_cli_credentials(
    dir: &Path,
    captured_client_id: Option<&str>,
) -> std::result::Result<ExtractedCliCredentials, String> {
    let acp_dir = dir.join("antigravity-acp");
    let dir_meta = std::fs::symlink_metadata(&acp_dir)
        .map_err(|_| "provider CLI finished without writing credentials".to_owned())?;
    if !dir_meta.file_type().is_dir() {
        return Err("Antigravity credential directory is not a regular directory".to_owned());
    }
    let token_path = acp_dir.join("antigravity-oauth-token");
    let val = read_regular_json_file(&token_path)?;
    // `agy acp --login` writes `{ "token": { "access_token", "refresh_token", "token_type", "expiry", "expires_in" }, "auth_method", "id_token_email" }`.
    // Support both the nested `token` schema and legacy flat top-level fields.
    let token_obj = val.get("token").filter(|v| v.is_object()).unwrap_or(&val);
    let access_token = token_obj
        .get("access_token")
        .or_else(|| val.get("access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(|| "Antigravity credentials missing access_token".to_owned())?;
    let refresh_token = token_obj
        .get("refresh_token")
        .or_else(|| val.get("refresh_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned);
    let id_token = token_obj
        .get("id_token")
        .or_else(|| val.get("id_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(str::to_owned);
    let expires_at = token_obj
        .get("expiry")
        .and_then(parse_expiry_timestamp)
        .or_else(|| {
            token_obj
                .get("expiry_date")
                .and_then(parse_expiry_timestamp)
        })
        .or_else(|| token_obj.get("expires_at").and_then(parse_expiry_timestamp))
        .or_else(|| val.get("expiry").and_then(parse_expiry_timestamp))
        .or_else(|| val.get("expiry_date").and_then(parse_expiry_timestamp))
        .or_else(|| val.get("expires_at").and_then(parse_expiry_timestamp))
        .or_else(|| {
            token_obj
                .get("expires_in")
                .or_else(|| val.get("expires_in"))
                .and_then(Value::as_i64)
                .filter(|&secs| secs > 0)
                .map(|secs| chrono::Utc::now().timestamp().saturating_add(secs))
        });
    let email = clean_identity_field(
        val.get("id_token_email")
            .or_else(|| val.get("email"))
            .or_else(|| token_obj.get("id_token_email"))
            .or_else(|| token_obj.get("email"))
            .and_then(Value::as_str),
    );
    let mut extra = BTreeMap::new();
    if let Some(cid) = captured_client_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    {
        extra.insert("client_id".to_owned(), cid.to_owned());
    }
    if let Some(tt) = token_obj
        .get("token_type")
        .or_else(|| val.get("token_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    {
        extra.insert("token_type".to_owned(), tt.to_owned());
    }
    if let Some(am) = val
        .get("auth_method")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
    {
        extra.insert("auth_method".to_owned(), am.to_owned());
    }
    Ok(ExtractedCliCredentials {
        access_token,
        refresh_token,
        id_token,
        expires_at,
        account_id: None,
        email,
        extra,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Path as AxumPath, Query, State},
        http::HeaderMap,
        routing::{get, post},
    };
    use std::{
        collections::HashMap,
        os::unix::fs::PermissionsExt,
        sync::{Arc, Mutex},
    };
    use tokio::net::TcpListener;

    #[derive(Default)]
    struct MockCoordState {
        posted_url: Mutex<Option<WorkerAuthJobUrlRequest>>,
        code_to_return: Mutex<Option<String>>,
        code_polls: Mutex<usize>,
        cancel_code_poll: Mutex<bool>,
        posted_result: Mutex<Option<WorkerAuthJobResultRequest>>,
        expected_bearer: String,
    }

    async fn start_mock_coordinator(
        state: Arc<MockCoordState>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let routes = Router::new()
            .route(
                "/api/v1/worker/auth-jobs/{flow_id}/url",
                post(
                    |State(st): State<Arc<MockCoordState>>,
                     AxumPath(_flow_id): AxumPath<String>,
                     headers: HeaderMap,
                     Json(body): Json<WorkerAuthJobUrlRequest>| async move {
                        assert_eq!(
                            headers.get("authorization").and_then(|v| v.to_str().ok()),
                            Some(format!("Bearer {}", st.expected_bearer).as_str())
                        );
                        *st.posted_url.lock().unwrap() = Some(body);
                        StatusCode::OK
                    },
                ),
            )
            .route(
                "/api/v1/worker/auth-jobs/{flow_id}/code",
                get(
                    |State(st): State<Arc<MockCoordState>>,
                     AxumPath(_flow_id): AxumPath<String>,
                     Query(params): Query<HashMap<String, String>>,
                     headers: HeaderMap| async move {
                        assert_eq!(
                            headers.get("authorization").and_then(|v| v.to_str().ok()),
                            Some(format!("Bearer {}", st.expected_bearer).as_str())
                        );
                        assert!(params.contains_key("worker_id"));
                        let mut polls = st.code_polls.lock().unwrap();
                        *polls += 1;
                        let count = *polls;
                        drop(polls);
                        if *st.cancel_code_poll.lock().unwrap() {
                            return (StatusCode::GONE, Json(serde_json::json!({})));
                        }
                        if count == 1 {
                            return (StatusCode::NO_CONTENT, Json(serde_json::json!({})));
                        }
                        let code = st.code_to_return.lock().unwrap().clone();
                        match code {
                            Some(code_or_url) => (
                                StatusCode::OK,
                                Json(serde_json::json!({ "code_or_url": code_or_url })),
                            ),
                            None => (StatusCode::NO_CONTENT, Json(serde_json::json!({}))),
                        }
                    },
                ),
            )
            .route(
                "/api/v1/worker/auth-jobs/{flow_id}/result",
                post(
                    |State(st): State<Arc<MockCoordState>>,
                     AxumPath(_flow_id): AxumPath<String>,
                     headers: HeaderMap,
                     Json(body): Json<WorkerAuthJobResultRequest>| async move {
                        assert_eq!(
                            headers.get("authorization").and_then(|v| v.to_str().ok()),
                            Some(format!("Bearer {}", st.expected_bearer).as_str())
                        );
                        *st.posted_result.lock().unwrap() = Some(body);
                        StatusCode::OK
                    },
                ),
            )
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        (base_url, handle)
    }

    fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn delegated_claude_cli_auth_captures_url_polls_code_posts_creds_and_cleans_tempdir() {
        let work = tempfile::tempdir().unwrap();
        let observed_dir_file = work.path().join("observed_claude_dir.txt");
        let script = write_executable_script(
            work.path(),
            "mock-claude.sh",
            &format!(
                r#"#!/bin/sh
set -eu
test "$XDG_CONFIG_HOME" = "$CLAUDE_CONFIG_DIR"
test "$TMPDIR" = "$CLAUDE_CONFIG_DIR"
if [ "$(uname -s)" = Darwin ]; then
  test "$HOME" != "$CLAUDE_CONFIG_DIR"
else
  test "$HOME" = "$CLAUDE_CONFIG_DIR"
fi
printf '%s' "$CLAUDE_CONFIG_DIR" > "{observed}"
if [ "$1" != "auth" ] || [ "$2" != "login" ] || [ "$3" != "--claudeai" ]; then
  echo "unexpected args: $*" >&2
  exit 2
fi
echo "Open https://claude.ai/oauth/authorize?client_id=claude-test-client&state=abc to sign in"
read -r pasted_code
if [ "$pasted_code" != "demo-auth-code-001" ]; then
  echo "bad code" >&2
  exit 3
fi
cat > "$CLAUDE_CONFIG_DIR/.credentials.json" <<'EOF'
{{"claudeAiOauth":{{"accessToken":"demo-claude-access-001","refreshToken":"demo-claude-refresh-001","expiresAt":1800000000000,"subscriptionType":"max"}}}}
EOF
cat > "$CLAUDE_CONFIG_DIR/.claude.json" <<'EOF'
{{"oauthAccount":{{"emailAddress":"claude-dev@example.com","organizationUuid":"org-demo-123"}}}}
EOF
exit 0
"#,
                observed = observed_dir_file.display()
            ),
        );

        let state = Arc::new(MockCoordState {
            expected_bearer: "worker-test-token-1".into(),
            code_to_return: Mutex::new(Some("demo-auth-code-001".into())),
            ..Default::default()
        });
        let (base_url, server) = start_mock_coordinator(state.clone()).await;

        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        run_delegated_cli_auth_job_with_timeouts(
            client,
            base_url,
            Some("worker-test-token-1".into()),
            "worker-a".into(),
            WorkerAuthJobClaimResponse {
                flow_id: "flow-claude-1".into(),
                provider: AgentCli::Claude,
            },
            Some(script),
            Duration::from_millis(20),
            Duration::from_secs(10),
        )
        .await;

        let posted_url = state
            .posted_url
            .lock()
            .unwrap()
            .clone()
            .expect("auth URL posted");
        assert_eq!(posted_url.worker_id, "worker-a");
        assert!(
            posted_url
                .auth_url
                .starts_with("https://claude.ai/oauth/authorize")
        );
        assert_eq!(
            posted_url.captured_client_id.as_deref(),
            Some("claude-test-client")
        );

        let result = state
            .posted_result
            .lock()
            .unwrap()
            .clone()
            .expect("result posted");
        assert!(result.ok);
        assert_eq!(result.worker_id, "worker-a");
        assert_eq!(
            result.access_token.as_deref(),
            Some("demo-claude-access-001")
        );
        assert_eq!(
            result.refresh_token.as_deref(),
            Some("demo-claude-refresh-001")
        );
        assert_eq!(result.expires_at, Some(1_800_000_000));
        assert_eq!(result.email.as_deref(), Some("claude-dev@example.com"));
        assert_eq!(result.account_id.as_deref(), Some("org-demo-123"));
        assert_eq!(
            result.extra.get("subscription_type").map(String::as_str),
            Some("max")
        );
        assert!(result.error.is_none());

        // Ephemeral TempDir must be completely removed after completion.
        let temp_path = PathBuf::from(std::fs::read_to_string(&observed_dir_file).unwrap());
        assert!(
            !temp_path.exists(),
            "tempdir {temp_path:?} must be cleaned up"
        );
        server.abort();
    }

    #[tokio::test]
    async fn delegated_antigravity_cli_auth_captures_url_polls_code_posts_creds_and_cleans_tempdir()
    {
        let work = tempfile::tempdir().unwrap();
        let observed_dir_file = work.path().join("observed_agy_dir.txt");
        let script = write_executable_script(
            work.path(),
            "mock-agy.sh",
            &format!(
                r#"#!/bin/sh
set -eu
test "$HOME" = "$GEMINI_HOME"
test "$XDG_CONFIG_HOME" = "$HOME"
printf '%s' "$GEMINI_HOME" > "{observed}"
if [ "$1" != "acp" ] || [ "$2" != "--gemini-dir" ] || [ "$4" != "--app-data-dir" ] || [ "$5" != "antigravity-acp" ] || [ "$6" != "--login" ]; then
  echo "unexpected args: $*" >&2
  exit 2
fi
if [ "$AGY_ACP_FORCE_FILE_STORAGE" != "1" ]; then
  exit 4
fi
echo "Visit https://accounts.google.com/o/oauth2/v2/auth?client_id=agy-client-99&response_type=code"
read -r pasted_url
if [ "$pasted_url" != "http://localhost:9999/cb?code=agy-code-002" ]; then
  exit 5
fi
mkdir -p "$GEMINI_HOME/antigravity-acp"
cat > "$GEMINI_HOME/antigravity-acp/antigravity-oauth-token" <<'EOF'
{{"token":{{"access_token":"demo-agy-access-002","refresh_token":"demo-agy-refresh-002","id_token":"demo-agy-id-002","expiry":"2027-01-15T08:00:00Z","expires_in":3599,"token_type":"Bearer"}},"auth_method":"consumer","id_token_email":"agy-dev@example.com"}}
EOF
exit 0
"#,
                observed = observed_dir_file.display()
            ),
        );

        let state = Arc::new(MockCoordState {
            expected_bearer: "worker-test-token-2".into(),
            code_to_return: Mutex::new(Some("http://localhost:9999/cb?code=agy-code-002".into())),
            ..Default::default()
        });
        let (base_url, server) = start_mock_coordinator(state.clone()).await;

        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        run_delegated_cli_auth_job_with_timeouts(
            client,
            base_url,
            Some("worker-test-token-2".into()),
            "worker-b".into(),
            WorkerAuthJobClaimResponse {
                flow_id: "flow-agy-1".into(),
                provider: AgentCli::Antigravity,
            },
            Some(script),
            Duration::from_millis(20),
            Duration::from_secs(10),
        )
        .await;

        let posted_url = state
            .posted_url
            .lock()
            .unwrap()
            .clone()
            .expect("auth URL posted");
        assert!(
            posted_url
                .auth_url
                .starts_with("https://accounts.google.com/o/oauth2/v2/auth")
        );
        assert_eq!(
            posted_url.captured_client_id.as_deref(),
            Some("agy-client-99")
        );

        let result = state
            .posted_result
            .lock()
            .unwrap()
            .clone()
            .expect("result posted");
        assert!(result.ok);
        assert_eq!(result.access_token.as_deref(), Some("demo-agy-access-002"));
        assert_eq!(
            result.refresh_token.as_deref(),
            Some("demo-agy-refresh-002")
        );
        assert_eq!(result.id_token.as_deref(), Some("demo-agy-id-002"));
        assert_eq!(
            result.expires_at,
            Some(
                chrono::DateTime::parse_from_rfc3339("2027-01-15T08:00:00Z")
                    .unwrap()
                    .timestamp()
            )
        );
        assert_eq!(result.email.as_deref(), Some("agy-dev@example.com"));
        assert_eq!(
            result.extra.get("client_id").map(String::as_str),
            Some("agy-client-99")
        );
        assert_eq!(
            result.extra.get("token_type").map(String::as_str),
            Some("Bearer")
        );
        assert_eq!(
            result.extra.get("auth_method").map(String::as_str),
            Some("consumer")
        );

        let temp_path = PathBuf::from(std::fs::read_to_string(&observed_dir_file).unwrap());
        assert!(
            !temp_path.exists(),
            "tempdir {temp_path:?} must be cleaned up"
        );
        server.abort();
    }

    #[tokio::test]
    async fn delegated_cli_auth_cancels_cleanly_on_410_and_cleans_tempdir() {
        let work = tempfile::tempdir().unwrap();
        let observed_dir_file = work.path().join("observed_cancel_dir.txt");
        let script = write_executable_script(
            work.path(),
            "mock-claude-wait.sh",
            &format!(
                r#"#!/bin/sh
set -eu
test "$XDG_CONFIG_HOME" = "$CLAUDE_CONFIG_DIR"
test "$TMPDIR" = "$CLAUDE_CONFIG_DIR"
if [ "$(uname -s)" = Darwin ]; then
  test "$HOME" != "$CLAUDE_CONFIG_DIR"
else
  test "$HOME" = "$CLAUDE_CONFIG_DIR"
fi
printf '%s' "$CLAUDE_CONFIG_DIR" > "{observed}"
echo "http://127.0.0.1:4199/oauth/start?client_id=loopback-test"
read -r _never
sleep 30
"#,
                observed = observed_dir_file.display()
            ),
        );

        let state = Arc::new(MockCoordState {
            expected_bearer: "worker-test-token-3".into(),
            cancel_code_poll: Mutex::new(true),
            ..Default::default()
        });
        let (base_url, server) = start_mock_coordinator(state.clone()).await;

        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        run_delegated_cli_auth_job_with_timeouts(
            client,
            base_url,
            Some("worker-test-token-3".into()),
            "worker-c".into(),
            WorkerAuthJobClaimResponse {
                flow_id: "flow-cancel-1".into(),
                provider: AgentCli::Claude,
            },
            Some(script),
            Duration::from_millis(20),
            Duration::from_secs(10),
        )
        .await;

        assert!(state.posted_url.lock().unwrap().is_some());
        assert!(state.posted_result.lock().unwrap().is_none());
        let temp_path = PathBuf::from(std::fs::read_to_string(&observed_dir_file).unwrap());
        assert!(!temp_path.exists());
        server.abort();
    }

    #[test]
    fn sign_in_url_validation_rejects_untrusted_hosts_and_loopback_without_override() {
        assert!(
            validate_cli_sign_in_url(
                AgentCli::Claude,
                "https://claude.ai/oauth/authorize?client_id=abc",
                false
            )
            .is_some()
        );
        assert!(
            validate_cli_sign_in_url(
                AgentCli::Claude,
                "https://evil.example.com/oauth/authorize",
                false
            )
            .is_none()
        );
        assert!(
            validate_cli_sign_in_url(AgentCli::Claude, "http://127.0.0.1:4100/login", false)
                .is_none()
        );
        assert!(
            validate_cli_sign_in_url(AgentCli::Claude, "http://127.0.0.1:4100/login", true)
                .is_some()
        );
        assert!(
            validate_cli_sign_in_url(
                AgentCli::Antigravity,
                "https://accounts.google.com/o/oauth2/v2/auth?client_id=xyz",
                false
            )
            .is_some()
        );
        assert!(
            validate_cli_sign_in_url(
                AgentCli::Antigravity,
                "https://claude.ai/oauth/authorize",
                false
            )
            .is_none()
        );
    }

    #[test]
    fn read_regular_json_file_rejects_symlinks_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.json");
        std::fs::write(&target, r#"{"ok":true}"#).unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(read_regular_json_file(&link).is_err());

        let huge = dir.path().join("huge.json");
        let payload = vec![b' '; (MAX_CLI_CREDENTIAL_BYTES as usize) + 16];
        std::fs::write(&huge, payload).unwrap();
        assert!(read_regular_json_file(&huge).is_err());
    }

    #[test]
    fn read_antigravity_cli_credentials_supports_nested_and_legacy_flat_formats() {
        let dir_nested = tempfile::tempdir().unwrap();
        let acp_nested = dir_nested.path().join("antigravity-acp");
        std::fs::create_dir_all(&acp_nested).unwrap();
        std::fs::write(
            acp_nested.join("antigravity-oauth-token"),
            r#"{"token":{"access_token":"nested-tok-001","token_type":"Bearer","refresh_token":"nested-ref-001","expiry":"2026-12-05T16:32:05.83498+07:00","expires_in":3599},"auth_method":"consumer","id_token_email":"dev@example.com"}"#,
        )
        .unwrap();
        let nested = read_antigravity_cli_credentials(dir_nested.path(), Some("cid-1")).unwrap();
        assert_eq!(nested.access_token, "nested-tok-001");
        assert_eq!(nested.refresh_token.as_deref(), Some("nested-ref-001"));
        assert_eq!(nested.email.as_deref(), Some("dev@example.com"));
        assert_eq!(
            nested.extra.get("auth_method").map(String::as_str),
            Some("consumer")
        );
        assert_eq!(
            nested.expires_at,
            Some(
                chrono::DateTime::parse_from_rfc3339("2026-12-05T16:32:05.83498+07:00")
                    .unwrap()
                    .timestamp()
            )
        );

        let dir_flat = tempfile::tempdir().unwrap();
        let acp_flat = dir_flat.path().join("antigravity-acp");
        std::fs::create_dir_all(&acp_flat).unwrap();
        std::fs::write(
            acp_flat.join("antigravity-oauth-token"),
            r#"{"access_token":"flat-tok-001","expiry_date":1800000005000,"id_token_email":"flat@example.com","token_type":"Bearer"}"#,
        )
        .unwrap();
        let flat = read_antigravity_cli_credentials(dir_flat.path(), None).unwrap();
        assert_eq!(flat.access_token, "flat-tok-001");
        assert_eq!(flat.expires_at, Some(1_800_000_005));
    }

    #[test]
    fn claude_keychain_service_names_uses_sha256_prefix() {
        let dir = Path::new("/tmp/factory-claude-test-dir");
        let names = claude_keychain_service_names(dir);
        let expected_hash = factory_core::sha256(dir.to_string_lossy().as_bytes());
        assert!(
            names
                .iter()
                .any(|n| n == &format!("Claude Code-credentials-{}", &expected_hash[..8]))
        );
    }

    #[tokio::test]
    async fn delegated_claude_cli_auth_fails_fast_on_incomplete_code_without_hash() {
        let work = tempfile::tempdir().unwrap();
        let script = write_executable_script(
            work.path(),
            "mock-claude-bad-code.sh",
            r#"#!/bin/sh
set -eu
echo "https://claude.ai/oauth/authorize?client_id=claude-test"
read -r pasted_code
echo "That doesn't look like the full code. Copy all of it, including the # in the middle." >&2
sleep 30
"#,
        );

        let state = Arc::new(MockCoordState {
            expected_bearer: "worker-test-token-4".into(),
            code_to_return: Mutex::new(Some("code-missing-hash-999".into())),
            ..Default::default()
        });
        let (base_url, server) = start_mock_coordinator(state.clone()).await;

        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let start = tokio::time::Instant::now();
        run_delegated_cli_auth_job_with_timeouts(
            client,
            base_url,
            Some("worker-test-token-4".into()),
            "worker-d".into(),
            WorkerAuthJobClaimResponse {
                flow_id: "flow-claude-bad-1".into(),
                provider: AgentCli::Claude,
            },
            Some(script),
            Duration::from_millis(20),
            Duration::from_secs(10),
        )
        .await;
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "should fail fast instead of waiting 30s"
        );
        let result = state
            .posted_result
            .lock()
            .unwrap()
            .clone()
            .expect("result posted");
        assert!(!result.ok);
        let err = result.error.as_deref().unwrap_or_default();
        assert!(err.contains("'#'"), "unexpected error: {err}");
        assert!(
            !err.contains("code-missing-hash-999"),
            "code must never be echoed in error: {err}"
        );
        server.abort();
    }
}
