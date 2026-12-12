//! Native Rust `codex app-server` JSON-RPC 2.0 driver executing inside Factory's fail-closed OS
//! sandbox (`factory-sandbox`).
//!
//! Adapted from T3 Code Nightly (`v0.1.16-nightly.20261211.6068`: `CodexAdapterV2.ts`,
//! `CodexProvider.ts`, `codexLaunchArgs.ts`).

use super::{
    RpcDriverError, RpcProcessLauncher, RpcTurnEvent, RpcTurnOutcome, RpcTurnRequest, emit_event,
};
use factory_core::{
    AgentCli, RunStatus, SandboxError, SandboxMode, SandboxedCommand, UsageMetrics, build_id,
    cli_quota_error, cli_reasoning_effort, provider_quota_error,
};
use serde_json::{Map, Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    task::JoinHandle,
    time::Instant,
};

const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 256 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
const MAX_LAST_MESSAGE_BYTES: usize = 1024 * 1024;
const STARTUP_TIMEOUT_CAP: Duration = Duration::from_secs(20);
const INTERRUPT_WRITE_TIMEOUT: Duration = Duration::from_millis(200);
const INTERRUPT_GRACE: Duration = Duration::from_millis(500);
const STDERR_DRAIN_GRACE: Duration = Duration::from_secs(2);

const INITIALIZE_ID: i64 = 1;
const THREAD_START_ID: i64 = 2;
const TURN_START_ID: i64 = 3;
const PLAN_LIMITS_ID: i64 = 4;
const MODEL_LIST_ID: i64 = 5;
const TURN_INTERRUPT_ID: i64 = 99;

const APPROVAL_METHODS: &[&str] = &[
    "item/commandExecution/requestApproval",
    "item/fileChange/requestApproval",
    "execCommandApproval",
    "applyPatchApproval",
];

