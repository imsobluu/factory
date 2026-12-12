//! Native Rust bidirectional NDJSON driver for Claude CLI (`claude -p --input-format stream-json
//! --output-format stream-json`), adapted from T3 Code Nightly (`ClaudeAdapterV2.ts` /
//! `claudeUsageLimits.ts`) and executed inside Factory's fail-closed OS sandbox.

use super::{
    RpcDriverError, RpcProcessLauncher, RpcTurnEvent, RpcTurnOutcome, RpcTurnRequest, emit_event,
    sanitize_event_text,
};
use factory_core::{
    AgentCli, RunStatus, SandboxError, SandboxedCommand, UsageMetrics, claude_cli_telemetry,
    cli_quota_error,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    task::JoinHandle,
};

const ALLOWED_TOOLS: &[&str] = &["Read", "Edit", "Write", "MultiEdit", "Glob", "Grep", "Bash"];

const BASE_ARGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--permission-mode",
    "acceptEdits",
    "--permission-prompts",
    "none",
    "--no-session-persistence",
    "--allowedTools",
    "Read,Edit,Write,MultiEdit,Glob,Grep,Bash",
];

const STRIP_ENV_VARS: &[&str] = &["CLAUDECODE", "CLAUDE_CODE_SSE_PORT", "ELECTRON_RUN_AS_NODE"];

const INIT_REQUEST_ID: &str = "init-1";
const PLAN_LIMITS_ID: &str = "factory-plan-limits";
const INTERRUPT_REQUEST_ID: &str = "int-1";

const MAX_STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const INTERRUPT_WRITE_TIMEOUT: Duration = Duration::from_millis(200);
const INTERRUPT_GRACE: Duration = Duration::from_millis(500);
const STDERR_DRAIN_GRACE: Duration = Duration::from_secs(1);

const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 256 * 1024;
const MAX_RAW_LOG_BYTES: usize = 512 * 1024;
const MAX_ACCUMULATED_TEXT_BYTES: usize = 2 * 1024 * 1024;

enum ReadLineOutcome {
    Eof,
    Line(String),
    TooLong,
}