/// Run a single builder turn via bidirectional JSON-RPC 2.0 over stdio to `codex app-server`.
pub async fn run_turn(
    req: &RpcTurnRequest<'_>,
    launcher: &dyn RpcProcessLauncher,
) -> Result<RpcTurnOutcome, RpcDriverError> {
    let worktree_str = req.worktree.to_str().ok_or_else(|| {
        RpcDriverError::StartupUnavailable("worktree path is not valid UTF-8".into())
    })?;

    let program = factory_sandbox::find_on_path("codex").unwrap_or_else(|| PathBuf::from("codex"));
    let mut args = vec![
        "app-server".to_owned(),
        "-c".to_owned(),
        "thread_unload_delay_secs=0".to_owned(),
    ];
    if req.pooled_file_auth && !req.managed_oauth {
        args.push("-c".to_owned());
        args.push("cli_auth_credentials_store=\"file\"".to_owned());
    }
    args.extend(req.extra_cli_args.iter().cloned());

    let mut env = req.env.clone();
    env.insert(
        "CODEX_INTERNAL_ORIGINATOR_OVERRIDE".to_owned(),
        "Factory".to_owned(),
    );

    let command = SandboxedCommand {
        program,
        args,
        cwd: req.worktree.to_path_buf(),
        env,
        stdin: None,
        timeout: req.timeout,
    };

    let mut child = launcher
        .spawn(req.spec, &command)
        .map_err(|err| match err {
            SandboxError::Io(io_err) => RpcDriverError::StartupUnavailable(format!(
                "failed to spawn codex app-server: {io_err}"
            )),
            other => RpcDriverError::Sandbox(other),
        })?;

    let stderr_task = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(drain_bounded(stderr, MAX_STDERR_BYTES)));

    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.terminate().await;
        let _ = collect_stderr(stderr_task).await;
        return Err(RpcDriverError::StartupUnavailable(
            "codex app-server stdio pipes unavailable".into(),
        ));
    };

    let mut reader = BufReader::new(stdout);
    let now = Instant::now();
    let turn_deadline = now + req.timeout;
    let startup_deadline = now + req.timeout.min(STARTUP_TIMEOUT_CAP);

    let mut state = TurnState::new(req.model, req.effort);

    // 1. JSON-RPC initialize handshake
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": INITIALIZE_ID,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "factory",
                "version": build_id(),
            },
            "capabilities": {
                "experimentalApi": true,
                "optOutNotificationMethods": ["turn/diff/updated"],
            }
        }
    });
    if let Err(err) = write_json_line(&mut stdin, &init_req, startup_deadline).await {
        drop(stdin);
        drop(reader);
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task).await;
        return Err(startup_err(
            format!("failed sending initialize request: {err}"),
            &stderr,
        ));
    }

    if let Err(msg) = await_handshake_response(
        req,
        &mut stdin,
        &mut reader,
        INITIALIZE_ID,
        startup_deadline,
        &mut state,
    )
    .await
    {
        drop(stdin);
        drop(reader);
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task).await;
        return Err(startup_err(format!("initialize failed: {msg}"), &stderr));
    }

    // 2. initialized notification
    let initialized_notif = json!({
        "jsonrpc": "2.0",
        "method": "initialized",
        "params": {},
    });
    if let Err(err) = write_json_line(&mut stdin, &initialized_notif, startup_deadline).await {
        drop(stdin);
        drop(reader);
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task).await;
        return Err(startup_err(
            format!("failed sending initialized notification: {err}"),
            &stderr,
        ));
    }

    // 3. thread/start
    let sandbox_mode = match req.spec.policy.mode {
        SandboxMode::Disabled => "workspace-write",
        SandboxMode::Strict => "danger-full-access",
    };
    let mut thread_params = Map::new();
    thread_params.insert("cwd".into(), Value::String(worktree_str.to_owned()));
    thread_params.insert("approvalPolicy".into(), Value::String("never".into()));
    thread_params.insert("sandbox".into(), Value::String(sandbox_mode.into()));
    if let Some(model) = clean_setting(req.model) {
        thread_params.insert("model".into(), Value::String(model));
    }
    let thread_req = json!({
        "jsonrpc": "2.0",
        "id": THREAD_START_ID,
        "method": "thread/start",
        "params": Value::Object(thread_params),
    });
    if let Err(err) = write_json_line(&mut stdin, &thread_req, startup_deadline).await {
        drop(stdin);
        drop(reader);
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task).await;
        return Err(startup_err(
            format!("failed sending thread/start request: {err}"),
            &stderr,
        ));
    }

    let thread_result = match await_handshake_response(
        req,
        &mut stdin,
        &mut reader,
        THREAD_START_ID,
        startup_deadline,
        &mut state,
    )
    .await
    {
        Ok(res) => res,
        Err(msg) => {
            drop(stdin);
            drop(reader);
            let _ = child.terminate().await;
            let stderr = collect_stderr(stderr_task).await;
            return Err(startup_err(format!("thread/start failed: {msg}"), &stderr));
        }
    };

    let Some(thread_id) = extract_thread_id(&thread_result) else {
        drop(stdin);
        drop(reader);
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task).await;
        return Err(startup_err(
            "thread/start response missing thread id".into(),
            &stderr,
        ));
    };
    state.update_settings_from_value(&thread_result);
    if let Some(thread_obj) = thread_result.get("thread") {
        state.update_settings_from_value(thread_obj);
    }
    emit_event(
        req,
        RpcTurnEvent::Status("codex app-server thread started".into()),
    );

    // 4. turn/start
    let mut turn_params = Map::new();
    turn_params.insert("threadId".into(), Value::String(thread_id.clone()));
    turn_params.insert(
        "input".into(),
        json!([{ "type": "text", "text": req.prompt }]),
    );
    if let Some(model) = clean_setting(req.model) {
        turn_params.insert("model".into(), Value::String(model));
    }
    if let Some(effort) = clean_setting(req.effort) {
        turn_params.insert("effort".into(), Value::String(effort));
    }
    let turn_req = json!({
        "jsonrpc": "2.0",
        "id": TURN_START_ID,
        "method": "turn/start",
        "params": Value::Object(turn_params),
    });
    if let Err(err) = write_json_line(&mut stdin, &turn_req, turn_deadline).await {
        drop(stdin);
        drop(reader);
        let _ = child.terminate().await;
        let _ = collect_stderr(stderr_task).await;
        return Err(if err.kind() == std::io::ErrorKind::TimedOut {
            RpcDriverError::TimedOut
        } else {
            RpcDriverError::TurnFailed(format!("failed sending turn/start: {err}"))
        });
    }

    // Read quotas using only the already-authorized sandbox session. A failed
    // probe must not fail, retry or delay completion of the builder turn.
    if req.managed_oauth {
        let probe = json!({
            "jsonrpc": "2.0", "id": PLAN_LIMITS_ID,
            "method": "account/rateLimits/read", "params": {}
        });
        let _ = write_json_line(&mut stdin, &probe, turn_deadline).await;
        let models = json!({
            "jsonrpc": "2.0", "id": MODEL_LIST_ID,
            "method": "model/list", "params": {}
        });
        let _ = write_json_line(&mut stdin, &models, turn_deadline).await;
    }

    // 5. Bidirectional event loop until turn completes, fails, EOF, or timeout
    let mut timed_out = false;
    let mut unexpected_eof = false;
    let mut io_failure: Option<std::io::Error> = None;

    loop {
        match read_bounded_line_until(&mut reader, turn_deadline).await {
            Ok(Some(LineRead::Line(raw_bytes))) => {
                let line = String::from_utf8_lossy(&raw_bytes);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    state.record_transcript_line(trimmed);
                    state.note_non_json_line(trimmed);
                    continue;
                };
                if req.managed_oauth && matches_response_id(&msg, MODEL_LIST_ID) {
                    if let Some(catalog) = crate::plan_limits::parse_codex_model_catalog(
                        &msg,
                        chrono::Utc::now().timestamp(),
                    ) {
                        emit_event(req, RpcTurnEvent::ModelCatalog(catalog));
                    }
                    continue;
                }
                if req.managed_oauth && matches_response_id(&msg, PLAN_LIMITS_ID) {
                    if let Some(plan) = crate::plan_limits::parse_codex_rate_limits(
                        &msg,
                        chrono::Utc::now().timestamp(),
                    ) {
                        emit_event(req, RpcTurnEvent::PlanLimits(plan));
                    }
                    continue;
                }
                state.record_transcript_line(trimmed);

                if is_server_request(&msg) {
                    if let Err(err) = handle_server_request(&mut stdin, &msg, turn_deadline).await {
                        if err.kind() == std::io::ErrorKind::TimedOut {
                            timed_out = true;
                        } else {
                            io_failure = Some(err);
                        }
                        break;
                    }
                    continue;
                }

                if matches_response_id(&msg, TURN_START_ID) {
                    if let Some(err_val) = msg.get("error").filter(|v| !v.is_null()) {
                        state.record_error(err_val, None);
                        state.turn_status = Some(RunStatus::Error);
                        break;
                    }
                    if let Some(result) = msg.get("result") {
                        state.update_settings_from_value(result);
                        if let Some(turn_obj) = result.get("turn") {
                            state.update_settings_from_value(turn_obj);
                        }
                    }
                    continue;
                }

                if handle_notification(req, &msg, &mut state) {
                    break;
                }
            }
            Ok(Some(LineRead::Truncated)) => {
                state.note_non_json_line("[codex-rpc] skipped stdout line exceeding 8 MiB limit");
            }
            Ok(Some(LineRead::Eof)) => {
                unexpected_eof = state.turn_status.is_none();
                break;
            }
            Ok(None) => {
                timed_out = true;
                break;
            }
            Err(err) => {
                io_failure = Some(err);
                break;
            }
        }
    }

    if timed_out {
        let interrupt_req = json!({
            "jsonrpc": "2.0",
            "id": TURN_INTERRUPT_ID,
            "method": "turn/interrupt",
            "params": {
                "threadId": thread_id,
            }
        });
        let write_deadline = Instant::now() + INTERRUPT_WRITE_TIMEOUT;
        let _ = write_json_line(&mut stdin, &interrupt_req, write_deadline).await;

        // Give the server up to 500ms to acknowledge turn/interrupt or exit cleanly.
        let grace_deadline = Instant::now() + INTERRUPT_GRACE;
        while Instant::now() < grace_deadline {
            match read_bounded_line_until(&mut reader, grace_deadline).await {
                Ok(Some(LineRead::Line(raw_bytes))) => {
                    let line = String::from_utf8_lossy(&raw_bytes);
                    if let Ok(msg) = serde_json::from_str::<Value>(line.trim())
                        && (matches_response_id(&msg, TURN_INTERRUPT_ID)
                            || matches!(
                                msg.get("method").and_then(Value::as_str),
                                Some("turn/completed" | "turn/failed")
                            ))
                    {
                        break;
                    }
                }
                Ok(Some(LineRead::Truncated)) => continue,
                Ok(Some(LineRead::Eof)) | Ok(None) | Err(_) => break,
            }
        }

        drop(stdin);
        drop(reader);
        let _ = child.terminate().await;
        let _ = collect_stderr(stderr_task).await;
        return Err(RpcDriverError::TimedOut);
    }

    // Normal or error termination: close stdin, terminate process group, collect stderr.
    drop(stdin);
    drop(reader);
    let _ = child.terminate().await;
    let stderr_str = collect_stderr(stderr_task).await;

    if let Some(err) = io_failure {
        return Err(RpcDriverError::Io(err));
    }

    if !state.quota_limited && cli_quota_error(AgentCli::Codex, "", &stderr_str) {
        state.quota_limited = true;
        if state.quota_reset_at.is_none() {
            state.quota_reset_at = state.last_rate_limit_reset_at;
        }
    }

    if unexpected_eof && !state.quota_limited {
        let mut msg = "codex app-server exited before turn completed".to_owned();
        if !stderr_str.trim().is_empty() {
            msg.push_str(": ");
            msg.push_str(stderr_str.trim());
        }
        return Err(RpcDriverError::TurnFailed(redact_for_req(req, msg)));
    }

    let status = state.turn_status.unwrap_or(RunStatus::Error);
    if status != RunStatus::Pass && state.quota_limited && state.quota_reset_at.is_none() {
        state.quota_reset_at = state.last_rate_limit_reset_at;
    }

    let mut raw_log = format!(
        "codex app-server thread={thread_id} status={status:?} quota_limited={}\n",
        state.quota_limited
    );
    if let Some(model) = &state.model {
        raw_log.push_str(&format!("model={model}\n"));
    }
    if let Some(effort) = &state.effort {
        raw_log.push_str(&format!("effort={effort}\n"));
    }
    for err_line in &state.errors {
        raw_log.push_str("error: ");
        raw_log.push_str(err_line);
        raw_log.push('\n');
    }
    if !stderr_str.is_empty() {
        raw_log.push_str("stderr:\n");
        raw_log.push_str(&stderr_str);
        if !stderr_str.ends_with('\n') {
            raw_log.push('\n');
        }
    }

    let transcript = (!state.transcript.is_empty()).then(|| redact_for_req(req, state.transcript));
    let last_message = redact_for_req(req, state.last_message);
    let model = state.model.map(|m| redact_for_req(req, m));
    let effort = state.effort.map(|e| redact_for_req(req, e));
    let raw_log = redact_for_req(req, raw_log);

    Ok(RpcTurnOutcome {
        status,
        last_message,
        usage: state.usage,
        model,
        effort,
        quota_limited: state.quota_limited,
        quota_reset_at: if state.quota_limited {
            state.quota_reset_at
        } else {
            None
        },
        transcript,
        raw_log,
    })
}