pub async fn run_turn(
    req: &RpcTurnRequest<'_>,
    launcher: &dyn RpcProcessLauncher,
) -> Result<RpcTurnOutcome, RpcDriverError> {
    let command = build_command(req);
    let mut raw_log = String::new();
    append_bounded(
        &mut raw_log,
        &format!("{} {:?}\n", command.program.display(), command.args),
        MAX_RAW_LOG_BYTES,
    );

    let mut child = launcher
        .spawn(req.spec, &command)
        .map_err(|err| match err {
            SandboxError::Io(io_err) => RpcDriverError::StartupUnavailable(format!(
                "failed to spawn claude stream-json process: {io_err}"
            )),
            other => RpcDriverError::Sandbox(other),
        })?;

    let stderr_task = child
        .stderr
        .take()
        .map(|pipe| tokio::spawn(drain_bounded(pipe, MAX_STDERR_BYTES)));

    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.terminate().await;
        let _ = collect_stderr(stderr_task).await;
        return Err(RpcDriverError::StartupUnavailable(
            "claude stream-json child missing stdio pipes".into(),
        ));
    };

    let mut reader = BufReader::new(stdout);
    let mut transcript = String::new();
    let mut transcript_truncated = false;
    let mut active_model: Option<String> = None;

    let turn_deadline = Instant::now() + req.timeout;
    let startup_timeout = req.timeout.min(MAX_STARTUP_TIMEOUT);
    let startup_deadline = Instant::now() + startup_timeout;

    // 1. Handshake (`initialize` control request).
    let init_request = json!({
        "type": "control_request",
        "request_id": INIT_REQUEST_ID,
        "request": {
            "subtype": "initialize"
        }
    });
    if let Err(err) = write_ndjson(&mut stdin, &init_request).await {
        drop(stdin);
        let _ = child.terminate().await;
        let stderr_text = collect_stderr(stderr_task).await;
        return Err(RpcDriverError::StartupUnavailable(format_startup_error(
            &format!("failed to send initialize request: {err}"),
            &stderr_text,
        )));
    }

    loop {
        let Some(remaining) = startup_deadline.checked_duration_since(Instant::now()) else {
            drop(stdin);
            let _ = child.terminate().await;
            let stderr_text = collect_stderr(stderr_task).await;
            return Err(RpcDriverError::StartupUnavailable(format_startup_error(
                "claude stream-json initialize timed out",
                &stderr_text,
            )));
        };

        let read_res =
            tokio::time::timeout(remaining, read_bounded_line(&mut reader, MAX_LINE_BYTES)).await;

        let line = match read_res {
            Err(_) => {
                drop(stdin);
                let _ = child.terminate().await;
                let stderr_text = collect_stderr(stderr_task).await;
                return Err(RpcDriverError::StartupUnavailable(format_startup_error(
                    "claude stream-json initialize timed out",
                    &stderr_text,
                )));
            }
            Ok(Err(io_err)) => {
                drop(stdin);
                let _ = child.terminate().await;
                let stderr_text = collect_stderr(stderr_task).await;
                return Err(RpcDriverError::StartupUnavailable(format_startup_error(
                    &format!("I/O error during claude initialize: {io_err}"),
                    &stderr_text,
                )));
            }
            Ok(Ok(ReadLineOutcome::Eof)) => {
                drop(stdin);
                let _ = child.terminate().await;
                let stderr_text = collect_stderr(stderr_task).await;
                return Err(RpcDriverError::StartupUnavailable(format_startup_error(
                    "claude stream-json exited before initialize completed",
                    &stderr_text,
                )));
            }
            Ok(Ok(ReadLineOutcome::TooLong)) => {
                append_bounded(
                    &mut raw_log,
                    "[rpc] skipped oversized NDJSON line during initialize\n",
                    MAX_RAW_LOG_BYTES,
                );
                continue;
            }
            Ok(Ok(ReadLineOutcome::Line(line))) => line,
        };

        if line.trim().is_empty() {
            continue;
        }
        append_transcript_line(&mut transcript, &line, &mut transcript_truncated);

        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            append_bounded(
                &mut raw_log,
                &format!("[init-non-json] {}\n", sanitize_event_text(&line, 240)),
                MAX_RAW_LOG_BYTES,
            );
            continue;
        };

        match value.get("type").and_then(Value::as_str) {
            Some("control_response") => {
                let resp = value.get("response");
                let req_id = resp
                    .and_then(|r| r.get("request_id"))
                    .or_else(|| value.get("request_id"))
                    .and_then(Value::as_str);
                if req_id != Some(INIT_REQUEST_ID) {
                    continue;
                }
                let subtype = resp
                    .and_then(|r| r.get("subtype"))
                    .or_else(|| value.get("subtype"))
                    .and_then(Value::as_str);
                if subtype == Some("error") {
                    let reason = resp
                        .and_then(|r| r.get("error"))
                        .or_else(|| value.get("error"))
                        .and_then(|e| {
                            e.as_str().map(str::to_owned).or_else(|| {
                                e.get("message").and_then(Value::as_str).map(str::to_owned)
                            })
                        })
                        .unwrap_or_else(|| "initialize rejected".to_owned());
                    drop(stdin);
                    let _ = child.terminate().await;
                    let stderr_text = collect_stderr(stderr_task).await;
                    return Err(RpcDriverError::StartupUnavailable(format_startup_error(
                        &format!("claude initialize error: {reason}"),
                        &stderr_text,
                    )));
                }
                if let Some(catalog) = crate::plan_limits::parse_claude_model_catalog(
                    &value,
                    chrono::Utc::now().timestamp(),
                ) {
                    emit_event(req, RpcTurnEvent::ModelCatalog(catalog));
                }
                if let Some(m) = extract_init_model(&value) {
                    active_model = Some(m);
                }
                break;
            }
            Some("system") if value.get("subtype").and_then(Value::as_str) == Some("init") => {
                if let Some(m) = clean_model(value.get("model").and_then(Value::as_str)) {
                    active_model = Some(m);
                }
                break;
            }
            Some("result") if value.get("is_error").and_then(Value::as_bool) == Some(true) => {
                let reason = value
                    .get("result")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| extract_result_errors(&value))
                    .unwrap_or_else(|| "claude returned error result before initialize".to_owned());
                drop(stdin);
                let _ = child.terminate().await;
                let stderr_text = collect_stderr(stderr_task).await;
                return Err(RpcDriverError::StartupUnavailable(format_startup_error(
                    &reason,
                    &stderr_text,
                )));
            }
            _ => {}
        }
    }

    emit_event(
        req,
        RpcTurnEvent::Status("claude stream-json session initialized".into()),
    );

    // 2. Turn Execution: send user message NDJSON.
    let user_msg = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{
                "type": "text",
                "text": req.prompt
            }]
        }
    });
    if let Err(io_err) = write_ndjson(&mut stdin, &user_msg).await {
        drop(stdin);
        let _ = child.terminate().await;
        let _ = collect_stderr(stderr_task).await;
        return Err(RpcDriverError::Io(io_err));
    }

    // Request a snapshot inside the existing managed CLI session. Don't wait
    // for a reply or include control payloads in the run transcript.
    if req.managed_oauth {
        let probe = json!({
            "type": "control_request", "request_id": PLAN_LIMITS_ID,
            "request": { "subtype": "get_usage" }
        });
        let _ = write_ndjson(&mut stdin, &probe).await;
    }

    let mut streamed_text = String::new();
    let mut assistant_text = String::new();
    let mut saw_stream_deltas = false;
    let mut quota_limited = false;
    let mut quota_reset_at: Option<i64> = None;
    let mut final_usage: Option<UsageMetrics> = None;
    let mut result_message: Option<String> = None;
    let mut result_is_error = false;
    let mut result_subtype: Option<String> = None;
    let mut result_line: Option<String> = None;
    let mut result_error_detail: Option<String> = None;
    let mut resolved_effort: Option<String> = None;
    let mut saw_result = false;

    loop {
        let Some(remaining) = turn_deadline.checked_duration_since(Instant::now()) else {
            return handle_turn_timeout(&mut stdin, &mut child, stderr_task).await;
        };

        let read_res =
            tokio::time::timeout(remaining, read_bounded_line(&mut reader, MAX_LINE_BYTES)).await;

        let line = match read_res {
            Err(_) => {
                return handle_turn_timeout(&mut stdin, &mut child, stderr_task).await;
            }
            Ok(Err(io_err)) => {
                drop(stdin);
                let _ = child.terminate().await;
                let _ = collect_stderr(stderr_task).await;
                return Err(RpcDriverError::Io(io_err));
            }
            Ok(Ok(ReadLineOutcome::Eof)) => break,
            Ok(Ok(ReadLineOutcome::TooLong)) => {
                append_bounded(
                    &mut raw_log,
                    "[rpc] skipped oversized NDJSON line (>8 MiB)\n",
                    MAX_RAW_LOG_BYTES,
                );
                continue;
            }
            Ok(Ok(ReadLineOutcome::Line(line))) => line,
        };

        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            append_transcript_line(&mut transcript, &line, &mut transcript_truncated);
            append_bounded(
                &mut raw_log,
                &format!("[stdout] {}\n", sanitize_event_text(&line, 240)),
                MAX_RAW_LOG_BYTES,
            );
            continue;
        };
        if req.managed_oauth
            && value["type"] == "control_response"
            && value["response"]["request_id"] == PLAN_LIMITS_ID
        {
            if let Some(plan) =
                crate::plan_limits::parse_claude_usage(&value, chrono::Utc::now().timestamp())
            {
                emit_event(req, RpcTurnEvent::PlanLimits(plan));
            }
            continue;
        }
        append_transcript_line(&mut transcript, &line, &mut transcript_truncated);

        match value.get("type").and_then(Value::as_str) {
            Some("control_request") => {
                if let Some(response) = build_control_response(&value)
                    && let Err(io_err) = write_ndjson(&mut stdin, &response).await
                {
                    append_bounded(
                        &mut raw_log,
                        &format!("[rpc] failed writing control_response: {io_err}\n"),
                        MAX_RAW_LOG_BYTES,
                    );
                }
            }
            Some("system") => {
                if value.get("subtype").and_then(Value::as_str) == Some("init")
                    && let Some(m) = clean_model(value.get("model").and_then(Value::as_str))
                {
                    active_model = Some(m);
                }
            }
            Some("stream_event") => {
                let event = &value["event"];
                match event.get("type").and_then(Value::as_str) {
                    Some("content_block_delta") => {
                        let delta = &event["delta"];
                        if delta.get("type").and_then(Value::as_str) == Some("text_delta")
                            && let Some(text) = delta.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            saw_stream_deltas = true;
                            append_bounded(&mut streamed_text, text, MAX_ACCUMULATED_TEXT_BYTES);
                            emit_event(req, RpcTurnEvent::AssistantDelta(text.to_owned()));
                        }
                    }
                    Some("message_start") => {
                        if let Some(m) =
                            clean_model(event["message"].get("model").and_then(Value::as_str))
                        {
                            active_model = Some(m);
                        }
                    }
                    _ => {}
                }
            }
            Some("assistant") => {
                let msg = &value["message"];
                if let Some(m) = clean_model(msg.get("model").and_then(Value::as_str)) {
                    active_model = Some(m);
                }
                if let Some(blocks) = msg.get("content").and_then(Value::as_array) {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("tool_use") => {
                                if let Some(name) = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    let detail = extract_tool_detail(&block["input"]);
                                    emit_event(
                                        req,
                                        RpcTurnEvent::ToolActivity {
                                            tool: name.to_owned(),
                                            detail,
                                        },
                                    );
                                }
                            }
                            Some("text") if !saw_stream_deltas => {
                                if let Some(text) = block.get("text").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    if !assistant_text.is_empty() {
                                        append_bounded(
                                            &mut assistant_text,
                                            "\n",
                                            MAX_ACCUMULATED_TEXT_BYTES,
                                        );
                                    }
                                    append_bounded(
                                        &mut assistant_text,
                                        text,
                                        MAX_ACCUMULATED_TEXT_BYTES,
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Some("rate_limit_event") => {
                let info = value
                    .get("rate_limit_info")
                    .filter(|v| v.is_object())
                    .unwrap_or(&value);
                let status = info
                    .get("status")
                    .or_else(|| value.get("status"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let limit_type = info
                    .get("rate_limit_type")
                    .or_else(|| info.get("rateLimitType"))
                    .or_else(|| value.get("rate_limit_type"))
                    .or_else(|| value.get("rateLimitType"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let resets_at = parse_reset_epoch(
                    info.get("resets_at")
                        .or_else(|| info.get("resetsAt"))
                        .or_else(|| value.get("resets_at"))
                        .or_else(|| value.get("resetsAt")),
                );
                let summary = match (limit_type, status) {
                    (Some(kind), Some(st)) => format!("{kind}: {st}"),
                    (None, Some(st)) => st.to_owned(),
                    (Some(kind), None) => kind.to_owned(),
                    (None, None) => "rate limit event".to_owned(),
                };
                emit_event(
                    req,
                    RpcTurnEvent::RateLimit {
                        summary: summary.clone(),
                        resets_at,
                    },
                );
                append_bounded(
                    &mut raw_log,
                    &format!("[rate_limit] {summary} resets_at={resets_at:?}\n"),
                    MAX_RAW_LOG_BYTES,
                );
                if status.is_some_and(|s| s.eq_ignore_ascii_case("rejected")) {
                    quota_limited = true;
                    if resets_at.is_some() {
                        quota_reset_at = resets_at;
                    }
                }
            }
            Some("result") => {
                saw_result = true;
                result_is_error = value
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                result_subtype = value
                    .get("subtype")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                result_error_detail = extract_result_errors(&value);
                result_message = value
                    .get("result")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| result_error_detail.clone());

                let telemetry = claude_cli_telemetry(&value);
                if let Some(m) = clean_model(telemetry.model.as_deref()) {
                    active_model = Some(m);
                }
                if let Some(e) = telemetry.effort {
                    resolved_effort = Some(e);
                }

                final_usage = parse_result_usage(&value);
                if let Some(metrics) = final_usage {
                    emit_event(req, RpcTurnEvent::Usage(metrics));
                }

                if quota_reset_at.is_none() {
                    quota_reset_at = parse_reset_epoch(
                        value
                            .get("resets_at")
                            .or_else(|| value.get("resetsAt"))
                            .or_else(|| value["error"].get("resets_at"))
                            .or_else(|| value["error"].get("resetsAt")),
                    );
                }

                result_line = Some(line);
                break;
            }
            _ => {}
        }
    }

    // Normal completion cleanup: close stdin and reap process group.
    drop(stdin);
    let _ = child.terminate().await;
    let stderr_text = collect_stderr(stderr_task).await;

    if transcript_truncated {
        append_bounded(
            &mut raw_log,
            "[rpc] transcript truncated at 4 MiB limit\n",
            MAX_RAW_LOG_BYTES,
        );
    }
    if !stderr_text.trim().is_empty() {
        append_bounded(
            &mut raw_log,
            &format!("stderr:\n{stderr_text}\n"),
            MAX_RAW_LOG_BYTES,
        );
    }

    let accumulated_text = if !streamed_text.is_empty() {
        streamed_text
    } else {
        assistant_text
    };
    let last_message = result_message.unwrap_or(accumulated_text);

    if !saw_result {
        if cli_quota_error(AgentCli::Claude, "", &stderr_text) {
            quota_limited = true;
        }
        if quota_limited {
            return Ok(RpcTurnOutcome {
                status: RunStatus::Error,
                last_message,
                usage: final_usage,
                model: active_model.or_else(|| clean_model(req.model)),
                effort: resolved_effort.or_else(|| clean_setting(req.effort)),
                quota_limited: true,
                quota_reset_at,
                transcript: (!transcript.is_empty()).then_some(transcript),
                raw_log,
            });
        }
        let detail = if stderr_text.trim().is_empty() {
            "claude stream-json exited before emitting result".to_owned()
        } else {
            format!(
                "claude stream-json exited before emitting result: {}",
                sanitize_event_text(&stderr_text, 240)
            )
        };
        return Err(RpcDriverError::TurnFailed(detail));
    }

    let subtype_is_error = result_subtype
        .as_deref()
        .is_some_and(|s| s.starts_with("error"));
    if result_is_error || subtype_is_error {
        let raw_result = result_line.as_deref().unwrap_or("");
        if cli_quota_error(AgentCli::Claude, raw_result, &stderr_text)
            || result_error_detail
                .as_deref()
                .is_some_and(|err_text| cli_quota_error(AgentCli::Claude, "", err_text))
        {
            quota_limited = true;
        }
    }

    let status = if quota_limited {
        RunStatus::Error
    } else if result_subtype.as_deref() == Some("error_max_budget_usd") {
        RunStatus::BudgetExceeded
    } else if result_is_error || subtype_is_error {
        RunStatus::Error
    } else {
        RunStatus::Pass
    };

    if !last_message.is_empty() {
        append_bounded(
            &mut raw_log,
            &format!("result:\n{last_message}\n"),
            MAX_RAW_LOG_BYTES,
        );
    }

    Ok(RpcTurnOutcome {
        status,
        last_message,
        usage: final_usage,
        model: active_model.or_else(|| clean_model(req.model)),
        effort: resolved_effort.or_else(|| clean_setting(req.effort)),
        quota_limited,
        quota_reset_at,
        transcript: (!transcript.is_empty()).then_some(transcript),
        raw_log,
    })
}

async fn handle_turn_timeout(
    stdin: &mut ChildStdin,
    child: &mut factory_sandbox::SandboxedChild,
    stderr_task: Option<JoinHandle<Vec<u8>>>,
) -> Result<RpcTurnOutcome, RpcDriverError> {
    let interrupt = json!({
        "type": "control_request",
        "request_id": INTERRUPT_REQUEST_ID,
        "request": {
            "subtype": "interrupt"
        }
    });
    let _ = tokio::time::timeout(INTERRUPT_WRITE_TIMEOUT, write_ndjson(stdin, &interrupt)).await;
    let _ = tokio::time::timeout(INTERRUPT_GRACE, child.wait()).await;
    let _ = child.terminate().await;
    if let Some(task) = stderr_task {
        task.abort();
    }
    Err(RpcDriverError::TimedOut)
}

fn build_command(req: &RpcTurnRequest<'_>) -> SandboxedCommand {
    let program =
        factory_sandbox::find_on_path("claude").unwrap_or_else(|| PathBuf::from("claude"));
    let mut args: Vec<String> = BASE_ARGS.iter().map(|s| (*s).to_owned()).collect();
    if let Some(model) = req.model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }
    if let Some(effort) = req.effort.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--effort".to_owned());
        args.push(effort.to_owned());
    }
    if let Some(cap) = req.max_budget_usd.filter(|c| c.is_finite()) {
        args.push("--max-budget-usd".to_owned());
        args.push(cap.to_string());
    }
    args.extend(req.extra_cli_args.iter().cloned());

    let mut env = req.env.clone();
    for key in STRIP_ENV_VARS {
        env.remove(*key);
    }
    env.insert("CLAUDE_CODE_ENTRYPOINT".to_owned(), "factory".to_owned());

    SandboxedCommand {
        program,
        args,
        cwd: req.worktree.to_path_buf(),
        env,
        stdin: None,
        timeout: req.timeout,
    }
}

fn build_control_response(value: &Value) -> Option<Value> {
    let request_id = value.get("request_id").and_then(|v| {
        v.as_str()
            .map(str::to_owned)
            .or_else(|| v.as_i64().map(|n| n.to_string()))
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    })?;
    let request = value.get("request").unwrap_or(&Value::Null);
    let subtype = request
        .get("subtype")
        .or_else(|| value.get("subtype"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if subtype == "can_use_tool" {
        let tool_name = request
            .get("tool_name")
            .or_else(|| request.get("toolName"))
            .or_else(|| request.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if ALLOWED_TOOLS.contains(&tool_name) {
            let updated_input = request
                .get("input")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            Some(json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": {
                        "behavior": "allow",
                        "updatedInput": updated_input
                    }
                }
            }))
        } else {
            Some(json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": {
                        "behavior": "deny",
                        "message": "tool not allowed in headless factory turn"
                    }
                }
            }))
        }
    } else {
        Some(json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": request_id,
                "error": format!("unsupported control request subtype: {subtype}")
            }
        }))
    }
}