struct TurnState {
    last_message: String,
    usage: Option<UsageMetrics>,
    model: Option<String>,
    effort: Option<String>,
    quota_limited: bool,
    quota_reset_at: Option<i64>,
    last_rate_limit_reset_at: Option<i64>,
    turn_status: Option<RunStatus>,
    transcript: String,
    errors: Vec<String>,
}

impl TurnState {
    fn new(model: Option<&str>, effort: Option<&str>) -> Self {
        Self {
            last_message: String::new(),
            usage: None,
            model: clean_setting(model),
            effort: clean_setting(effort),
            quota_limited: false,
            quota_reset_at: None,
            last_rate_limit_reset_at: None,
            turn_status: None,
            transcript: String::new(),
            errors: Vec::new(),
        }
    }

    fn record_transcript_line(&mut self, line: &str) {
        if self.transcript.len() >= MAX_TRANSCRIPT_BYTES {
            return;
        }
        let needed = line.len() + usize::from(!self.transcript.is_empty());
        if self.transcript.len().saturating_add(needed) > MAX_TRANSCRIPT_BYTES {
            return;
        }
        if !self.transcript.is_empty() {
            self.transcript.push('\n');
        }
        self.transcript.push_str(line);
    }

    fn note_non_json_line(&mut self, line: &str) {
        if self.errors.len() < 32 {
            let clean: String = line.chars().take(512).collect();
            self.errors.push(clean);
        }
    }

    fn append_assistant_delta(&mut self, delta: &str) {
        let remaining = MAX_LAST_MESSAGE_BYTES.saturating_sub(self.last_message.len());
        if remaining == 0 {
            return;
        }
        if delta.len() <= remaining {
            self.last_message.push_str(delta);
        } else {
            let mut end = remaining;
            while end > 0 && !delta.is_char_boundary(end) {
                end -= 1;
            }
            self.last_message.push_str(&delta[..end]);
        }
    }

    fn update_settings_from_value(&mut self, value: &Value) {
        if let Some(model) = extract_model_name(value) {
            self.model = Some(model);
        }
        if let Some(effort) = extract_effort_name(value) {
            self.effort = Some(effort);
        }
    }

    fn record_error(&mut self, err_val: &Value, container: Option<&Value>) {
        let msg = extract_error_message(err_val);
        if !msg.is_empty() && self.errors.len() < 32 {
            self.errors.push(msg.clone());
        }
        let reset = extract_reset_epoch_from_value(err_val)
            .or_else(|| container.and_then(extract_reset_epoch_from_value));
        if is_codex_quota_error(err_val, container, &msg) {
            self.quota_limited = true;
            if let Some(ts) = reset.or(self.last_rate_limit_reset_at) {
                self.quota_reset_at = Some(ts);
            }
        }
    }
}

enum LineRead {
    Line(Vec<u8>),
    Truncated,
    Eof,
}

async fn drain_bounded(mut reader: impl AsyncRead + Unpin, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(n @ 1..) = reader.read(&mut buf).await {
        let remaining = max_bytes.saturating_sub(out.len());
        let take = n.min(remaining);
        if take > 0 {
            out.extend_from_slice(&buf[..take]);
        }
    }
    out
}

async fn collect_stderr(task: Option<JoinHandle<Vec<u8>>>) -> String {
    let Some(task) = task else {
        return String::new();
    };
    let abort = task.abort_handle();
    match tokio::time::timeout(STDERR_DRAIN_GRACE, task).await {
        Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        _ => {
            abort.abort();
            String::new()
        }
    }
}

async fn write_json_line(
    stdin: &mut ChildStdin,
    payload: &Value,
    deadline: Instant,
) -> Result<(), std::io::Error> {
    let mut bytes = serde_json::to_vec(payload)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    bytes.push(b'\n');

    tokio::time::timeout_at(deadline, async {
        stdin.write_all(&bytes).await?;
        stdin.flush().await
    })
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "write timed out"))?
}

async fn read_bounded_line(
    reader: &mut BufReader<ChildStdout>,
) -> Result<LineRead, std::io::Error> {
    let mut out = Vec::new();
    let mut truncated = false;

    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            if out.is_empty() && !truncated {
                return Ok(LineRead::Eof);
            }
            if truncated {
                return Ok(LineRead::Truncated);
            }
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(LineRead::Line(out));
        }

        if let Some(newline_idx) = buf.iter().position(|&b| b == b'\n') {
            let chunk = &buf[..newline_idx];
            if !truncated {
                if out.len().saturating_add(chunk.len()) > MAX_LINE_BYTES {
                    truncated = true;
                    out.clear();
                } else {
                    out.extend_from_slice(chunk);
                }
            }
            reader.consume(newline_idx + 1);
            if truncated {
                return Ok(LineRead::Truncated);
            }
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(LineRead::Line(out));
        }

        let len = buf.len();
        if !truncated {
            if out.len().saturating_add(len) > MAX_LINE_BYTES {
                truncated = true;
                out.clear();
            } else {
                out.extend_from_slice(buf);
            }
        }
        reader.consume(len);
    }
}

async fn read_bounded_line_until(
    reader: &mut BufReader<ChildStdout>,
    deadline: Instant,
) -> Result<Option<LineRead>, std::io::Error> {
    match tokio::time::timeout_at(deadline, read_bounded_line(reader)).await {
        Ok(Ok(line)) => Ok(Some(line)),
        Ok(Err(err)) => Err(err),
        Err(_) => Ok(None),
    }
}

async fn await_handshake_response(
    req: &RpcTurnRequest<'_>,
    stdin: &mut ChildStdin,
    reader: &mut BufReader<ChildStdout>,
    expected_id: i64,
    deadline: Instant,
    state: &mut TurnState,
) -> Result<Value, String> {
    loop {
        match read_bounded_line_until(reader, deadline).await {
            Ok(Some(LineRead::Line(raw_bytes))) => {
                let line = String::from_utf8_lossy(&raw_bytes);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                state.record_transcript_line(trimmed);

                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };

                if is_server_request(&msg) {
                    handle_server_request(stdin, &msg, deadline)
                        .await
                        .map_err(|err| format!("failed responding to server request: {err}"))?;
                    continue;
                }

                if matches_response_id(&msg, expected_id) {
                    if let Some(err_val) = msg.get("error").filter(|v| !v.is_null()) {
                        return Err(extract_error_message(err_val));
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }

                let _ = handle_notification(req, &msg, state);
            }
            Ok(Some(LineRead::Truncated)) => {
                return Err("handshake response exceeded 8 MiB line limit".into());
            }
            Ok(Some(LineRead::Eof)) => {
                return Err("unexpected EOF from codex app-server".into());
            }
            Ok(None) => {
                return Err("timed out waiting for codex app-server handshake".into());
            }
            Err(err) => {
                return Err(format!("stdout read error: {err}"));
            }
        }
    }
}

fn startup_err(message: String, stderr: &str) -> RpcDriverError {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        RpcDriverError::StartupUnavailable(message)
    } else {
        RpcDriverError::StartupUnavailable(format!("{message} (stderr: {trimmed})"))
    }
}