fn parse_result_usage(value: &Value) -> Option<UsageMetrics> {
    let cost = value
        .get("total_cost_usd")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0);

    if let Some(usage) = value.get("usage").filter(|v| v.is_object()) {
        let input = usage
            .get("input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = usage
            .get("cache_read_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_creation = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = usage
            .get("output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_input = input
            .saturating_add(cache_read)
            .saturating_add(cache_creation);
        return Some(UsageMetrics {
            cost_usd: cost.unwrap_or(0.0),
            input_tokens: total_input,
            cached_input_tokens: cache_read,
            output_tokens: output,
        });
    }

    cost.map(|cost_usd| UsageMetrics {
        cost_usd,
        ..UsageMetrics::default()
    })
}

fn extract_init_model(control_response: &Value) -> Option<String> {
    let inner = control_response
        .get("response")
        .and_then(|r| r.get("response"));

    if let Some(models) = inner
        .and_then(|r| r.get("models"))
        .and_then(Value::as_array)
        && let Some(default_entry) = models
            .iter()
            .find(|m| m.get("value").and_then(Value::as_str) == Some("default"))
        && let Some(name) = clean_model(
            default_entry
                .get("resolvedModel")
                .or_else(|| default_entry.get("resolved_model"))
                .or_else(|| default_entry.get("model"))
                .or_else(|| default_entry.get("id"))
                .and_then(Value::as_str),
        )
    {
        return Some(name);
    }

    for container in [
        inner,
        control_response.get("response"),
        Some(control_response),
    ]
    .into_iter()
    .flatten()
    {
        for field in ["model", "defaultModel", "default_model", "resolvedModel"] {
            if let Some(name) = clean_model(container.get(field).and_then(Value::as_str)) {
                return Some(name);
            }
        }
    }
    None
}

fn extract_tool_detail(input: &Value) -> Option<String> {
    let obj = input.as_object()?;
    for key in [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
    ] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str) {
            let clean = sanitize_event_text(raw, 120);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn extract_result_errors(value: &Value) -> Option<String> {
    let arr = value.get("errors").and_then(Value::as_array)?;
    let joined: Vec<&str> = arr
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!joined.is_empty()).then(|| joined.join("; "))
}

fn parse_reset_epoch(value: Option<&Value>) -> Option<i64> {
    let val = value?;
    if let Some(n) = val.as_i64() {
        return normalize_epoch(n);
    }
    if let Some(n) = val.as_f64()
        && n.is_finite()
        && n > 0.0
    {
        return normalize_epoch(n as i64);
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
            return normalize_epoch(dt.timestamp());
        }
        if let Ok(n) = trimmed.parse::<i64>() {
            return normalize_epoch(n);
        }
    }
    None
}

fn normalize_epoch(raw: i64) -> Option<i64> {
    if raw <= 0 {
        return None;
    }
    // Convert millisecond timestamps (>= year 2001 in ms) to seconds.
    if raw > 1_000_000_000_000 {
        Some(raw / 1_000)
    } else {
        Some(raw)
    }
}

fn clean_setting(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then(|| trimmed.to_owned())
}

fn clean_model(raw: Option<&str>) -> Option<String> {
    let candidate = clean_setting(raw)?;
    if candidate.eq_ignore_ascii_case("unknown") || candidate == "<synthetic>" {
        return None;
    }
    Some(candidate)
}

fn format_startup_error(msg: &str, stderr: &str) -> String {
    let stderr_clean = sanitize_event_text(stderr, 240);
    if stderr_clean.is_empty() {
        msg.to_owned()
    } else {
        format!("{msg} (stderr: {stderr_clean})")
    }
}

fn append_bounded(buf: &mut String, text: &str, max_bytes: usize) {
    let remaining = max_bytes.saturating_sub(buf.len());
    if remaining == 0 || text.is_empty() {
        return;
    }
    if text.len() <= remaining {
        buf.push_str(text);
    } else {
        let mut end = remaining;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        buf.push_str(&text[..end]);
    }
}

fn append_transcript_line(transcript: &mut String, line: &str, truncated: &mut bool) {
    if *truncated {
        return;
    }
    let needed = line.len().saturating_add(1);
    if transcript.len().saturating_add(needed) <= MAX_TRANSCRIPT_BYTES {
        transcript.push_str(line);
        transcript.push('\n');
    } else {
        *truncated = true;
    }
}

async fn write_ndjson(stdin: &mut ChildStdin, payload: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_string(payload)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await
}

async fn read_bounded_line(
    reader: &mut BufReader<ChildStdout>,
    max_bytes: usize,
) -> std::io::Result<ReadLineOutcome> {
    let mut buf = Vec::new();
    let mut overflowed = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() && !overflowed {
                return Ok(ReadLineOutcome::Eof);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if !overflowed {
                let chunk = &available[..pos];
                if buf.len().saturating_add(chunk.len()) <= max_bytes {
                    buf.extend_from_slice(chunk);
                } else {
                    overflowed = true;
                    buf.clear();
                }
            }
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if !overflowed {
            if buf.len().saturating_add(len) <= max_bytes {
                buf.extend_from_slice(available);
            } else {
                overflowed = true;
                buf.clear();
            }
        }
        reader.consume(len);
    }
    if overflowed {
        return Ok(ReadLineOutcome::TooLong);
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    Ok(ReadLineOutcome::Line(
        String::from_utf8_lossy(&buf).into_owned(),
    ))
}

async fn drain_bounded(mut reader: impl AsyncRead + Unpin, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    // Continue draining past max_bytes so the child never blocks on a full stderr pipe.
    while let Ok(n @ 1..) = reader.read(&mut chunk).await {
        let take = n.min(max_bytes.saturating_sub(out.len()));
        out.extend_from_slice(&chunk[..take]);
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use factory_core::{SandboxMode, SandboxNetwork, SandboxPolicy, SandboxSpec};
    use factory_sandbox::{SandboxedChild, spawn_sandboxed_process};
    use std::{
        collections::BTreeMap,
        path::Path,
        sync::{Arc, Mutex},
    };

    #[derive(Clone)]
    struct RecordedCommand {
        args: Vec<String>,
        env: BTreeMap<String, String>,
    }

    struct ScriptLauncher {
        script: String,
        recorded: Arc<Mutex<Option<RecordedCommand>>>,
    }

    impl ScriptLauncher {
        fn new(script: impl Into<String>) -> (Self, Arc<Mutex<Option<RecordedCommand>>>) {
            let recorded = Arc::new(Mutex::new(None));
            (
                Self {
                    script: script.into(),
                    recorded: Arc::clone(&recorded),
                },
                recorded,
            )
        }
    }

    impl RpcProcessLauncher for ScriptLauncher {
        fn spawn(
            &self,
            spec: &SandboxSpec,
            command: &SandboxedCommand,
        ) -> Result<SandboxedChild, SandboxError> {
            *self.recorded.lock().expect("lock recorded") = Some(RecordedCommand {
                args: command.args.clone(),
                env: command.env.clone(),
            });
            let mut env = command.env.clone();
            env.entry("PATH".into())
                .or_insert_with(|| "/usr/bin:/bin".into());
            let mock_spec = SandboxSpec {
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
                args: vec!["-c".into(), self.script.clone()],
                cwd: command.cwd.clone(),
                env,
                stdin: None,
                timeout: command.timeout,
            };
            spawn_sandboxed_process(&mock_spec, &mock_cmd)
        }
    }

    struct FailingLauncher {
        kind: &'static str,
    }

    impl RpcProcessLauncher for FailingLauncher {
        fn spawn(
            &self,
            _spec: &SandboxSpec,
            _command: &SandboxedCommand,
        ) -> Result<SandboxedChild, SandboxError> {
            match self.kind {
                "io" => Err(SandboxError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "claude not found",
                ))),
                _ => Err(SandboxError::Policy("strict sandbox denied".into())),
            }
        }
    }

    fn test_spec(worktree: &Path) -> SandboxSpec {
        SandboxSpec {
            worktree: worktree.to_path_buf(),
            policy: SandboxPolicy {
                mode: SandboxMode::Disabled,
                readable: Vec::new(),
                writable: Vec::new(),
                deny_read: Vec::new(),
                deny_write: Vec::new(),
                network: SandboxNetwork::Denied,
            },
        }
    }

    #[tokio::test]
    async fn happy_path_stream_json_turn_with_tool_permissions_and_usage() {
        let dir = tempfile::tempdir().expect("tempdir");
        let capture_path = dir.path().join("stdin_capture.jsonl");
        let script = format!(
            r#"
CAPTURE="{capture}"
IFS= read -r init_line
printf '%s\n' "$init_line" >> "$CAPTURE"
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"init-1","response":{{"models":[{{"value":"default","resolvedModel":"claude-sonnet-4-5-init"}}]}}}}}}'