fn is_server_request(msg: &Value) -> bool {
    msg.get("id").is_some_and(|id| !id.is_null())
        && msg.get("method").and_then(Value::as_str).is_some()
}

fn matches_response_id(msg: &Value, expected_id: i64) -> bool {
    msg.get("method").is_none()
        && msg
            .get("id")
            .and_then(Value::as_i64)
            .is_some_and(|id| id == expected_id)
}

async fn handle_server_request(
    stdin: &mut ChildStdin,
    msg: &Value,
    deadline: Instant,
) -> Result<(), std::io::Error> {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let response = if APPROVAL_METHODS.contains(&method) {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "decision": "accept"
            }
        })
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": "interactive prompt not supported in headless factory turn"
            }
        })
    };
    write_json_line(stdin, &response, deadline).await
}

/// Process a JSON-RPC notification. Returns `true` when the turn has reached a terminal state.
fn handle_notification(req: &RpcTurnRequest<'_>, msg: &Value, state: &mut TurnState) -> bool {
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return false;
    };
    let params = msg.get("params").unwrap_or(&Value::Null);

    match method {
        "item/agentMessage/delta" => {
            if let Some(delta) = params
                .get("delta")
                .and_then(Value::as_str)
                .or_else(|| params.get("text").and_then(Value::as_str))
            {
                state.append_assistant_delta(delta);
                emit_event(req, RpcTurnEvent::AssistantDelta(delta.to_owned()));
            }
            false
        }
        "item/agentMessage/completed" => {
            if state.last_message.trim().is_empty()
                && let Some(text) = extract_agent_message_text(params, true)
            {
                state.append_assistant_delta(&text);
            }
            false
        }
        "item/completed" => {
            if state.last_message.trim().is_empty()
                && let Some(text) = extract_agent_message_text(params, false)
            {
                state.append_assistant_delta(&text);
            }
            false
        }
        "item/started" => {
            if let Some((tool, detail)) = extract_tool_activity(params) {
                emit_event(req, RpcTurnEvent::ToolActivity { tool, detail });
            }
            false
        }
        "thread/tokenUsage/updated" => {
            if let Some(usage) = extract_token_usage(params) {
                state.usage = Some(usage);
                emit_event(req, RpcTurnEvent::Usage(usage));
            }
            false
        }
        "account/rateLimits/updated" => {
            if req.managed_oauth
                && let Some(plan) = crate::plan_limits::parse_codex_rate_limits(
                    &json!({ "result": params }),
                    chrono::Utc::now().timestamp(),
                )
            {
                emit_event(req, RpcTurnEvent::PlanLimits(plan));
            }
            let (summary, resets_at) = extract_rate_limit_update(params);
            if let Some(ts) = resets_at {
                state.last_rate_limit_reset_at = Some(ts);
            }
            emit_event(req, RpcTurnEvent::RateLimit { summary, resets_at });
            false
        }
        "model/rerouted" => {
            if let Some(model) = extract_model_name(params) {
                state.model = Some(model.clone());
                emit_event(
                    req,
                    RpcTurnEvent::Status(format!("model rerouted: {model}")),
                );
            }
            false
        }
        "thread/settings/updated" | "turn/started" => {
            state.update_settings_from_value(params);
            if let Some(settings) = params.get("settings") {
                state.update_settings_from_value(settings);
            }
            if let Some(turn) = params.get("turn") {
                state.update_settings_from_value(turn);
            }
            false
        }
        "turn/completed" => {
            let turn = params.get("turn").unwrap_or(params);
            state.update_settings_from_value(params);
            state.update_settings_from_value(turn);
            if let Some(usage) = extract_token_usage(params).or_else(|| extract_token_usage(turn)) {
                state.usage = Some(usage);
                emit_event(req, RpcTurnEvent::Usage(usage));
            }

            let status_str = turn
                .get("status")
                .and_then(Value::as_str)
                .or_else(|| params.get("status").and_then(Value::as_str));
            let err_val = turn
                .get("error")
                .filter(|v| !v.is_null())
                .or_else(|| params.get("error").filter(|v| !v.is_null()));

            if let Some(err_val) = err_val {
                state.record_error(err_val, Some(params));
                state.turn_status = Some(RunStatus::Error);
            } else {
                match status_str {
                    Some("failed" | "error") => {
                        state.record_error(turn, Some(params));
                        state.turn_status = Some(RunStatus::Error);
                    }
                    Some("interrupted" | "cancelled" | "canceled") => {
                        state.turn_status = Some(RunStatus::Interrupted);
                    }
                    _ => {
                        state.turn_status = Some(RunStatus::Pass);
                    }
                }
            }
            true
        }
        "turn/failed" => {
            let err_val = params
                .get("error")
                .filter(|v| !v.is_null())
                .or_else(|| {
                    params
                        .get("turn")
                        .and_then(|t| t.get("error"))
                        .filter(|v| !v.is_null())
                })
                .unwrap_or(params);
            state.record_error(err_val, Some(params));
            state.turn_status = Some(RunStatus::Error);
            true
        }
        "error" => {
            let err_val = params
                .get("error")
                .filter(|v| !v.is_null())
                .unwrap_or(params);
            state.record_error(err_val, Some(params));
            let will_retry = params
                .get("willRetry")
                .or_else(|| params.get("will_retry"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if will_retry {
                let msg = extract_error_message(err_val);
                if !msg.is_empty() {
                    emit_event(
                        req,
                        RpcTurnEvent::Status(format!("retrying after error: {msg}")),
                    );
                }
                false
            } else {
                state.turn_status = Some(RunStatus::Error);
                true
            }
        }
        _ => false,
    }
}

fn clean_setting(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then(|| trimmed.to_owned())
}

fn extract_thread_id(result: &Value) -> Option<String> {
    [
        result.get("thread").and_then(|t| t.get("id")),
        result.get("threadId"),
        result.get("thread_id"),
        result.get("id"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(|s| clean_setting(Some(s)))
}

fn extract_model_name(value: &Value) -> Option<String> {
    [
        value.get("toModel"),
        value.get("newModel"),
        value.get("resolvedModel"),
        value.get("model"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(|s| clean_setting(Some(s)))
}

fn extract_effort_name(value: &Value) -> Option<String> {
    cli_reasoning_effort(value).or_else(|| {
        [
            value.get("reasoningEffort"),
            value.get("modelReasoningEffort"),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|s| clean_setting(Some(s)))
    })
}

fn extract_agent_message_text(params: &Value, is_agent_method: bool) -> Option<String> {
    if is_agent_method {
        if let Some(text) = params.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            return Some(text.to_owned());
        }
        if let Some(text) = params.get("message").and_then(Value::as_str)
            && !text.is_empty()
        {
            return Some(text.to_owned());
        }
        if let Some(text) = extract_content_array_text(params.get("content")) {
            return Some(text);
        }
    }

    let item = params.get("item")?;
    let item_type = item.get("type").and_then(Value::as_str);
    let is_agent_item = is_agent_method
        || matches!(
            item_type,
            Some("agentMessage" | "agent_message" | "message")
        )
        || item.get("role").and_then(Value::as_str) == Some("assistant");
    if !is_agent_item {
        return None;
    }

    item.get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| extract_content_array_text(item.get("content")))
        .or_else(|| {
            item.get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
}

fn extract_content_array_text(value: Option<&Value>) -> Option<String> {
    let items = value?.as_array()?;
    let mut joined = String::new();
    for entry in items {
        if let Some(text) = entry.get("text").and_then(Value::as_str) {
            joined.push_str(text);
        }
    }
    (!joined.is_empty()).then_some(joined)
}

fn extract_tool_activity(params: &Value) -> Option<(String, Option<String>)> {
    let item = params
        .get("item")
        .filter(|v| v.is_object())
        .unwrap_or(params);
    let item_type = item.get("type").and_then(Value::as_str);

    if matches!(
        item_type,
        Some("agentMessage" | "agent_message" | "userMessage" | "user_message" | "reasoning")
    ) {
        return None;
    }

    match item_type {
        Some("commandExecution" | "command_execution") => {
            let detail = extract_command_detail(item);
            Some(("command".to_owned(), detail))
        }
        Some("fileChange" | "file_change") => {
            let detail = extract_file_change_detail(item);
            Some(("file_change".to_owned(), detail))
        }
        Some("mcpToolCall" | "mcp_tool_call") => {
            let tool = item
                .get("tool")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("mcp_tool")
                .to_owned();
            let detail = item
                .get("server")
                .or_else(|| item.get("detail"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some((tool, detail))
        }
        Some("webSearch" | "web_search") => {
            let detail = item
                .get("query")
                .or_else(|| item.get("detail"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            Some(("web_search".to_owned(), detail))
        }
        _ => {
            let tool = item
                .get("tool")
                .or_else(|| item.get("name"))
                .or(item.get("type"))
                .and_then(Value::as_str)?;
            let detail = item
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| extract_command_detail(item))
                .or_else(|| extract_file_change_detail(item));
            Some((tool.to_owned(), detail))
        }
    }
}

fn extract_command_detail(item: &Value) -> Option<String> {
    if let Some(cmd) = item.get("command").and_then(Value::as_str)
        && !cmd.trim().is_empty()
    {
        return Some(cmd.to_owned());
    }
    if let Some(parts) = item.get("command").and_then(Value::as_array) {
        let joined: Vec<&str> = parts.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            return Some(joined.join(" "));
        }
    }
    item.get("parsedCmd")
        .or_else(|| item.get("detail"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn extract_file_change_detail(item: &Value) -> Option<String> {
    if let Some(path) = item.get("path").and_then(Value::as_str)
        && !path.trim().is_empty()
    {
        return Some(path.to_owned());
    }
    if let Some(changes) = item.get("changes").and_then(Value::as_array) {
        let paths: Vec<&str> = changes
            .iter()
            .filter_map(|c| c.get("path").and_then(Value::as_str))
            .take(3)
            .collect();
        if !paths.is_empty() {
            return Some(paths.join(", "));
        }
    }
    item.get("detail")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}

fn read_u64_field(obj: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| obj.get(*key)?.as_u64())
}

fn extract_token_usage(params: &Value) -> Option<UsageMetrics> {
    let candidates = [
        params.get("tokenUsage").and_then(|u| u.get("total")),
        params.get("token_usage").and_then(|u| u.get("total")),
        params.get("tokenUsage").and_then(|u| u.get("last")),
        params.get("token_usage").and_then(|u| u.get("last")),
        params.get("tokenUsage"),
        params.get("token_usage"),
        params.get("usage"),
        Some(params),
    ];

    let obj = candidates.into_iter().flatten().find(|v| {
        v.is_object()
            && (v.get("inputTokens").is_some()
                || v.get("input_tokens").is_some()
                || v.get("outputTokens").is_some()
                || v.get("output_tokens").is_some())
    })?;

    let input_tokens = read_u64_field(obj, &["inputTokens", "input_tokens"]).unwrap_or(0);
    let cached_input_tokens = read_u64_field(obj, &["cachedInputTokens", "cached_input_tokens"])
        .or_else(|| {
            obj.get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0)
        .min(input_tokens);
    let raw_output = read_u64_field(obj, &["outputTokens", "output_tokens"]).unwrap_or(0);
    let reasoning_output =
        read_u64_field(obj, &["reasoningOutputTokens", "reasoning_output_tokens"]).unwrap_or(0);
    let total_tokens = read_u64_field(obj, &["totalTokens", "total_tokens"]);

    // Follow Codex / `factory-core/src/cli_usage.rs` convention: OpenAI Responses API
    // `outputTokens` normally includes `reasoningOutputTokens` (`totalTokens == input + output`).
    // If a payload explicitly reports `totalTokens == input + output + reasoning`, sum them so
    // non-overlapping reasoning tokens are not dropped.
    let output_tokens = if reasoning_output > 0
        && total_tokens
            == input_tokens
                .checked_add(raw_output)
                .and_then(|v| v.checked_add(reasoning_output))
    {
        raw_output.saturating_add(reasoning_output)
    } else if raw_output == 0 && reasoning_output > 0 {
        reasoning_output
    } else {
        raw_output
    };

    let cost_usd = obj
        .get("costUsd")
        .or_else(|| obj.get("cost_usd"))
        .or_else(|| params.get("costUsd"))
        .or_else(|| params.get("cost_usd"))
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0)
        .unwrap_or(0.0);

    Some(UsageMetrics {
        cost_usd,
        input_tokens,
        cached_input_tokens,
        output_tokens,
    })
}

fn parse_reset_epoch(value: Option<&Value>) -> Option<i64> {
    let val = value?;
    if let Some(n) = val.as_i64() {
        if n <= 0 {
            return None;
        }
        // Normalize Unix milliseconds to Unix seconds if needed.
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    if let Some(n) = val.as_f64() {
        if !n.is_finite() || n <= 0.0 || n > i64::MAX as f64 {
            return None;
        }
        let n = n as i64;
        return Some(if n > 10_000_000_000 { n / 1000 } else { n });
    }
    if let Some(s) = val.as_str()
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
    {
        let ts = dt.timestamp();
        return (ts > 0).then_some(ts);
    }
    None
}

fn extract_reset_epoch_from_value(value: &Value) -> Option<i64> {
    [
        value.get("resetsAt"),
        value.get("resets_at"),
        value
            .get("additionalDetails")
            .and_then(|d| d.get("resetsAt").or_else(|| d.get("resets_at"))),
        value
            .get("data")
            .and_then(|d| d.get("resetsAt").or_else(|| d.get("resets_at"))),
        value
            .get("rateLimits")
            .and_then(|r| r.get("primary"))
            .and_then(|p| p.get("resetsAt").or_else(|| p.get("resets_at"))),
        value
            .get("rateLimits")
            .and_then(|r| r.get("secondary"))
            .and_then(|p| p.get("resetsAt").or_else(|| p.get("resets_at"))),
        value
            .get("rateLimits")
            .and_then(|r| r.get("resetsAt").or_else(|| r.get("resets_at"))),
        value
            .get("primary")
            .and_then(|p| p.get("resetsAt").or_else(|| p.get("resets_at"))),
        value
            .get("secondary")
            .and_then(|p| p.get("resetsAt").or_else(|| p.get("resets_at"))),
    ]
    .into_iter()
    .find_map(parse_reset_epoch)
}

fn extract_rate_limit_update(params: &Value) -> (String, Option<i64>) {
    let resets_at = extract_reset_epoch_from_value(params);

    if let Some(summary) = params
        .get("summary")
        .or_else(|| params.get("message"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return (summary.to_owned(), resets_at);
    }

    let rl = params.get("rateLimits").unwrap_or(params);
    let mut parts = Vec::new();
    if let Some(name) = rl
        .get("limitName")
        .or_else(|| rl.get("limitId"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        parts.push(name.to_owned());
    }
    if let Some(pct) = rl
        .get("primary")
        .and_then(|p| p.get("usedPercent").or_else(|| p.get("used_percent")))
        .and_then(Value::as_f64)
    {
        parts.push(format!("primary={pct:.0}%"));
    }
    if let Some(pct) = rl
        .get("secondary")
        .and_then(|p| p.get("usedPercent").or_else(|| p.get("used_percent")))
        .and_then(Value::as_f64)
    {
        parts.push(format!("secondary={pct:.0}%"));
    }

    let summary = if parts.is_empty() {
        "codex rate limits updated".to_owned()
    } else {
        parts.join(" ")
    };
    (summary, resets_at)
}

fn extract_error_message(err_val: &Value) -> String {
    if let Some(s) = err_val.as_str() {
        return s.to_owned();
    }
    if let Some(msg) = err_val.get("message").and_then(Value::as_str) {
        return msg.to_owned();
    }
    if let Some(msg) = err_val
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return msg.to_owned();
    }
    if err_val.is_null() {
        String::new()
    } else {
        err_val.to_string()
    }
}

fn is_codex_quota_error(err_val: &Value, container: Option<&Value>, message: &str) -> bool {
    if provider_quota_error(err_val) || container.is_some_and(provider_quota_error) {
        return true;
    }

    // Bridge JSON-RPC error payload into `factory_core::cli_quota_error` so shared Codex
    // quota heuristics stay the single source of truth.
    let synthetic = json!({
        "type": "turn.failed",
        "error": err_val,
    })
    .to_string();
    if cli_quota_error(AgentCli::Codex, &synthetic, message) {
        return true;
    }

    let status_is_429 = |v: &Value| {
        v.get("httpStatusCode").and_then(Value::as_u64) == Some(429)
            || v.get("statusCode").and_then(Value::as_u64) == Some(429)
            || v.get("status").and_then(Value::as_u64) == Some(429)
            || v.get("code").and_then(Value::as_i64) == Some(429)
    };
    if status_is_429(err_val) || container.is_some_and(status_is_429) {
        return true;
    }

    if let Some(info) = err_val.get("codexErrorInfo") {
        if let Some(s) = info.as_str()
            && matches!(
                s.to_ascii_lowercase().as_str(),
                "usagelimitexceeded"
                    | "usage_limit_exceeded"
                    | "usagelimitreached"
                    | "usage_limit_reached"
                    | "ratelimitexceeded"
                    | "rate_limit_exceeded"
                    | "insufficientquota"
                    | "insufficient_quota"
            )
        {
            return true;
        }
        if info.is_object()
            && info
                .as_object()
                .is_some_and(|map| map.values().any(status_is_429))
        {
            return true;
        }
    }

    let lower = message.to_ascii_lowercase();
    lower.contains("http 429")
        || lower.contains("status 429")
        || lower.contains("too many requests")
        || lower.contains("rate limit")
        || lower.contains("usage limit")
        || lower.contains("quota exceeded")
        || lower.contains("insufficient_quota")
}

fn redact_for_req(req: &RpcTurnRequest<'_>, mut text: String) -> String {
    for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "FACTORY_PROXY_NONCE"] {
        if let Some(secret) = req.env.get(key).filter(|s| !s.is_empty()) {
            text = text.replace(secret.as_str(), "[redacted]");
        }
    }
    if let Some(nonce) = req.mcp_nonce.filter(|s| !s.is_empty()) {
        text = text.replace(nonce, "[redacted]");
    }
    text
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use factory_core::{SandboxNetwork, SandboxPolicy, SandboxSpec};
    use factory_sandbox::{SandboxedChild, spawn_sandboxed_process};
    use std::{
        collections::BTreeMap,
        os::unix::fs::PermissionsExt,
        path::Path,
        sync::{Arc, Mutex},
    };

    #[derive(Clone)]
    struct RecordedSpawn {
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        env: BTreeMap<String, String>,
        sandbox_mode: SandboxMode,
    }

    struct MockLauncher {
        script_path: PathBuf,
        recorded: Arc<Mutex<Vec<RecordedSpawn>>>,
        forced_error: Option<fn() -> SandboxError>,
    }

    impl MockLauncher {
        fn with_script(
            dir: &Path,
            name: &str,
            body: &str,
        ) -> (Self, Arc<Mutex<Vec<RecordedSpawn>>>) {
            let script_path = dir.join(name);
            let content = format!("#!/bin/sh\nset -eu\n{body}\n");
            std::fs::write(&script_path, content).expect("write mock script");
            std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod mock script");
            let recorded = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    script_path,
                    recorded: Arc::clone(&recorded),
                    forced_error: None,
                },
                recorded,
            )
        }

        fn with_error(factory: fn() -> SandboxError) -> Self {
            Self {
                script_path: PathBuf::new(),
                recorded: Arc::new(Mutex::new(Vec::new())),
                forced_error: Some(factory),
            }
        }
    }

    impl RpcProcessLauncher for MockLauncher {
        fn spawn(
            &self,
            spec: &SandboxSpec,
            command: &SandboxedCommand,
        ) -> Result<SandboxedChild, SandboxError> {
            self.recorded
                .lock()
                .expect("lock recorded")
                .push(RecordedSpawn {
                    program: command.program.clone(),
                    args: command.args.clone(),
                    cwd: command.cwd.clone(),
                    env: command.env.clone(),
                    sandbox_mode: spec.policy.mode,
                });
            if let Some(make_err) = self.forced_error {
                return Err(make_err());
            }
            let disabled_spec = SandboxSpec {
                worktree: spec.worktree.clone(),
                policy: SandboxPolicy {
                    mode: SandboxMode::Disabled,
                    readable: Vec::new(),
                    writable: Vec::new(),
                    deny_read: Vec::new(),
                    deny_write: Vec::new(),
                    network: SandboxNetwork::Denied,
                },
            };
            let mock_cmd = SandboxedCommand {
                program: PathBuf::from("/bin/sh"),
                args: vec![self.script_path.to_string_lossy().into_owned()],
                cwd: command.cwd.clone(),
                env: command.env.clone(),
                stdin: None,
                timeout: command.timeout,
            };
            spawn_sandboxed_process(&disabled_spec, &mock_cmd)
        }
    }

    fn test_spec(worktree: &Path, mode: SandboxMode) -> SandboxSpec {
        SandboxSpec {
            worktree: worktree.to_path_buf(),
            policy: SandboxPolicy {
                mode,
                readable: Vec::new(),
                writable: Vec::new(),
                deny_read: Vec::new(),
                deny_write: Vec::new(),
                network: SandboxNetwork::Denied,
            },
        }
    }

    fn base_env() -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if let Ok(path) = std::env::var("PATH") {
            env.insert("PATH".into(), path);
        }
        env
    }

    #[tokio::test]
    async fn happy_path_full_protocol_exchange() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&worktree).expect("create worktree");
        let received_log = tmp.path().join("received.jsonl");

        let script = format!(
            r#"
LOG="{log}"
echo "codex server stderr ready" >&2

read -r line1
echo "$line1" >> "$LOG"
echo '{{"jsonrpc":"2.0","id":1,"result":{{"userAgent":"codex-test"}}}}'

read -r line2
echo "$line2" >> "$LOG"

read -r line3
echo "$line3" >> "$LOG"
echo '{{"jsonrpc":"2.0","id":2,"result":{{"thread":{{"id":"thr_abc123","model":"gpt-5.3-codex"}}}}}}'

read -r line4
echo "$line4" >> "$LOG"
echo '{{"jsonrpc":"2.0","id":3,"result":{{"turn":{{"id":"turn_1","status":"inProgress"}}}}}}'
echo '{{"jsonrpc":"2.0","method":"item/started","params":{{"item":{{"type":"commandExecution","command":"cargo test"}}}}}}'
echo '{{"jsonrpc":"2.0","id":42,"method":"item/commandExecution/requestApproval","params":{{"command":"cargo test"}}}}'

read -r approval_resp
echo "$approval_resp" >> "$LOG"

echo '{{"jsonrpc":"2.0","id":43,"method":"item/tool/requestUserInput","params":{{"prompt":"confirm?"}}}}'
read -r unsupported_resp
echo "$unsupported_resp" >> "$LOG"

echo '{{"jsonrpc":"2.0","method":"model/rerouted","params":{{"toModel":"gpt-5.4-codex"}}}}'
echo '{{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{{"delta":"Fixed the bug "}}}}'
echo '{{"jsonrpc":"2.0","method":"item/agentMessage/delta","params":{{"delta":"and verified tests."}}}}'
echo '{{"jsonrpc":"2.0","method":"thread/tokenUsage/updated","params":{{"tokenUsage":{{"total":{{"inputTokens":1200,"cachedInputTokens":400,"outputTokens":350,"reasoningOutputTokens":100,"totalTokens":1550}}}}}}}}'
echo '{{"jsonrpc":"2.0","method":"account/rateLimits/updated","params":{{"rateLimits":{{"limitName":"codex","primary":{{"usedPercent":42,"resetsAt":1796888292}}}}}}}}'
echo '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"threadId":"thr_abc123","turn":{{"id":"turn_1","status":"completed"}}}}}}'
sleep 5
"#,
            log = received_log.display()
        );

        let (launcher, recorded) = MockLauncher::with_script(tmp.path(), "mock-codex.sh", &script);
        let events: Arc<Mutex<Vec<RpcTurnEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_sink = Arc::clone(&events);
        let spec = test_spec(&worktree, SandboxMode::Strict);
        let env = base_env();
        let extra = vec!["-c".to_owned(), "foo=bar".to_owned()];

        let req = RpcTurnRequest {
            cli: AgentCli::Codex,
            prompt: "fix the parser bug",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &extra,
            model: Some("gpt-5.3-codex"),
            effort: Some("high"),
            managed_oauth: false,
            pooled_file_auth: true,
            timeout: Duration::from_secs(10),
            max_budget_usd: Some(2.0),
            mcp_url: None,
            mcp_nonce: None,
            event_sink: Some(Arc::new(move |ev| {
                events_sink.lock().expect("lock events").push(ev);
            })),
        };

        let outcome = run_turn(&req, &launcher)
            .await
            .expect("happy path succeeds");

        // Verify spawn arguments & environment
        let spawns = recorded.lock().expect("lock recorded");
        assert_eq!(spawns.len(), 1);
        assert_eq!(spawns[0].cwd, worktree);
        assert!(
            spawns[0]
                .program
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("codex"))
        );
        assert_eq!(spawns[0].sandbox_mode, SandboxMode::Strict);
        assert_eq!(
            spawns[0].args,
            vec![
                "app-server",
                "-c",
                "thread_unload_delay_secs=0",
                "-c",
                "cli_auth_credentials_store=\"file\"",
                "-c",
                "foo=bar",
            ]
        );
        assert_eq!(
            spawns[0]
                .env
                .get("CODEX_INTERNAL_ORIGINATOR_OVERRIDE")
                .map(String::as_str),
            Some("Factory")
        );

        // Verify exact messages received by mock server
        let sent_lines: Vec<Value> = std::fs::read_to_string(&received_log)
            .expect("read received log")
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).expect("valid json line"))
            .collect();
        assert_eq!(sent_lines.len(), 6);
        assert_eq!(sent_lines[0]["method"], "initialize");
        assert_eq!(sent_lines[0]["id"], 1);
        assert_eq!(sent_lines[0]["params"]["clientInfo"]["name"], "factory");
        assert_eq!(
            sent_lines[0]["params"]["capabilities"]["experimentalApi"],
            true
        );
        assert_eq!(
            sent_lines[0]["params"]["capabilities"]["optOutNotificationMethods"],
            json!(["turn/diff/updated"])
        );
        assert_eq!(sent_lines[1]["method"], "initialized");
        assert_eq!(sent_lines[2]["method"], "thread/start");
        assert_eq!(sent_lines[2]["params"]["approvalPolicy"], "never");
        assert_eq!(sent_lines[2]["params"]["sandbox"], "danger-full-access");
        assert_eq!(sent_lines[2]["params"]["model"], "gpt-5.3-codex");
        assert_eq!(sent_lines[3]["method"], "turn/start");
        assert_eq!(sent_lines[3]["params"]["threadId"], "thr_abc123");
        assert_eq!(
            sent_lines[3]["params"]["input"],
            json!([{"type": "text", "text": "fix the parser bug"}])
        );
        assert_eq!(sent_lines[3]["params"]["effort"], "high");
        // Approval response
        assert_eq!(sent_lines[4]["id"], 42);
        assert_eq!(sent_lines[4]["result"]["decision"], "accept");
        // Unsupported server request response
        assert_eq!(sent_lines[5]["id"], 43);
        assert_eq!(sent_lines[5]["error"]["code"], -32601);

        // Verify outcome
        assert_eq!(outcome.status, RunStatus::Pass);
        assert_eq!(outcome.last_message, "Fixed the bug and verified tests.");
        assert_eq!(outcome.model.as_deref(), Some("gpt-5.4-codex"));
        assert_eq!(outcome.effort.as_deref(), Some("high"));
        assert!(!outcome.quota_limited);
        assert_eq!(outcome.quota_reset_at, None);
        assert_eq!(
            outcome.usage,
            Some(UsageMetrics {
                cost_usd: 0.0,
                input_tokens: 1200,
                cached_input_tokens: 400,
                output_tokens: 350,
            })
        );
        assert!(outcome.transcript.is_some());
        assert!(outcome.raw_log.contains("codex server stderr ready"));

        // Verify emitted RpcTurnEvents
        let captured = events.lock().expect("lock events");
        assert!(captured.iter().any(|e| matches!(
            e,
            RpcTurnEvent::Status(s) if s == "codex app-server thread started"
        )));
        assert!(captured.iter().any(|e| matches!(
            e,
            RpcTurnEvent::ToolActivity { tool, detail }
                if tool == "command" && detail.as_deref() == Some("cargo test")
        )));
        assert!(captured.iter().any(|e| matches!(
            e,
            RpcTurnEvent::AssistantDelta(d) if d == "Fixed the bug "
        )));
        assert!(captured.iter().any(|e| matches!(
            e,
            RpcTurnEvent::Usage(u) if u.input_tokens == 1200 && u.cached_input_tokens == 400 && u.output_tokens == 350
        )));
        assert!(captured.iter().any(|e| matches!(
            e,
            RpcTurnEvent::RateLimit {
                resets_at: Some(1_796_888_292),
                ..
            }
        )));
    }

    #[tokio::test]
    async fn startup_failures_return_fallback_eligible_and_preserve_sandbox_errors() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&worktree).expect("create worktree");
        let spec = test_spec(&worktree, SandboxMode::Strict);
        let env = base_env();

        let make_req = || RpcTurnRequest {
            cli: AgentCli::Codex,
            prompt: "hello",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: false,
            pooled_file_auth: false,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        // 1. JSON-RPC error during initialize
        let (err_launcher, _) = MockLauncher::with_script(
            tmp.path(),
            "init-err.sh",
            r#"
read -r _
echo '{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"unsupported protocol"}}'
"#,
        );
        let err = run_turn(&make_req(), &err_launcher)
            .await
            .expect_err("initialize error must fail");
        assert!(matches!(err, RpcDriverError::StartupUnavailable(_)));
        assert!(err.is_fallback_eligible());

        // 2. Immediate EOF before initialize response
        let (eof_launcher, _) = MockLauncher::with_script(tmp.path(), "eof.sh", "exit 1");
        let err = run_turn(&make_req(), &eof_launcher)
            .await
            .expect_err("immediate EOF must fail");
        assert!(matches!(err, RpcDriverError::StartupUnavailable(_)));
        assert!(err.is_fallback_eligible());

        // 3. SandboxError::Io maps to StartupUnavailable (fallback eligible)
        let io_launcher = MockLauncher::with_error(|| {
            SandboxError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "codex not found",
            ))
        });
        let err = run_turn(&make_req(), &io_launcher)
            .await
            .expect_err("spawn NotFound must fail");
        assert!(matches!(err, RpcDriverError::StartupUnavailable(_)));
        assert!(err.is_fallback_eligible());

        // 4. SandboxError::Policy is preserved as RpcDriverError::Sandbox (NEVER fallback!)
        let policy_launcher =
            MockLauncher::with_error(|| SandboxError::Policy("strict sandbox denied".into()));
        let err = run_turn(&make_req(), &policy_launcher)
            .await
            .expect_err("sandbox policy error must fail");
        assert!(matches!(
            err,
            RpcDriverError::Sandbox(SandboxError::Policy(_))
        ));
        assert!(!err.is_fallback_eligible());
    }

    #[tokio::test]
    async fn quota_error_sets_quota_limited_and_reset_at() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&worktree).expect("create worktree");

        let script = r#"