IFS= read -r user_line
printf '%s\n' "$user_line" >> "$CAPTURE"

printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"Checking "}}}}}}'
printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"file."}}}}}}'
printf '%s\n' '{{"type":"assistant","message":{{"model":"claude-sonnet-4-5-20250929","content":[{{"type":"tool_use","id":"tu_1","name":"Read","input":{{"file_path":"src/lib.rs"}}}}]}}}}'

printf '%s\n' '{{"type":"control_request","request_id":"perm-allow","request":{{"subtype":"can_use_tool","tool_name":"Read","input":{{"file_path":"src/lib.rs"}}}}}}'
IFS= read -r resp_allow
printf '%s\n' "$resp_allow" >> "$CAPTURE"

printf '%s\n' '{{"type":"control_request","request_id":"perm-deny","request":{{"subtype":"can_use_tool","tool_name":"WebFetch","input":{{"url":"https://example.com"}}}}}}'
IFS= read -r resp_deny
printf '%s\n' "$resp_deny" >> "$CAPTURE"

printf '%s\n' '{{"type":"control_request","request_id":"unknown-1","request":{{"subtype":"mystery_op"}}}}'
IFS= read -r resp_unknown
printf '%s\n' "$resp_unknown" >> "$CAPTURE"

printf '%s\n' '{{"type":"rate_limit_event","rate_limit_info":{{"status":"allowed_warning","rate_limit_type":"five_hour","resets_at":1796888292}}}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"All checks fixed.","total_cost_usd":0.042,"usage":{{"input_tokens":100,"cache_read_input_tokens":500,"cache_creation_input_tokens":50,"output_tokens":25}}}}'
echo "diagnostic stderr line" >&2
"#,
            capture = capture_path.display()
        );

        let (launcher, recorded) = ScriptLauncher::new(script);
        let events = Arc::new(Mutex::new(Vec::<RpcTurnEvent>::new()));
        let events_sink = Arc::clone(&events);

        let mut env = BTreeMap::new();
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        env.insert("CLAUDECODE".into(), "1".into());
        env.insert("CLAUDE_CODE_SSE_PORT".into(), "9999".into());
        env.insert("ELECTRON_RUN_AS_NODE".into(), "1".into());
        env.insert("KEEP_VAR".into(), "ok".into());

        let extra_args = vec![
            "--append-system-prompt".to_owned(),
            "stay concise".to_owned(),
        ];
        let spec = test_spec(dir.path());
        let req = RpcTurnRequest {
            cli: AgentCli::Claude,
            prompt: "Fix the bug in src/lib.rs",
            worktree: dir.path(),
            spec: &spec,
            env: &env,
            extra_cli_args: &extra_args,
            model: Some("claude-sonnet-4-5"),
            effort: Some("high"),
            managed_oauth: false,
            pooled_file_auth: false,
            timeout: Duration::from_secs(10),
            max_budget_usd: Some(2.5),
            mcp_url: None,
            mcp_nonce: None,
            event_sink: Some(Arc::new(move |ev| {
                events_sink.lock().expect("lock events").push(ev);
            })),
        };

        let outcome = run_turn(&req, &launcher)
            .await
            .expect("happy path should succeed");

        assert_eq!(outcome.status, RunStatus::Pass);
        assert_eq!(outcome.last_message, "All checks fixed.");
        assert_eq!(
            outcome.usage,
            Some(UsageMetrics {
                cost_usd: 0.042,
                input_tokens: 650,
                cached_input_tokens: 500,
                output_tokens: 25,
            })
        );
        assert_eq!(outcome.model.as_deref(), Some("claude-sonnet-4-5-20250929"));
        assert_eq!(outcome.effort.as_deref(), Some("high"));
        assert!(!outcome.quota_limited);
        assert_eq!(outcome.quota_reset_at, None);
        assert!(
            outcome
                .transcript
                .as_deref()
                .is_some_and(|t| t.contains("\"type\":\"result\""))
        );
        assert!(outcome.raw_log.contains("diagnostic stderr line"));

        // Verify launched args & stripped env.
        let cmd = recorded
            .lock()
            .expect("lock recorded")
            .clone()
            .expect("command recorded");
        assert!(cmd.args.contains(&"--input-format".to_owned()));
        assert!(cmd.args.contains(&"--output-format".to_owned()));
        assert!(cmd.args.contains(&"--include-partial-messages".to_owned()));
        assert!(cmd.args.contains(&"--model".to_owned()));
        assert!(cmd.args.contains(&"claude-sonnet-4-5".to_owned()));
        assert!(cmd.args.contains(&"--effort".to_owned()));
        assert!(cmd.args.contains(&"high".to_owned()));
        assert!(cmd.args.contains(&"--max-budget-usd".to_owned()));
        assert!(cmd.args.contains(&"2.5".to_owned()));
        assert!(cmd.args.ends_with(&extra_args));
        assert!(!cmd.env.contains_key("CLAUDECODE"));
        assert!(!cmd.env.contains_key("CLAUDE_CODE_SSE_PORT"));
        assert!(!cmd.env.contains_key("ELECTRON_RUN_AS_NODE"));
        assert_eq!(
            cmd.env.get("CLAUDE_CODE_ENTRYPOINT").map(String::as_str),
            Some("factory")
        );
        assert_eq!(cmd.env.get("KEEP_VAR").map(String::as_str), Some("ok"));

        // Verify all outbound NDJSON frames written to Claude CLI stdin.
        let captured = std::fs::read_to_string(&capture_path).expect("read capture");
        let sent: Vec<Value> = captured
            .lines()
            .map(|l| serde_json::from_str(l).expect("valid sent json"))
            .collect();
        assert_eq!(sent.len(), 5);
        assert_eq!(sent[0]["type"], "control_request");
        assert_eq!(sent[0]["request_id"], "init-1");
        assert_eq!(sent[0]["request"]["subtype"], "initialize");

        assert_eq!(sent[1]["type"], "user");
        assert_eq!(
            sent[1]["message"]["content"][0]["text"],
            "Fix the bug in src/lib.rs"
        );

        assert_eq!(sent[2]["type"], "control_response");
        assert_eq!(sent[2]["response"]["subtype"], "success");
        assert_eq!(sent[2]["response"]["request_id"], "perm-allow");
        assert_eq!(sent[2]["response"]["response"]["behavior"], "allow");
        assert_eq!(
            sent[2]["response"]["response"]["updatedInput"]["file_path"],
            "src/lib.rs"
        );

        assert_eq!(sent[3]["type"], "control_response");
        assert_eq!(sent[3]["response"]["subtype"], "success");
        assert_eq!(sent[3]["response"]["request_id"], "perm-deny");
        assert_eq!(sent[3]["response"]["response"]["behavior"], "deny");
        assert_eq!(
            sent[3]["response"]["response"]["message"],
            "tool not allowed in headless factory turn"
        );

        assert_eq!(sent[4]["type"], "control_response");
        assert_eq!(sent[4]["response"]["subtype"], "error");
        assert_eq!(sent[4]["response"]["request_id"], "unknown-1");

        // Verify emitted RpcTurnEvents.
        let recorded_events = events.lock().expect("lock events").clone();
        assert!(recorded_events.iter().any(|event| matches!(
            event,
            RpcTurnEvent::ModelCatalog(catalog)
                if catalog.models[0].id == "claude-sonnet-4-5-init"
        )));
        assert!(recorded_events.contains(&RpcTurnEvent::Status(
            "claude stream-json session initialized".into()
        )));
        assert!(recorded_events.contains(&RpcTurnEvent::AssistantDelta("Checking ".into())));
        assert!(recorded_events.contains(&RpcTurnEvent::AssistantDelta("file.".into())));
        assert!(recorded_events.contains(&RpcTurnEvent::ToolActivity {
            tool: "Read".into(),
            detail: Some("src/lib.rs".into()),
        }));
        assert!(recorded_events.contains(&RpcTurnEvent::RateLimit {
            summary: "five_hour: allowed_warning".into(),
            resets_at: Some(1_796_888_292),
        }));
        assert!(recorded_events.contains(&RpcTurnEvent::Usage(UsageMetrics {
            cost_usd: 0.042,
            input_tokens: 650,
            cached_input_tokens: 500,
            output_tokens: 25,
        })));
    }

    #[tokio::test]
    async fn startup_failure_returns_fallback_eligible_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = test_spec(dir.path());
        let env = BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]);
        let req = RpcTurnRequest {
            cli: AgentCli::Claude,
            prompt: "hello",
            worktree: dir.path(),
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

        // 1. Explicit initialize error control_response.
        let (err_launcher, _) = ScriptLauncher::new(
            r#"
IFS= read -r _init
printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"init-1","error":"invalid auth"}}'
"#,
        );
        let err = run_turn(&req, &err_launcher)
            .await
            .expect_err("init error must fail");
        assert!(matches!(err, RpcDriverError::StartupUnavailable(_)));
        assert!(err.is_fallback_eligible());

        // 2. Immediate EOF before initialize completes.
        let (eof_launcher, _) = ScriptLauncher::new("exit 1");
        let err = run_turn(&req, &eof_launcher)
            .await
            .expect_err("immediate EOF must fail");
        assert!(matches!(err, RpcDriverError::StartupUnavailable(_)));
        assert!(err.is_fallback_eligible());

        // 3. Spawn SandboxError::Io maps to StartupUnavailable; Policy stays Sandbox.
        let io_err = run_turn(&req, &FailingLauncher { kind: "io" })
            .await
            .expect_err("io spawn error must fail");
        assert!(matches!(io_err, RpcDriverError::StartupUnavailable(_)));
        assert!(io_err.is_fallback_eligible());

        let policy_err = run_turn(&req, &FailingLauncher { kind: "policy" })
            .await
            .expect_err("policy error must fail");
        assert!(matches!(policy_err, RpcDriverError::Sandbox(_)));
        assert!(!policy_err.is_fallback_eligible());
    }

    #[tokio::test]
    async fn managed_usage_is_reported_separately_from_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let spec = test_spec(dir.path());
        let (launcher, _) = ScriptLauncher::new(
            r#"
IFS= read -r _init
echo '{"type":"system","subtype":"init"}'
IFS= read -r _user
IFS= read -r probe
case "$probe" in *get_usage*) ;; *) exit 1 ;; esac
echo '{"type":"control_response","response":{"request_id":"factory-plan-limits","subtype":"success","response":{"rate_limits":{"five_hour":{"utilization":32}}}}}'
echo '{"type":"result","subtype":"success","result":"done","is_error":false}'
"#,
        );
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let req = RpcTurnRequest {
            cli: AgentCli::Claude,
            prompt: "feature",
            worktree: dir.path(),
            spec: &spec,
            env: &BTreeMap::new(),
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            pooled_file_auth: false,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: Some(Arc::new(move |event| sink.lock().unwrap().push(event))),
        };
        let outcome = run_turn(&req, &launcher).await.unwrap();
        assert_eq!(outcome.status, RunStatus::Pass);
        assert!(!outcome.transcript.unwrap().contains(PLAN_LIMITS_ID));
        assert!(events.lock().unwrap().iter().any(|event| matches!(event,
            RpcTurnEvent::PlanLimits(p) if p.windows[0].used_percent == 32.0
        )));
    }

    #[tokio::test]
    async fn quota_rejection_sets_error_status_and_reset_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = test_spec(dir.path());
        let env = BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]);
        let req = RpcTurnRequest {
            cli: AgentCli::Claude,
            prompt: "implement feature",
            worktree: dir.path(),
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

        // 1. rate_limit_event with status=rejected + RFC3339 resets_at.
        let (rl_launcher, _) = ScriptLauncher::new(
            r#"
IFS= read -r _init
printf '%s\n' '{"type":"system","subtype":"init","model":"claude-opus-4-6"}'
IFS= read -r _user
printf '%s\n' '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rate_limit_type":"five_hour","resets_at":"2026-12-08T05:00:00Z"}}'
printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"You'\''ve hit your limit · resets later"}'
"#,
        );
        let outcome = run_turn(&req, &rl_launcher)
            .await
            .expect("quota rejection should return structured outcome");
        assert_eq!(outcome.status, RunStatus::Error);
        assert!(outcome.quota_limited);
        assert_eq!(outcome.quota_reset_at, Some(1_796_706_000));
        assert_eq!(outcome.model.as_deref(), Some("claude-opus-4-6"));

        // 2. result with is_error=true and 429 API error metadata (no rate_limit_event).
        let (api429_launcher, _) = ScriptLauncher::new(
            r#"
IFS= read -r _init
printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"init-1","response":{}}}'
IFS= read -r _user
printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"api_error_status":429,"api_error_type":"rate_limit_error","result":"API Error: 429 Too Many Requests"}'
"#,
        );
        let outcome = run_turn(&req, &api429_launcher)
            .await
            .expect("429 result should return structured outcome");
        assert_eq!(outcome.status, RunStatus::Error);
        assert!(outcome.quota_limited);
        assert_eq!(outcome.quota_reset_at, None);
    }

    #[tokio::test]
    async fn timeout_sends_interrupt_and_reaps_process_group() {
        let dir = tempfile::tempdir().expect("tempdir");
        let capture_path = dir.path().join("timeout_stdin.jsonl");
        let pid_path = dir.path().join("child.pid");
        let script = format!(
            r#"
CAPTURE="{capture}"
PIDFILE="{pidfile}"
sleep 30 &
echo $! > "$PIDFILE"
IFS= read -r init_line
printf '%s\n' "$init_line" >> "$CAPTURE"
printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"init-1","response":{{}}}}}}'
IFS= read -r user_line
printf '%s\n' "$user_line" >> "$CAPTURE"
# Wait for interrupt control_request on stdin, record it, then stay alive until reaped.
if IFS= read -r int_line; then
    printf '%s\n' "$int_line" >> "$CAPTURE"
fi
sleep 30
"#,
            capture = capture_path.display(),
            pidfile = pid_path.display()
        );

        let (launcher, _) = ScriptLauncher::new(script);
        let spec = test_spec(dir.path());
        let env = BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]);
        let req = RpcTurnRequest {
            cli: AgentCli::Claude,
            prompt: "hang forever",
            worktree: dir.path(),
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
            .expect_err("hanging turn must time out");
        assert!(matches!(err, RpcDriverError::TimedOut));
        assert!(!err.is_fallback_eligible());

        // Verify interrupt control_request was sent before reaping.
        let captured = std::fs::read_to_string(&capture_path).expect("read capture");
        let sent: Vec<Value> = captured
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        assert!(
            sent.iter().any(|v| {
                v["type"] == "control_request"
                    && v["request_id"] == "int-1"
                    && v["request"]["subtype"] == "interrupt"
            }),
            "expected interrupt control_request in {sent:?}"
        );

        // Verify descendant process in the process group was reaped.
        let pid: i32 = std::fs::read_to_string(&pid_path)
            .expect("read descendant pid")
            .trim()
            .parse()
            .expect("valid descendant pid");
        assert!(pid > 1);
        let mut alive = true;
        for _ in 0..100 {
            // SAFETY: kill(pid, 0) checks process existence without sending a signal.
            if unsafe { libc::kill(pid, 0) != 0 } {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!alive, "descendant process {pid} should have been reaped");
    }

    #[tokio::test]
    async fn assistant_text_fallback_and_mid_turn_eof_not_fallback_eligible() {
        let dir = tempfile::tempdir().expect("tempdir");
        let spec = test_spec(dir.path());
        let env = BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]);
        let req = RpcTurnRequest {
            cli: AgentCli::Claude,
            prompt: "summarize",
            worktree: dir.path(),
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

        // 1. No stream_event deltas and result omits "result" -> falls back to assistant text.
        let (fallback_launcher, _) = ScriptLauncher::new(
            r#"
IFS= read -r _init
printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"init-1","response":{"models":[{"value":"default","resolvedModel":"claude-sonnet-4-5"}]}}}'
IFS= read -r _user
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"Fallback assistant summary."}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01,"usage":{"input_tokens":10,"output_tokens":5}}'
"#,
        );
        let outcome = run_turn(&req, &fallback_launcher)
            .await
            .expect("fallback assistant text turn should succeed");
        assert_eq!(outcome.status, RunStatus::Pass);
        assert_eq!(outcome.last_message, "Fallback assistant summary.");
        assert_eq!(outcome.model.as_deref(), Some("claude-sonnet-4-5"));

        // 2. Mid-turn EOF after init and user message -> TurnFailed (NOT fallback eligible).
        let (eof_launcher, _) = ScriptLauncher::new(
            r#"
IFS= read -r _init
printf '%s\n' '{"type":"control_response","response":{"subtype":"success","request_id":"init-1","response":{}}}'
IFS= read -r _user
echo "unexpected crash" >&2
exit 1
"#,
        );
        let err = run_turn(&req, &eof_launcher)
            .await
            .expect_err("mid-turn EOF must fail");
        assert!(matches!(err, RpcDriverError::TurnFailed(_)));
        assert!(!err.is_fallback_eligible());
    }
}