read -r _
echo '{"jsonrpc":"2.0","id":1,"result":{}}'
read -r _
read -r _
echo '{"jsonrpc":"2.0","id":2,"result":{"threadId":"thr_quota"}}'
read -r _
echo '{"jsonrpc":"2.0","id":3,"result":{"turn":{"id":"t1"}}}'
echo '{"jsonrpc":"2.0","method":"turn/failed","params":{"threadId":"thr_quota","error":{"status":429,"code":"rate_limit_exceeded","message":"HTTP 429 Rate limit exceeded","resetsAt":1796888292}}}'
"#;
        let (launcher, _) = MockLauncher::with_script(tmp.path(), "quota.sh", script);
        let spec = test_spec(&worktree, SandboxMode::Strict);
        let env = base_env();
        let req = RpcTurnRequest {
            cli: AgentCli::Codex,
            prompt: "implement feature",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            pooled_file_auth: true,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        let outcome = run_turn(&req, &launcher)
            .await
            .expect("quota failure returns typed outcome");
        assert_eq!(outcome.status, RunStatus::Error);
        assert!(outcome.quota_limited);
        assert_eq!(outcome.quota_reset_at, Some(1_796_888_292));
    }

    #[tokio::test]
    async fn timeout_sends_turn_interrupt_and_reaps_process_group() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&worktree).expect("create worktree");
        let interrupt_file = tmp.path().join("interrupt.jsonl");
        let child_pid_file = tmp.path().join("sleeper.pid");

        let script = format!(
            r#"
read -r _
echo '{{"jsonrpc":"2.0","id":1,"result":{{}}}}'
read -r _
read -r _
echo '{{"jsonrpc":"2.0","id":2,"result":{{"threadId":"thr_timeout"}}}}'
read -r _
echo '{{"jsonrpc":"2.0","id":3,"result":{{"turn":{{"id":"t1"}}}}}}'

sleep 60 </dev/null >/dev/null 2>&1 &
echo $! > "{pid_file}"

if read -r interrupt_line; then
    echo "$interrupt_line" > "{int_file}"
    echo '{{"jsonrpc":"2.0","id":99,"result":{{}}}}'
fi
sleep 60
"#,
            pid_file = child_pid_file.display(),
            int_file = interrupt_file.display(),
        );
        let (launcher, _) = MockLauncher::with_script(tmp.path(), "timeout.sh", &script);
        let spec = test_spec(&worktree, SandboxMode::Strict);
        let env = base_env();
        let req = RpcTurnRequest {
            cli: AgentCli::Codex,
            prompt: "hang forever",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: false,
            pooled_file_auth: false,
            timeout: Duration::from_secs(2),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        let err = run_turn(&req, &launcher)
            .await
            .expect_err("hung turn must time out");
        assert!(
            matches!(err, RpcDriverError::TimedOut),
            "expected TimedOut, got: {err:?}"
        );
        assert!(!err.is_fallback_eligible());

        // Verify turn/interrupt was delivered
        let interrupt_raw =
            std::fs::read_to_string(&interrupt_file).expect("interrupt should be recorded");
        let interrupt_msg: Value =
            serde_json::from_str(interrupt_raw.trim()).expect("valid interrupt json");
        assert_eq!(interrupt_msg["id"], 99);
        assert_eq!(interrupt_msg["method"], "turn/interrupt");
        assert_eq!(interrupt_msg["params"]["threadId"], "thr_timeout");

        // Verify background descendant process in process group was reaped
        let pid: i32 = std::fs::read_to_string(&child_pid_file)
            .expect("read sleeper pid")
            .trim()
            .parse()
            .expect("valid pid");
        // Allow brief kernel reap settling
        let mut reaped = false;
        for _ in 0..100 {
            // SAFETY: signal 0 only checks process existence.
            if unsafe { libc::kill(pid, 0) } != 0 {
                reaped = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(reaped, "descendant pid {pid} should be reaped on timeout");
    }

    #[tokio::test]
    async fn disabled_sandbox_uses_workspace_write_and_captures_completed_message() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("wt");
        std::fs::create_dir_all(&worktree).expect("create worktree");
        let received_log = tmp.path().join("received.jsonl");

        let script = format!(
            r#"
LOG="{log}"
read -r _
echo '{{"jsonrpc":"2.0","id":1,"result":{{}}}}'
read -r _
read -r thread_start
echo "$thread_start" >> "$LOG"
echo '{{"jsonrpc":"2.0","id":2,"result":{{"id":"thr_disabled"}}}}'
read -r _
echo '{{"jsonrpc":"2.0","id":3,"result":{{}}}}'
echo '{{"jsonrpc":"2.0","method":"item/completed","params":{{"item":{{"type":"agentMessage","text":"Fallback final message"}}}}}}'
echo '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"status":"completed"}}}}'
"#,
            log = received_log.display()
        );
        let (launcher, recorded) =
            MockLauncher::with_script(tmp.path(), "disabled-sandbox.sh", &script);
        let spec = test_spec(&worktree, SandboxMode::Disabled);
        let env = base_env();
        let req = RpcTurnRequest {
            cli: AgentCli::Codex,
            prompt: "quick check",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            pooled_file_auth: true,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        let outcome = run_turn(&req, &launcher).await.expect("turn succeeds");
        assert_eq!(outcome.status, RunStatus::Pass);
        assert_eq!(outcome.last_message, "Fallback final message");

        // managed_oauth == true must NOT add cli_auth_credentials_store="file"
        let spawns = recorded.lock().expect("lock recorded");
        assert!(
            !spawns[0]
                .args
                .iter()
                .any(|a| a.contains("cli_auth_credentials_store"))
        );

        let thread_start: Value = serde_json::from_str(
            std::fs::read_to_string(&received_log)
                .expect("read log")
                .trim(),
        )
        .expect("valid json");
        assert_eq!(thread_start["params"]["sandbox"], "workspace-write");
        assert!(thread_start["params"].get("model").is_none());
    }
}
