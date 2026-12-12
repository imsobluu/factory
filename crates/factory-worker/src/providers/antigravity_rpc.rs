//! Native Rust Agent Client Protocol (ACP) JSON-RPC 2.0 driver for `agy acp`.
//!
//! Adapted from T3 Code Nightly (`v0.1.16-nightly.20261211.6068`: `AntigravityDriver.ts`,
//! `AntigravityAdapterV2.ts`, `antigravityAuthSupport.ts`, `AntigravityClientFiles.ts`) while
//! enforcing Factory's fail-closed OS sandbox, workspace file containment, process-group reaping,
//! and secret redaction.

use super::{
    RpcDriverError, RpcProcessLauncher, RpcTurnEvent, RpcTurnOutcome, RpcTurnRequest, emit_event,
};
use factory_core::{
    AgentCli, RunStatus, SandboxError, SandboxedCommand, UsageMetrics, build_id, cli_quota_error,
    provider_quota_error,
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout},
    task::JoinHandle,
    time::Instant,
};

const STARTUP_TIMEOUT_CAP: Duration = Duration::from_secs(20);
const CANCEL_GRACE: Duration = Duration::from_millis(500);
const STDERR_DRAIN_GRACE: Duration = Duration::from_secs(2);
const MAX_STDERR_BYTES: usize = 256 * 1024;
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_READ_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TRANSCRIPT_BYTES: usize = 4 * 1024 * 1024;
const MAX_RAW_LOG_BYTES: usize = 512 * 1024;
const MAX_LAST_MESSAGE_BYTES: usize = 1024 * 1024;

const ID_INITIALIZE: u64 = 1;
const ID_SESSION_NEW: u64 = 2;
const ID_SESSION_SET_MODEL: u64 = 3;
const ID_SESSION_SET_CONFIG: u64 = 4;
const ID_SESSION_PROMPT: u64 = 5;

const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;
const JSONRPC_PATH_OUTSIDE_WORKSPACE: i64 = -32003;
const JSONRPC_FILE_NOT_FOUND: i64 = -32002;
const JSONRPC_INTERNAL_ERROR: i64 = -32000;

/// Execute a single builder turn over ACP JSON-RPC 2.0 via `agy acp`.
pub async fn run_turn(
    req: &RpcTurnRequest<'_>,
    launcher: &dyn RpcProcessLauncher,
) -> Result<RpcTurnOutcome, RpcDriverError> {
    let canonical_worktree = std::fs::canonicalize(req.worktree).map_err(|e| {
        RpcDriverError::StartupUnavailable(format!("failed to canonicalize worktree: {e}"))
    })?;
    let worktree_str = req
        .worktree
        .to_str()
        .ok_or_else(|| RpcDriverError::StartupUnavailable("non-UTF-8 worktree path".into()))?;

    let secrets = collect_redaction_secrets(req);
    let command = build_spawn_command(req)?;

    let mut child = launcher
        .spawn(req.spec, &command)
        .map_err(|err| match err {
            SandboxError::Io(io_err) => {
                RpcDriverError::StartupUnavailable(format!("failed to spawn agy acp: {io_err}"))
            }
            other => RpcDriverError::Sandbox(other),
        })?;

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.terminate().await;
        return Err(RpcDriverError::StartupUnavailable(
            "agy acp stdin pipe unavailable".into(),
        ));
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.terminate().await;
        return Err(RpcDriverError::StartupUnavailable(
            "agy acp stdout pipe unavailable".into(),
        ));
    };
    let stderr_task = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(drain_bounded(stderr, MAX_STDERR_BYTES)));

    let mut stdout_reader = BufReader::new(stdout);
    let mut transcript = BoundedBuffer::new(MAX_TRANSCRIPT_BYTES);
    let mut raw_log = BoundedBuffer::new(MAX_RAW_LOG_BYTES);
    raw_log.push_line("agy acp rpc turn");

    let now = Instant::now();
    let overall_deadline = now + req.timeout;
    let startup_deadline = now + req.timeout.min(STARTUP_TIMEOUT_CAP);

    // 1. ACP initialize
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": ID_INITIALIZE,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientInfo": {
                "name": "factory",
                "version": build_id(),
            },
            "clientCapabilities": {
                "fs": {
                    "readTextFile": true,
                    "writeTextFile": false,
                },
                "terminal": false,
            }
        }
    });
    if let Err(err) = send_json_line(&mut stdin, &init_req, startup_deadline).await {
        let _ = child.terminate().await;
        abort_stderr(stderr_task);
        return Err(RpcDriverError::StartupUnavailable(format!(
            "failed to send agy acp initialize: {err}"
        )));
    }
    let init_resp = match await_handshake_response(
        &mut stdin,
        &mut stdout_reader,
        ID_INITIALIZE,
        startup_deadline,
        &mut transcript,
        &mut raw_log,
        &secrets,
    )
    .await
    {
        Ok(resp) => resp,
        Err(reason) => {
            let _ = child.terminate().await;
            let stderr = collect_stderr(stderr_task, &secrets).await;
            return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
                reason, &stderr,
            )));
        }
    };
    if let Some(err_obj) = non_null_field(&init_resp, "error") {
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task, &secrets).await;
        let msg = redact_secrets(&jsonrpc_error_summary(err_obj), &secrets);
        return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
            format!("agy acp initialize error: {msg}"),
            &stderr,
        )));
    }
    if non_null_field(&init_resp, "result").is_none() {
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task, &secrets).await;
        return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
            "agy acp initialize response missing result".into(),
            &stderr,
        )));
    }

    // 2. ACP session/new (with optional Factory scoped read-only HTTP MCP server)
    let mcp_servers = match (req.mcp_url, req.mcp_nonce) {
        (Some(url), Some(nonce)) if !url.trim().is_empty() && !nonce.trim().is_empty() => json!([{
            "type": "http",
            "name": "factory",
            "url": url,
            "headers": [{
                "name": "Authorization",
                "value": format!("Bearer {nonce}"),
            }],
        }]),
        _ => json!([]),
    };
    let session_new_req = json!({
        "jsonrpc": "2.0",
        "id": ID_SESSION_NEW,
        "method": "session/new",
        "params": {
            "cwd": worktree_str,
            "mcpServers": mcp_servers,
        }
    });
    if let Err(err) = send_json_line(&mut stdin, &session_new_req, startup_deadline).await {
        let _ = child.terminate().await;
        abort_stderr(stderr_task);
        return Err(RpcDriverError::StartupUnavailable(format!(
            "failed to send agy acp session/new: {err}"
        )));
    }
    let session_resp = match await_handshake_response(
        &mut stdin,
        &mut stdout_reader,
        ID_SESSION_NEW,
        startup_deadline,
        &mut transcript,
        &mut raw_log,
        &secrets,
    )
    .await
    {
        Ok(resp) => resp,
        Err(reason) => {
            let _ = child.terminate().await;
            let stderr = collect_stderr(stderr_task, &secrets).await;
            return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
                reason, &stderr,
            )));
        }
    };
    if let Some(err_obj) = non_null_field(&session_resp, "error") {
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task, &secrets).await;
        let msg = redact_secrets(&jsonrpc_error_summary(err_obj), &secrets);
        return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
            format!("agy acp session/new error: {msg}"),
            &stderr,
        )));
    }
    let session_result = non_null_field(&session_resp, "result");
    let Some(session_id) = session_result
        .and_then(|r| {
            r.get("sessionId")
                .or_else(|| r.get("session_id"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        let _ = child.terminate().await;
        let stderr = collect_stderr(stderr_task, &secrets).await;
        return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
            "agy acp session/new response missing sessionId".into(),
            &stderr,
        )));
    };

    if let Some(catalog) = session_result.and_then(|result| {
        crate::plan_limits::parse_antigravity_model_catalog(result, chrono::Utc::now().timestamp())
    }) {
        emit_event(req, RpcTurnEvent::ModelCatalog(catalog));
    }
    let mut observed_model = session_result.and_then(extract_model_setting);
    let mut observed_effort = session_result.and_then(extract_effort_setting);

    // 3. Optional session/set_model
    if let Some(model) = req.model.and_then(clean_setting) {
        let set_model_req = json!({
            "jsonrpc": "2.0",
            "id": ID_SESSION_SET_MODEL,
            "method": "session/set_model",
            "params": {
                "sessionId": session_id,
                "modelId": model,
            }
        });
        if let Err(err) = send_json_line(&mut stdin, &set_model_req, startup_deadline).await {
            let _ = child.terminate().await;
            abort_stderr(stderr_task);
            return Err(RpcDriverError::StartupUnavailable(format!(
                "failed to send agy acp session/set_model: {err}"
            )));
        }
        let resp = match await_handshake_response(
            &mut stdin,
            &mut stdout_reader,
            ID_SESSION_SET_MODEL,
            startup_deadline,
            &mut transcript,
            &mut raw_log,
            &secrets,
        )
        .await
        {
            Ok(resp) => resp,
            Err(reason) => {
                let _ = child.terminate().await;
                let stderr = collect_stderr(stderr_task, &secrets).await;
                return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
                    reason, &stderr,
                )));
            }
        };
        if let Some(err_obj) = non_null_field(&resp, "error") {
            if err_obj.get("code").and_then(Value::as_i64) == Some(JSONRPC_METHOD_NOT_FOUND) {
                let msg = "agy acp session/set_model unsupported (-32601); using default model";
                raw_log.push_line(msg);
                emit_event(req, RpcTurnEvent::Status(msg.into()));
            } else {
                let _ = child.terminate().await;
                let stderr = collect_stderr(stderr_task, &secrets).await;
                let msg = redact_secrets(&jsonrpc_error_summary(err_obj), &secrets);
                return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
                    format!("agy acp session/set_model error: {msg}"),
                    &stderr,
                )));
            }
        } else {
            observed_model = non_null_field(&resp, "result")
                .and_then(extract_model_setting)
                .or_else(|| Some(model.to_owned()));
        }
    }

    // 4. Optional session/set_config_option (thought_level)
    if let Some(effort) = req.effort.and_then(clean_setting) {
        let set_config_req = json!({
            "jsonrpc": "2.0",
            "id": ID_SESSION_SET_CONFIG,
            "method": "session/set_config_option",
            "params": {
                "sessionId": session_id,
                "configId": "thought_level",
                "value": effort,
            }
        });
        if let Err(err) = send_json_line(&mut stdin, &set_config_req, startup_deadline).await {
            let _ = child.terminate().await;
            abort_stderr(stderr_task);
            return Err(RpcDriverError::StartupUnavailable(format!(
                "failed to send agy acp session/set_config_option: {err}"
            )));
        }
        let resp = match await_handshake_response(
            &mut stdin,
            &mut stdout_reader,
            ID_SESSION_SET_CONFIG,
            startup_deadline,
            &mut transcript,
            &mut raw_log,
            &secrets,
        )
        .await
        {
            Ok(resp) => resp,
            Err(reason) => {
                let _ = child.terminate().await;
                let stderr = collect_stderr(stderr_task, &secrets).await;
                return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
                    reason, &stderr,
                )));
            }
        };
        if let Some(err_obj) = non_null_field(&resp, "error") {
            if err_obj.get("code").and_then(Value::as_i64) == Some(JSONRPC_METHOD_NOT_FOUND) {
                let msg =
                    "agy acp session/set_config_option unsupported (-32601); using default effort";
                raw_log.push_line(msg);
                emit_event(req, RpcTurnEvent::Status(msg.into()));
            } else {
                let _ = child.terminate().await;
                let stderr = collect_stderr(stderr_task, &secrets).await;
                let msg = redact_secrets(&jsonrpc_error_summary(err_obj), &secrets);
                return Err(RpcDriverError::StartupUnavailable(append_stderr_context(
                    format!("agy acp session/set_config_option error: {msg}"),
                    &stderr,
                )));
            }
        } else {
            observed_effort = Some(effort.to_owned());
        }
    }

    emit_event(req, RpcTurnEvent::Status("agy acp session ready".into()));

    // 5. Turn execution (session/prompt)
    let prompt_req = json!({
        "jsonrpc": "2.0",
        "id": ID_SESSION_PROMPT,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [{
                "type": "text",
                "text": req.prompt,
            }],
        }
    });
    if let Err(err) = send_json_line(&mut stdin, &prompt_req, overall_deadline).await {
        let _ = child.terminate().await;
        abort_stderr(stderr_task);
        return Err(RpcDriverError::TurnFailed(format!(
            "failed to send agy acp session/prompt: {err}"
        )));
    }

    let mut last_message = BoundedBuffer::new(MAX_LAST_MESSAGE_BYTES);
    let mut usage: Option<UsageMetrics> = None;
    let mut status = RunStatus::Error;
    let mut quota_limited = false;
    let mut quota_reset_at: Option<i64> = None;
    let mut turn_finished = false;

    loop {
        let line_result = match tokio::time::timeout_at(
            overall_deadline,
            read_bounded_line(&mut stdout_reader, MAX_LINE_BYTES),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => {
                // Timeout: best-effort session/cancel, wait up to 500ms, then terminate.
                let cancel_notif = json!({
                    "jsonrpc": "2.0",
                    "method": "session/cancel",
                    "params": {
                        "sessionId": session_id,
                    }
                });
                let cancel_deadline = Instant::now() + Duration::from_millis(250);
                let _ = send_json_line(&mut stdin, &cancel_notif, cancel_deadline).await;
                let _ = tokio::time::timeout(CANCEL_GRACE, child.wait()).await;
                drop(stdin);
                let _ = child.terminate().await;
                abort_stderr(stderr_task);
                return Err(RpcDriverError::TimedOut);
            }
        };

        let raw_line = match line_result {
            Ok(ReadLineOutcome::Line(line)) => line,
            Ok(ReadLineOutcome::TooLong) => {
                let notice = "skipped oversized stdout frame (> 8 MiB)";
                raw_log.push_line(notice);
                emit_event(req, RpcTurnEvent::Status(notice.into()));
                continue;
            }
            Ok(ReadLineOutcome::Eof) => break,
            Err(io_err) => {
                drop(stdin);
                let _ = child.terminate().await;
                abort_stderr(stderr_task);
                return Err(RpcDriverError::Io(io_err));
            }
        };

        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let redacted_line = redact_secrets(trimmed, &secrets);
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(val) => {
                transcript.push_line(&redacted_line);
                val
            }
            Err(_) => {
                raw_log.push_line(&redacted_line);
                continue;
            }
        };

        let has_id = non_null_field(&msg, "id").is_some();
        let method = msg.get("method").and_then(Value::as_str);

        // Server-initiated request (both "id" and "method").
        if has_id && let Some(method_name) = method {
            let Some(req_id) = msg.get("id").cloned() else {
                continue;
            };
            let params = msg.get("params").unwrap_or(&Value::Null);
            let response = match method_name {
                "fs/read_text_file" => {
                    handle_fs_read_text_file(req_id, params, &canonical_worktree).await
                }
                "session/request_permission" => {
                    let (resp, rejected_path) =
                        handle_request_permission(req_id, params, &canonical_worktree);
                    if let Some(path) = rejected_path {
                        let clean = redact_secrets(&path, &secrets);
                        let notice = format!("cancelled permission outside workspace: {clean}");
                        raw_log.push_line(&notice);
                        emit_event(req, RpcTurnEvent::Status(notice));
                    }
                    resp
                }
                _ => jsonrpc_error_response(
                    req_id,
                    JSONRPC_METHOD_NOT_FOUND,
                    "method not supported in headless factory turn",
                ),
            };
            if let Err(err) = send_json_line(&mut stdin, &response, overall_deadline).await {
                raw_log.push_line(&format!(
                    "failed to reply to server request {method_name}: {err}"
                ));
            }
            continue;
        }

        // Response to session/prompt (id == 5 and no "method").
        if method.is_none() && msg.get("id").and_then(Value::as_u64) == Some(ID_SESSION_PROMPT) {
            if let Some(err_obj) = non_null_field(&msg, "error") {
                let err_summary = redact_secrets(&jsonrpc_error_summary(err_obj), &secrets);
                raw_log.push_line(&format!("session/prompt error: {err_summary}"));
                if last_message.is_empty() {
                    last_message.push_str(&err_summary);
                }
                if is_acp_quota_error(err_obj, &err_summary) {
                    quota_limited = true;
                    quota_reset_at = extract_reset_timestamp(err_obj);
                    emit_event(
                        req,
                        RpcTurnEvent::RateLimit {
                            summary: err_summary,
                            resets_at: quota_reset_at,
                        },
                    );
                }
                status = RunStatus::Error;
            } else if let Some(result) = non_null_field(&msg, "result") {
                if let Some(m) = extract_model_setting(result) {
                    observed_model = Some(m);
                }
                if let Some(e) = extract_effort_setting(result) {
                    observed_effort = Some(e);
                }
                if let Some(result_usage) = result
                    .get("usage")
                    .and_then(|u| parse_usage_update(u, usage))
                {
                    usage = Some(result_usage);
                    emit_event(req, RpcTurnEvent::Usage(result_usage));
                }
                let stop_reason = result
                    .get("stopReason")
                    .or_else(|| result.get("stop_reason"))
                    .and_then(Value::as_str);
                status = match stop_reason {
                    Some("end_turn" | "max_tokens") | None => RunStatus::Pass,
                    Some("cancelled" | "refusal") => {
                        raw_log.push_line(&format!(
                            "session/prompt stopped with reason: {}",
                            stop_reason.unwrap_or("unknown")
                        ));
                        RunStatus::Error
                    }
                    Some(other) => {
                        raw_log
                            .push_line(&format!("session/prompt unexpected stopReason: {other}"));
                        RunStatus::Error
                    }
                };
            } else {
                raw_log.push_line("session/prompt response missing result and error");
                status = RunStatus::Error;
            }
            turn_finished = true;
            break;
        }

        // Notification (method == "session/update").
        if method == Some("session/update") {
            let params = msg.get("params").unwrap_or(&Value::Null);
            let update = params.get("update").unwrap_or(params);
            if let Some(m) = extract_model_setting(update) {
                observed_model = Some(m);
            }
            if let Some(e) = extract_effort_setting(update) {
                observed_effort = Some(e);
            }
            let update_kind = update
                .get("sessionUpdate")
                .or_else(|| update.get("type"))
                .and_then(Value::as_str);
            match update_kind {
                Some("agent_message_chunk") => {
                    if let Some(text) = extract_message_chunk_text(update)
                        && !text.is_empty()
                    {
                        let redacted = redact_secrets(text, &secrets);
                        last_message.push_str(&redacted);
                        emit_event(req, RpcTurnEvent::AssistantDelta(redacted));
                    }
                }
                Some("tool_call" | "tool_call_update") => {
                    let (tool, detail) = extract_tool_activity(update, &secrets);
                    emit_event(req, RpcTurnEvent::ToolActivity { tool, detail });
                }
                Some("usage_update") => {
                    let source = update.get("usage").unwrap_or(update);
                    if let Some(updated) = parse_usage_update(source, usage) {
                        usage = Some(updated);
                        emit_event(req, RpcTurnEvent::Usage(updated));
                    }
                }
                _ => {}
            }
        }
    }

    drop(stdin);
    let _ = child.terminate().await;
    let stderr = collect_stderr(stderr_task, &secrets).await;
    if !stderr.is_empty() {
        raw_log.push_line("stderr:");
        raw_log.push_str(&stderr);
    }

    if !turn_finished {
        let mut msg = String::from("agy acp closed stdout before session/prompt completed");
        if !stderr.trim().is_empty() {
            msg.push_str(": ");
            msg.push_str(stderr.trim());
        }
        return Err(RpcDriverError::TurnFailed(msg));
    }

    if status == RunStatus::Error
        && !quota_limited
        && cli_quota_error(AgentCli::Antigravity, "", &stderr)
    {
        quota_limited = true;
    }

    let final_model = observed_model
        .or_else(|| req.model.and_then(clean_setting).map(str::to_owned))
        .map(|m| redact_secrets(&m, &secrets));
    let final_effort = observed_effort
        .or_else(|| req.effort.and_then(clean_setting).map(str::to_owned))
        .map(|e| redact_secrets(&e, &secrets));
    let final_transcript = (!transcript.is_empty()).then(|| transcript.into_string());

    Ok(RpcTurnOutcome {
        status,
        last_message: last_message.into_string(),
        usage,
        model: final_model,
        effort: final_effort,
        quota_limited,
        quota_reset_at,
        transcript: final_transcript,
        raw_log: raw_log.into_string(),
    })
}

fn build_spawn_command(req: &RpcTurnRequest<'_>) -> Result<SandboxedCommand, RpcDriverError> {
    let program = factory_sandbox::find_on_path("agy").unwrap_or_else(|| PathBuf::from("agy"));
    let gemini_home = req
        .env
        .get("GEMINI_HOME")
        .filter(|path| req.managed_oauth && Path::new(path).is_absolute())
        .ok_or_else(|| {
            RpcDriverError::Sandbox(SandboxError::Policy(
                "Antigravity requires an isolated managed profile from Settings > Providers".into(),
            ))
        })?;
    let mut args = vec![
        "acp".to_owned(),
        "--gemini-dir".to_owned(),
        gemini_home.clone(),
        "--app-data-dir".to_owned(),
        "antigravity-acp".to_owned(),
    ];
    args.extend(req.extra_cli_args.iter().cloned());

    Ok(SandboxedCommand {
        program,
        args,
        cwd: req.worktree.to_path_buf(),
        env: req.env.clone(),
        stdin: None,
        timeout: req.timeout,
    })
}

fn collect_redaction_secrets<'a>(req: &'a RpcTurnRequest<'a>) -> Vec<&'a str> {
    let mut secrets = Vec::new();
    if let Some(nonce) = req.mcp_nonce
        && !nonce.is_empty()
    {
        secrets.push(nonce);
    }
    if let Some(proxy_nonce) = req.env.get("FACTORY_PROXY_NONCE")
        && !proxy_nonce.is_empty()
    {
        secrets.push(proxy_nonce.as_str());
    }
    secrets
}

fn redact_secrets(input: &str, secrets: &[&str]) -> String {
    let mut out = input.to_owned();
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[redacted]");
        }
    }
    out
}

fn non_null_field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|v| !v.is_null())
}

fn clean_setting(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty() && !trimmed.chars().any(char::is_control)).then_some(trimmed)
}

fn extract_model_setting(value: &Value) -> Option<String> {
    [
        value.get("modelId"),
        value.get("model"),
        value.get("models").and_then(|m| m.get("currentModelId")),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(clean_setting)
    .filter(|m| !m.eq_ignore_ascii_case("unknown"))
    .map(str::to_owned)
}

fn extract_effort_setting(value: &Value) -> Option<String> {
    [
        value.get("thoughtLevel"),
        value.get("thought_level"),
        value.get("effort"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find_map(clean_setting)
    .map(str::to_owned)
}

fn extract_message_chunk_text(update: &Value) -> Option<&str> {
    update
        .get("content")
        .and_then(|content| {
            content
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| content.as_str())
        })
        .or_else(|| update.get("delta").and_then(Value::as_str))
        .or_else(|| update.get("text").and_then(Value::as_str))
}

fn extract_tool_activity(update: &Value, secrets: &[&str]) -> (String, Option<String>) {
    let kind = update
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let title = update
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let status = update
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (raw_tool, raw_detail) = match (kind, title, status) {
        (Some(k), Some(t), Some(s)) => (k.to_owned(), Some(format!("{t} ({s})"))),
        (Some(k), Some(t), None) => (k.to_owned(), Some(t.to_owned())),
        (Some(k), None, Some(s)) => (k.to_owned(), Some(s.to_owned())),
        (Some(k), None, None) => (k.to_owned(), None),
        (None, Some(t), Some(s)) => (t.to_owned(), Some(s.to_owned())),
        (None, Some(t), None) => (t.to_owned(), None),
        (None, None, Some(s)) => ("tool_call".to_owned(), Some(s.to_owned())),
        (None, None, None) => ("tool_call".to_owned(), None),
    };

    (
        redact_secrets(&raw_tool, secrets),
        raw_detail.map(|d| redact_secrets(&d, secrets)),
    )
}

fn parse_usage_update(value: &Value, prev: Option<UsageMetrics>) -> Option<UsageMetrics> {
    let input = first_u64(value, &["inputTokens", "input_tokens"]);
    let cached = first_u64(
        value,
        &[
            "cachedInputTokens",
            "cached_input_tokens",
            "cacheReadTokens",
            "cache_read_tokens",
            "cacheReadInputTokens",
            "cache_read_input_tokens",
        ],
    );
    let output = first_u64(value, &["outputTokens", "output_tokens"]);
    let total_tokens = first_u64(value, &["totalTokens", "total_tokens"]);
    let cost = first_nonneg_f64(
        value,
        &["costUsd", "cost_usd", "totalCostUsd", "total_cost_usd"],
    )
    .or_else(|| {
        value
            .get("cost")
            .and_then(|c| c.get("amount"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
    });

    if input.is_none() && cached.is_none() && output.is_none() && cost.is_none() {
        return None;
    }

    let mut next = prev.unwrap_or_default();
    if let Some(in_tok) = input {
        // Match Antigravity envelope convention when cache_read_tokens is reported separately
        // from non-cached input_tokens (identifiable by total_tokens == input + output).
        let excluded_cache = value.get("cache_read_tokens").is_some()
            && cached.is_some_and(|c| c > 0)
            && output.is_some_and(|out_tok| total_tokens == in_tok.checked_add(out_tok));
        next.input_tokens = if excluded_cache {
            in_tok.saturating_add(cached.unwrap_or(0))
        } else {
            in_tok
        };
    }
    if let Some(cached_tok) = cached {
        next.cached_input_tokens = cached_tok;
    }
    if let Some(out_tok) = output {
        next.output_tokens = out_tok;
    }
    if let Some(usd) = cost {
        next.cost_usd = usd;
    }
    Some(next)
}

fn first_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
}

fn first_nonneg_f64(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
    })
}

fn jsonrpc_error_summary(err_obj: &Value) -> String {
    let code = err_obj.get("code").and_then(Value::as_i64);
    let message = err_obj
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let data = err_obj.get("data").and_then(|d| match d {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Object(map) => map
            .get("message")
            .or_else(|| map.get("details"))
            .or_else(|| map.get("status"))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        _ => None,
    });

    match (code, message, data) {
        (Some(c), Some(m), Some(d)) if !m.contains(&d) => format!("{m} (code {c}: {d})"),
        (Some(c), Some(m), _) => format!("{m} (code {c})"),
        (None, Some(m), Some(d)) if !m.contains(&d) => format!("{m}: {d}"),
        (None, Some(m), _) => m.to_owned(),
        (Some(c), None, Some(d)) => format!("code {c}: {d}"),
        (Some(c), None, None) => format!("JSON-RPC error code {c}"),
        (None, None, Some(d)) => d,
        (None, None, None) => "unknown JSON-RPC error".to_owned(),
    }
}

fn is_acp_quota_error(err_obj: &Value, summary: &str) -> bool {
    if cli_quota_error(AgentCli::Antigravity, "", summary) || provider_quota_error(err_obj) {
        return true;
    }
    if err_obj.get("code").and_then(Value::as_i64) == Some(429) {
        return true;
    }
    if let Some(data) = err_obj.get("data") {
        if provider_quota_error(data) || data.get("status").and_then(Value::as_u64) == Some(429) {
            return true;
        }
        if let Some(s) = data.as_str()
            && (cli_quota_error(AgentCli::Antigravity, "", s) || text_indicates_quota_error(s))
        {
            return true;
        }
    }
    text_indicates_quota_error(summary)
}

fn text_indicates_quota_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("resource_exhausted")
        || lower.contains("resource exhausted")
        || lower.contains("too many requests")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("quota exceeded")
        || lower.contains("insufficient quota")
        || lower.contains("insufficient_quota")
        || lower.contains("usage limit")
        || has_http_429_token(&lower)
}

fn has_http_429_token(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    let needle = b"429";
    if bytes.len() < needle.len() {
        return false;
    }
    for idx in 0..=bytes.len() - needle.len() {
        if &bytes[idx..idx + needle.len()] == needle {
            let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_digit();
            let after_ok =
                idx + needle.len() == bytes.len() || !bytes[idx + needle.len()].is_ascii_digit();
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

fn extract_reset_timestamp(err_obj: &Value) -> Option<i64> {
    let candidates = [err_obj, err_obj.get("data").unwrap_or(&Value::Null)];
    for obj in candidates {
        for key in ["resetsAt", "resets_at", "resetAt", "reset_at"] {
            if let Some(val) = obj.get(key) {
                if let Some(ts) = val.as_i64() {
                    return Some(ts);
                }
                if let Some(s) = val.as_str()
                    && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
                {
                    return Some(dt.timestamp());
                }
            }
        }
    }
    None
}

async fn handle_fs_read_text_file(
    req_id: Value,
    params: &Value,
    canonical_worktree: &Path,
) -> Value {
    let Some(path_str) = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return jsonrpc_error_response(req_id, JSONRPC_INVALID_PARAMS, "missing params.path");
    };

    let line = params.get("line").and_then(Value::as_u64);
    let limit = params.get("limit").and_then(Value::as_u64);
    let worktree = canonical_worktree.to_path_buf();
    let requested = path_str.to_owned();

    let read_result = tokio::task::spawn_blocking(move || {
        read_contained_text_file(&worktree, &requested, line, limit)
    })
    .await;

    match read_result {
        Ok(Ok(content)) => json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "content": content,
            }
        }),
        Ok(Err((code, msg))) => jsonrpc_error_response(req_id, code, &msg),
        Err(join_err) => jsonrpc_error_response(
            req_id,
            JSONRPC_INTERNAL_ERROR,
            &format!("file read task failed: {join_err}"),
        ),
    }
}

fn read_contained_text_file(
    canonical_worktree: &Path,
    path_str: &str,
    line: Option<u64>,
    limit: Option<u64>,
) -> Result<String, (i64, String)> {
    let raw_path = Path::new(path_str);
    let joined = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        canonical_worktree.join(raw_path)
    };

    let canonical_target = match std::fs::canonicalize(&joined) {
        Ok(target) => target,
        Err(err) => {
            let is_symlink =
                std::fs::symlink_metadata(&joined).is_ok_and(|meta| meta.file_type().is_symlink());
            if is_symlink || !is_lexical_path_within(canonical_worktree, &joined) {
                return Err((
                    JSONRPC_PATH_OUTSIDE_WORKSPACE,
                    "path outside workspace".into(),
                ));
            }
            if err.kind() == ErrorKind::NotFound {
                return Err((JSONRPC_FILE_NOT_FOUND, "file not found".into()));
            }
            return Err((JSONRPC_INTERNAL_ERROR, format!("cannot access file: {err}")));
        }
    };

    if !canonical_target.starts_with(canonical_worktree) {
        return Err((
            JSONRPC_PATH_OUTSIDE_WORKSPACE,
            "path outside workspace".into(),
        ));
    }

    let meta = std::fs::symlink_metadata(&canonical_target).map_err(|err| {
        (
            JSONRPC_INTERNAL_ERROR,
            format!("failed to stat target file: {err}"),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err((
            JSONRPC_PATH_OUTSIDE_WORKSPACE,
            "path is not a regular file".into(),
        ));
    }

    let file = File::open(&canonical_target).map_err(|err| {
        (
            JSONRPC_INTERNAL_ERROR,
            format!("failed to open file: {err}"),
        )
    })?;
    let opened_meta = file.metadata().map_err(|err| {
        (
            JSONRPC_INTERNAL_ERROR,
            format!("failed to stat opened file: {err}"),
        )
    })?;
    if !opened_meta.file_type().is_file() {
        return Err((
            JSONRPC_PATH_OUTSIDE_WORKSPACE,
            "path is not a regular file".into(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != opened_meta.dev() || meta.ino() != opened_meta.ino() {
            return Err((
                JSONRPC_PATH_OUTSIDE_WORKSPACE,
                "path outside workspace".into(),
            ));
        }
    }

    let mut bytes = Vec::new();
    let max_plus_one = (MAX_READ_FILE_BYTES as u64).saturating_add(1);
    file.take(max_plus_one)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            (
                JSONRPC_INTERNAL_ERROR,
                format!("failed to read file: {err}"),
            )
        })?;

    let truncated = bytes.len() > MAX_READ_FILE_BYTES;
    if truncated {
        bytes.truncate(MAX_READ_FILE_BYTES);
    }
    let full = bytes_to_bounded_utf8(bytes, truncated);
    Ok(slice_text_lines(&full, line, limit))
}

fn bytes_to_bounded_utf8(mut bytes: Vec<u8>, truncated: bool) -> String {
    if truncated
        && let Err(err) = std::str::from_utf8(&bytes)
        && err.error_len().is_none()
    {
        bytes.truncate(err.valid_up_to());
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn slice_text_lines(content: &str, line: Option<u64>, limit: Option<u64>) -> String {
    if line.is_none() && limit.is_none() {
        return content.to_owned();
    }
    let start = line
        .unwrap_or(1)
        .saturating_sub(1)
        .try_into()
        .unwrap_or(usize::MAX);
    let iter = content.lines().skip(start);
    let selected: Vec<&str> = match limit {
        Some(lim) => iter.take(lim.try_into().unwrap_or(usize::MAX)).collect(),
        None => iter.collect(),
    };
    selected.join("\n")
}

fn is_lexical_path_within(canonical_worktree: &Path, candidate: &Path) -> bool {
    let mut normalized = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return false;
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized.starts_with(canonical_worktree)
}

fn is_location_within_worktree(canonical_worktree: &Path, path_str: &str) -> bool {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        return false;
    }
    let raw = Path::new(trimmed);
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        canonical_worktree.join(raw)
    };

    if let Ok(canon) = std::fs::canonicalize(&joined) {
        return canon.starts_with(canonical_worktree);
    }

    if std::fs::symlink_metadata(&joined).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return false;
    }

    // Walk components so non-existent targets (e.g. newly created files) validate their
    // nearest existing ancestor without allowing symlink or `..` escapes.
    let mut current = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => current.push(prefix.as_os_str()),
            Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !current.pop() {
                    return false;
                }
            }
            Component::Normal(part) => {
                current.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&current)
                    && meta.file_type().is_symlink()
                {
                    let Ok(resolved) = std::fs::canonicalize(&current) else {
                        return false;
                    };
                    if !resolved.starts_with(canonical_worktree) {
                        return false;
                    }
                    current = resolved;
                }
            }
        }
    }

    let mut ancestor = current.as_path();
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return false;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = ancestor.parent() else {
            return false;
        };
        ancestor = parent;
    }
    let Ok(mut resolved) = std::fs::canonicalize(ancestor) else {
        return false;
    };
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    resolved.starts_with(canonical_worktree)
}

fn handle_request_permission(
    req_id: Value,
    params: &Value,
    canonical_worktree: &Path,
) -> (Value, Option<String>) {
    let tool_call = params.get("toolCall").or_else(|| params.get("tool_call"));
    if let Some(locations) = tool_call
        .and_then(|tc| tc.get("locations"))
        .and_then(Value::as_array)
    {
        for loc in locations {
            let loc_path = loc
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| loc.as_str());
            if let Some(path) = loc_path
                && !is_location_within_worktree(canonical_worktree, path)
            {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "outcome": {
                            "outcome": "cancelled",
                        }
                    }
                });
                return (resp, Some(path.to_owned()));
            }
        }
    }

    let option_id = select_allow_permission_option(params.get("options"));
    let outcome = match option_id {
        Some(selected) => json!({
            "outcome": "selected",
            "optionId": selected,
        }),
        None => json!({
            "outcome": "cancelled",
        }),
    };

    (
        json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "outcome": outcome,
            }
        }),
        None,
    )
}

fn select_allow_permission_option(options: Option<&Value>) -> Option<String> {
    let list = options?.as_array()?;
    for desired in ["allow_once", "allow_always"] {
        if let Some(id) = list.iter().find_map(|opt| {
            let kind = opt.get("kind").and_then(Value::as_str);
            let opt_id = opt
                .get("optionId")
                .or_else(|| opt.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            if kind == Some(desired) {
                Some(opt_id.unwrap_or(desired).to_owned())
            } else {
                None
            }
        }) {
            return Some(id);
        }
    }
    for desired in ["allow_once", "allow_always"] {
        if let Some(id) = list.iter().find_map(|opt| {
            let opt_id = opt
                .get("optionId")
                .or_else(|| opt.get("id"))
                .and_then(Value::as_str)?;
            (opt_id == desired).then(|| opt_id.to_owned())
        }) {
            return Some(id);
        }
    }
    None
}

fn jsonrpc_error_response(req_id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

async fn send_json_line(
    stdin: &mut ChildStdin,
    payload: &Value,
    deadline: Instant,
) -> std::io::Result<()> {
    let mut encoded = serde_json::to_string(payload)
        .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;
    encoded.push('\n');
    match tokio::time::timeout_at(deadline, async {
        stdin.write_all(encoded.as_bytes()).await?;
        stdin.flush().await
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            ErrorKind::TimedOut,
            "timed out writing JSON-RPC frame",
        )),
    }
}

async fn await_handshake_response(
    stdin: &mut ChildStdin,
    stdout_reader: &mut BufReader<ChildStdout>,
    expected_id: u64,
    deadline: Instant,
    transcript: &mut BoundedBuffer,
    raw_log: &mut BoundedBuffer,
    secrets: &[&str],
) -> Result<Value, String> {
    loop {
        let line_result = match tokio::time::timeout_at(
            deadline,
            read_bounded_line(stdout_reader, MAX_LINE_BYTES),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => {
                return Err(format!(
                    "timed out waiting for agy acp handshake response id={expected_id}"
                ));
            }
        };

        let raw_line = match line_result {
            Ok(ReadLineOutcome::Line(line)) => line,
            Ok(ReadLineOutcome::TooLong) => {
                return Err(format!(
                    "agy acp handshake frame exceeded {MAX_LINE_BYTES} bytes"
                ));
            }
            Ok(ReadLineOutcome::Eof) => {
                return Err(format!(
                    "agy acp exited before handshake response id={expected_id}"
                ));
            }
            Err(io_err) => {
                return Err(format!("agy acp handshake stdout read error: {io_err}"));
            }
        };

        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let redacted = redact_secrets(trimmed, secrets);
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(val) => {
                transcript.push_line(&redacted);
                val
            }
            Err(_) => {
                raw_log.push_line(&redacted);
                continue;
            }
        };

        let has_id = non_null_field(&msg, "id").is_some();
        let method = msg.get("method").and_then(Value::as_str);

        if has_id && method.is_some() {
            if let Some(req_id) = msg.get("id").cloned() {
                let err_resp = jsonrpc_error_response(
                    req_id,
                    JSONRPC_METHOD_NOT_FOUND,
                    "method not supported during handshake",
                );
                let _ = send_json_line(stdin, &err_resp, deadline).await;
            }
            continue;
        }

        if method.is_none() && msg.get("id").and_then(Value::as_u64) == Some(expected_id) {
            return Ok(msg);
        }
    }
}

enum ReadLineOutcome {
    Line(String),
    Eof,
    TooLong,
}

async fn read_bounded_line(
    reader: &mut BufReader<ChildStdout>,
    max_bytes: usize,
) -> std::io::Result<ReadLineOutcome> {
    let mut line_buf = Vec::new();
    let mut overflow = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if overflow {
                return Ok(ReadLineOutcome::TooLong);
            }
            if line_buf.is_empty() {
                return Ok(ReadLineOutcome::Eof);
            }
            break;
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            if !overflow {
                if line_buf.len().saturating_add(newline_pos) <= max_bytes {
                    line_buf.extend_from_slice(&available[..newline_pos]);
                } else {
                    overflow = true;
                    line_buf.clear();
                }
            }
            reader.consume(newline_pos + 1);
            break;
        }

        let chunk_len = available.len();
        if !overflow {
            if line_buf.len().saturating_add(chunk_len) <= max_bytes {
                line_buf.extend_from_slice(available);
            } else {
                overflow = true;
                line_buf.clear();
            }
        }
        reader.consume(chunk_len);
    }

    if overflow {
        return Ok(ReadLineOutcome::TooLong);
    }
    if line_buf.last() == Some(&b'\r') {
        line_buf.pop();
    }
    Ok(ReadLineOutcome::Line(
        String::from_utf8_lossy(&line_buf).into_owned(),
    ))
}

async fn drain_bounded(mut reader: impl AsyncRead + Unpin, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    while let Ok(n @ 1..) = reader.read(&mut buf).await {
        let take = n.min(cap.saturating_sub(out.len()));
        if take > 0 {
            out.extend_from_slice(&buf[..take]);
        }
    }
    out
}

async fn collect_stderr(task: Option<JoinHandle<Vec<u8>>>, secrets: &[&str]) -> String {
    let Some(task) = task else {
        return String::new();
    };
    let abort = task.abort_handle();
    let bytes = match tokio::time::timeout(STDERR_DRAIN_GRACE, task).await {
        Ok(Ok(bytes)) => bytes,
        _ => {
            abort.abort();
            Vec::new()
        }
    };
    redact_secrets(&String::from_utf8_lossy(&bytes), secrets)
}

fn abort_stderr(task: Option<JoinHandle<Vec<u8>>>) {
    if let Some(task) = task {
        task.abort();
    }
}

fn append_stderr_context(mut msg: String, stderr: &str) -> String {
    let trimmed = stderr.trim();
    if !trimmed.is_empty() {
        msg.push_str(" (stderr: ");
        let preview: String = trimmed.chars().take(512).collect();
        msg.push_str(&preview);
        msg.push(')');
    }
    msg
}

struct BoundedBuffer {
    buf: String,
    cap: usize,
    truncated: bool,
}

impl BoundedBuffer {
    fn new(cap: usize) -> Self {
        Self {
            buf: String::new(),
            cap,
            truncated: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    fn push_str(&mut self, text: &str) {
        if self.truncated || text.is_empty() {
            return;
        }
        let remaining = self.cap.saturating_sub(self.buf.len());
        if remaining == 0 {
            self.truncated = true;
            return;
        }
        if text.len() <= remaining {
            self.buf.push_str(text);
        } else {
            let mut end = remaining;
            while end > 0 && !text.is_char_boundary(end) {
                end -= 1;
            }
            self.buf.push_str(&text[..end]);
            self.truncated = true;
        }
    }

    fn push_line(&mut self, line: &str) {
        if self.truncated {
            return;
        }
        if !self.buf.is_empty() && !self.buf.ends_with('\n') {
            self.push_str("\n");
        }
        self.push_str(line);
        self.push_str("\n");
    }

    fn into_string(self) -> String {
        self.buf
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use factory_core::{SandboxMode, SandboxNetwork, SandboxPolicy, SandboxSpec};
    use factory_sandbox::{SandboxedChild, spawn_sandboxed_process};
    use std::{
        collections::BTreeMap,
        os::unix::fs::symlink,
        sync::{Arc, Mutex},
    };

    struct ScriptLauncher {
        interpreter: &'static str,
        script_path: PathBuf,
        seen_args: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl ScriptLauncher {
        fn new(script_path: PathBuf) -> Self {
            Self {
                interpreter: "python3",
                script_path,
                seen_args: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn shell(script_path: PathBuf) -> Self {
            Self {
                interpreter: "/bin/sh",
                script_path,
                seen_args: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl RpcProcessLauncher for ScriptLauncher {
        fn spawn(
            &self,
            spec: &SandboxSpec,
            command: &SandboxedCommand,
        ) -> Result<SandboxedChild, SandboxError> {
            self.seen_args.lock().unwrap().push(command.args.clone());
            let mut mock_spec = spec.clone();
            mock_spec.policy.mode = SandboxMode::Disabled;
            let mock_cmd = SandboxedCommand {
                program: PathBuf::from(self.interpreter),
                args: vec![self.script_path.to_string_lossy().into_owned()],
                cwd: command.cwd.clone(),
                env: command.env.clone(),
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
                    ErrorKind::NotFound,
                    "agy binary not found",
                ))),
                "policy" => Err(SandboxError::Policy("strict sandbox denied".into())),
                _ => Err(SandboxError::Unavailable("seatbelt unavailable".into())),
            }
        }
    }

    fn test_env(root: &Path) -> BTreeMap<String, String> {
        BTreeMap::from([(
            "GEMINI_HOME".into(),
            root.join("ephemeral-gemini").display().to_string(),
        )])
    }

    fn test_spec(worktree: &Path) -> SandboxSpec {
        SandboxSpec {
            worktree: worktree.to_path_buf(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: Vec::new(),
                writable: Vec::new(),
                deny_read: Vec::new(),
                deny_write: Vec::new(),
                network: SandboxNetwork::Denied,
            },
        }
    }

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    #[tokio::test]
    async fn happy_path_mcp_fs_containment_permissions_and_updates() {
        let outer = tempfile::tempdir().unwrap();
        let worktree = outer.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join("inside.txt"), "alpha\nbeta\ngamma\ndelta\n").unwrap();

        let outside_file = outer.path().join("outside.txt");
        std::fs::write(&outside_file, "top-secret-outside\n").unwrap();
        symlink(&outside_file, worktree.join("escape_link.txt")).unwrap();

        let script = write_script(
            outer.path(),
            "mock_acp_happy.py",
            r#"
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)

# 1. initialize
m = recv()
assert m["method"] == "initialize"
assert m["params"]["protocolVersion"] == 1
assert m["params"]["clientCapabilities"]["fs"]["readTextFile"] is True
assert m["params"]["clientCapabilities"]["fs"]["writeTextFile"] is False
assert m["params"]["clientCapabilities"]["terminal"] is False
send({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": 1}})

# 2. session/new
m = recv()
assert m["method"] == "session/new"
servers = m["params"]["mcpServers"]
assert len(servers) == 1
assert servers[0]["type"] == "http"
assert servers[0]["name"] == "factory"
assert servers[0]["url"] == "http://127.0.0.1:43210/mcp"
assert servers[0]["headers"] == [{"name": "Authorization", "value": "Bearer mcp-test-nonce-0001"}]
# Echo nonce in stderr and update to verify redaction
sys.stderr.write("debug leaked mcp-test-nonce-0001\n")
sys.stderr.flush()
send({"jsonrpc": "2.0", "id": m["id"], "result": {"sessionId": "sess-42"}})

# 3. session/set_model
m = recv()
assert m["method"] == "session/set_model"
assert m["params"]["sessionId"] == "sess-42"
assert m["params"]["modelId"] == "gemini-2.5-pro"
send({"jsonrpc": "2.0", "id": m["id"], "result": {"modelId": "gemini-2.5-pro"}})

# 4. session/set_config_option (simulate older agy returning -32601)
m = recv()
assert m["method"] == "session/set_config_option"
assert m["params"]["configId"] == "thought_level"
assert m["params"]["value"] == "high"
send({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32601, "message": "Method not found"}})

# 5. session/prompt
m = recv()
assert m["method"] == "session/prompt"
prompt_id = m["id"]
assert m["params"]["sessionId"] == "sess-42"

# Server request 1: in-worktree fs/read_text_file with line & limit
send({
    "jsonrpc": "2.0",
    "id": 101,
    "method": "fs/read_text_file",
    "params": {"path": "inside.txt", "line": 2, "limit": 2},
})
r = recv()
assert r["id"] == 101
assert r["result"]["content"] == "beta\ngamma"

# Server request 2: traversal escape ../outside.txt -> -32003
send({
    "jsonrpc": "2.0",
    "id": 102,
    "method": "fs/read_text_file",
    "params": {"path": "../outside.txt"},
})
r = recv()
assert r["id"] == 102
assert r["error"]["code"] == -32003

# Server request 3: symlink escape -> -32003
send({
    "jsonrpc": "2.0",
    "id": 103,
    "method": "fs/read_text_file",
    "params": {"path": "escape_link.txt"},
})
r = recv()
assert r["id"] == 103
assert r["error"]["code"] == -32003

# Server request 4: permission inside worktree -> selected allow_once
send({
    "jsonrpc": "2.0",
    "id": 104,
    "method": "session/request_permission",
    "params": {
        "sessionId": "sess-42",
        "toolCall": {
            "toolCallId": "tc-1",
            "title": "Edit inside.txt",
            "locations": [{"path": "inside.txt"}],
        },
        "options": [
            {"optionId": "opt-allow-1", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "opt-deny-1", "name": "Deny", "kind": "reject_once"},
        ],
    },
})
r = recv()
assert r["id"] == 104
assert r["result"]["outcome"] == {"outcome": "selected", "optionId": "opt-allow-1"}

# Server request 5: permission outside worktree -> cancelled
send({
    "jsonrpc": "2.0",
    "id": 105,
    "method": "session/request_permission",
    "params": {
        "sessionId": "sess-42",
        "toolCall": {
            "toolCallId": "tc-2",
            "title": "Edit outside.txt",
            "locations": [{"path": "../outside.txt"}],
        },
        "options": [
            {"optionId": "opt-allow-1", "name": "Allow once", "kind": "allow_once"},
        ],
    },
})
r = recv()
assert r["id"] == 105
assert r["result"]["outcome"] == {"outcome": "cancelled"}

# Server request 6: unknown method -> -32601
send({"jsonrpc": "2.0", "id": 106, "method": "terminal/create", "params": {}})
r = recv()
assert r["id"] == 106
assert r["error"]["code"] == -32601

# Notifications
send({
    "jsonrpc": "2.0",
    "method": "session/update",
    "params": {
        "sessionId": "sess-42",
        "update": {
            "sessionUpdate": "tool_call",
            "title": "Edit inside.txt",
            "kind": "edit",
            "status": "in_progress",
        },
    },
})
send({
    "jsonrpc": "2.0",
    "method": "session/update",
    "params": {
        "sessionId": "sess-42",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Hello "},
        },
    },
})
send({
    "jsonrpc": "2.0",
    "method": "session/update",
    "params": {
        "sessionId": "sess-42",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "world (echo mcp-test-nonce-0001)!"},
        },
    },
})
send({
    "jsonrpc": "2.0",
    "method": "session/update",
    "params": {
        "sessionId": "sess-42",
        "update": {
            "sessionUpdate": "usage_update",
            "inputTokens": 1200,
            "cachedInputTokens": 400,
            "outputTokens": 300,
            "costUsd": 0.025,
        },
    },
})

# Final response
send({
    "jsonrpc": "2.0",
    "id": prompt_id,
    "result": {"stopReason": "end_turn"},
})
"#,
        );

        let launcher = ScriptLauncher::new(script);
        let events: Arc<Mutex<Vec<RpcTurnEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_events = Arc::clone(&events);
        let sink = Arc::new(move |ev: RpcTurnEvent| {
            sink_events.lock().unwrap().push(ev);
        });

        let mut env = BTreeMap::new();
        env.insert(
            "GEMINI_HOME".to_owned(),
            outer
                .path()
                .join("ephemeral-gemini")
                .to_string_lossy()
                .into_owned(),
        );
        let extra_args = vec!["--verbose".to_owned()];
        let spec = test_spec(&worktree);
        let req = RpcTurnRequest {
            cli: AgentCli::Antigravity,
            prompt: "fix the bug",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &extra_args,
            model: Some("gemini-2.5-pro"),
            effort: Some("high"),
            managed_oauth: true,
            timeout: Duration::from_secs(10),
            max_budget_usd: None,
            mcp_url: Some("http://127.0.0.1:43210/mcp"),
            mcp_nonce: Some("mcp-test-nonce-0001"),
            event_sink: Some(sink),
        };

        let outcome = run_turn(&req, &launcher).await.unwrap();
        assert_eq!(outcome.status, RunStatus::Pass);
        assert_eq!(outcome.last_message, "Hello world (echo [redacted])!");
        assert_eq!(outcome.model.as_deref(), Some("gemini-2.5-pro"));
        assert!(!outcome.quota_limited);

        let usage = outcome.usage.unwrap();
        assert_eq!(usage.input_tokens, 1200);
        assert_eq!(usage.cached_input_tokens, 400);
        assert_eq!(usage.output_tokens, 300);
        assert!((usage.cost_usd - 0.025).abs() < 1e-9);

        // Verify mcp_nonce is NEVER leaked in raw_log, transcript, or last_message.
        assert!(!outcome.raw_log.contains("mcp-test-nonce-0001"));
        assert!(
            !outcome
                .transcript
                .as_deref()
                .unwrap_or("")
                .contains("mcp-test-nonce-0001")
        );
        assert!(!outcome.last_message.contains("mcp-test-nonce-0001"));

        // Verify spawn args matched T3 Code Nightly buildAntigravityAcpSpawnInput.
        let seen = launcher.seen_args.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0],
            vec![
                "acp".to_owned(),
                "--gemini-dir".to_owned(),
                env["GEMINI_HOME"].clone(),
                "--app-data-dir".to_owned(),
                "antigravity-acp".to_owned(),
                "--verbose".to_owned(),
            ]
        );

        // Verify emitted structured events.
        let captured = events.lock().unwrap();
        assert!(
            captured
                .iter()
                .any(|e| matches!(e, RpcTurnEvent::Status(s) if s == "agy acp session ready"))
        );
        assert!(captured.iter().any(|e| matches!(
            e,
            RpcTurnEvent::ToolActivity { tool, detail }
                if tool == "edit" && detail.as_deref() == Some("Edit inside.txt (in_progress)")
        )));
        assert!(
            captured
                .iter()
                .any(|e| matches!(e, RpcTurnEvent::AssistantDelta(d) if d == "Hello "))
        );
        assert!(captured.iter().any(|e| matches!(
            e,
            RpcTurnEvent::Usage(u) if u.input_tokens == 1200 && u.output_tokens == 300
        )));
    }

    #[tokio::test]
    async fn startup_failure_returns_fallback_eligible_error() {
        let outer = tempfile::tempdir().unwrap();
        let worktree = outer.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        // Case 1: initialize returns JSON-RPC error.
        let err_script = write_script(
            outer.path(),
            "mock_acp_init_err.py",
            r#"
import json, sys
m = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": m["id"], "error": {"code": -32000, "message": "init failed"}}) + "\n")
sys.stdout.flush()
"#,
        );
        let spec = test_spec(&worktree);
        let env = test_env(outer.path());
        let req = RpcTurnRequest {
            cli: AgentCli::Antigravity,
            prompt: "hello",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };
        let err = run_turn(&req, &ScriptLauncher::new(err_script))
            .await
            .unwrap_err();
        assert!(err.is_fallback_eligible());
        assert!(matches!(err, RpcDriverError::StartupUnavailable(_)));

        // Case 2: immediate EOF before initialize response.
        let eof_script = write_script(outer.path(), "mock_acp_eof.py", "import sys\nsys.exit(1)\n");
        let err = run_turn(&req, &ScriptLauncher::new(eof_script))
            .await
            .unwrap_err();
        assert!(err.is_fallback_eligible());
        assert!(matches!(err, RpcDriverError::StartupUnavailable(_)));
    }

    #[tokio::test]
    async fn quota_error_marks_turn_failed_and_quota_limited() {
        let outer = tempfile::tempdir().unwrap();
        let worktree = outer.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();

        let script = write_script(
            outer.path(),
            "mock_acp_quota.py",
            r#"
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

m = json.loads(sys.stdin.readline())
send({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": 1}})
m = json.loads(sys.stdin.readline())
send({"jsonrpc": "2.0", "id": m["id"], "result": {"sessionId": "sess-quota"}})
m = json.loads(sys.stdin.readline())
send({
    "jsonrpc": "2.0",
    "id": m["id"],
    "error": {
        "code": 429,
        "message": "RESOURCE_EXHAUSTED: HTTP 429 quota exceeded",
        "data": {"resetsAt": 1900000000},
    },
})
"#,
        );

        let spec = test_spec(&worktree);
        let env = test_env(outer.path());
        let req = RpcTurnRequest {
            cli: AgentCli::Antigravity,
            prompt: "hello",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        let outcome = run_turn(&req, &ScriptLauncher::new(script)).await.unwrap();
        assert_eq!(outcome.status, RunStatus::Error);
        assert!(outcome.quota_limited);
        assert_eq!(outcome.quota_reset_at, Some(1_900_000_000));
    }

    #[tokio::test]
    async fn timeout_sends_session_cancel_and_reaps_process_group() {
        let outer = tempfile::tempdir().unwrap();
        let worktree = outer.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let cancel_marker = outer.path().join("cancel_received.json");
        let child_pid_file = outer.path().join("grandchild.pid");

        let script = write_script(
            outer.path(),
            "mock_acp_timeout.sh",
            &format!(
                r#"#!/bin/sh
IFS= read -r _init
printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}'
IFS= read -r _sess
printf '%s\n' '{{"jsonrpc":"2.0","id":2,"result":{{"sessionId":"sess-timeout"}}}}'
IFS= read -r _prompt
sleep 60 </dev/null >/dev/null 2>&1 &
printf '%s\n' "$!" > "{pid_path}.tmp"
mv "{pid_path}.tmp" "{pid_path}"
if IFS= read -r cancel_line; then
    printf '%s\n' "$cancel_line" > "{marker_path}.tmp"
    mv "{marker_path}.tmp" "{marker_path}"
fi
sleep 30
"#,
                pid_path = child_pid_file.display(),
                marker_path = cancel_marker.display(),
            ),
        );

        let spec = test_spec(&worktree);
        let env = test_env(outer.path());
        let req = RpcTurnRequest {
            cli: AgentCli::Antigravity,
            prompt: "hang forever",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            timeout: Duration::from_secs(2),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        let err = run_turn(&req, &ScriptLauncher::shell(script))
            .await
            .unwrap_err();
        assert!(
            matches!(err, RpcDriverError::TimedOut),
            "expected TimedOut, got: {err:?}"
        );
        assert!(!err.is_fallback_eligible());

        let cancel_raw = std::fs::read_to_string(&cancel_marker).unwrap();
        let cancel_msg: Value = serde_json::from_str(cancel_raw.trim()).unwrap();
        assert_eq!(cancel_msg["method"], "session/cancel");
        assert_eq!(cancel_msg["params"]["sessionId"], "sess-timeout");

        // Verify grandchild in process group was reaped.
        let pid: i32 = std::fs::read_to_string(&child_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let mut alive = true;
        for _ in 0..60 {
            // SAFETY: kill(pid, 0) only probes process existence.
            let rc = unsafe { libc::kill(pid, 0) };
            if rc != 0 {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(!alive, "grandchild pid {pid} should have been reaped");
    }

    #[tokio::test]
    async fn spawn_error_mapping_preserves_sandbox_policy_and_unavailable() {
        let outer = tempfile::tempdir().unwrap();
        let worktree = outer.path().join("wt");
        std::fs::create_dir_all(&worktree).unwrap();
        let spec = test_spec(&worktree);
        let env = test_env(outer.path());
        let req = RpcTurnRequest {
            cli: AgentCli::Antigravity,
            prompt: "hello",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        let empty = BTreeMap::new();
        let missing = RpcTurnRequest {
            env: &empty,
            event_sink: None,
            ..req
        };
        let err = run_turn(&missing, &FailingLauncher { kind: "io" })
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            RpcDriverError::Sandbox(SandboxError::Policy(_))
        ));
        assert!(!err.is_fallback_eligible());

        let io_err = run_turn(&req, &FailingLauncher { kind: "io" })
            .await
            .unwrap_err();
        assert!(matches!(io_err, RpcDriverError::StartupUnavailable(_)));
        assert!(io_err.is_fallback_eligible());

        let policy_err = run_turn(&req, &FailingLauncher { kind: "policy" })
            .await
            .unwrap_err();
        assert!(matches!(
            policy_err,
            RpcDriverError::Sandbox(SandboxError::Policy(_))
        ));
        assert!(!policy_err.is_fallback_eligible());

        let unavail_err = run_turn(
            &req,
            &FailingLauncher {
                kind: "unavailable",
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(
            unavail_err,
            RpcDriverError::Sandbox(SandboxError::Unavailable(_))
        ));
        assert!(!unavail_err.is_fallback_eligible());
    }

    #[tokio::test]
    async fn refusal_stop_reason_and_empty_mcp_with_managed_profile() {
        let outer = tempfile::tempdir().unwrap();
        let worktree = outer.path().join("wt");
        std::fs::create_dir_all(worktree.join("subdir")).unwrap();
        symlink(
            outer.path().join("nonexistent-outside.txt"),
            worktree.join("dangling_escape.txt"),
        )
        .unwrap();

        let script = write_script(
            outer.path(),
            "mock_acp_refusal.py",
            r#"
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def recv():
    return json.loads(sys.stdin.readline())

m = recv()
send({"jsonrpc": "2.0", "id": m["id"], "result": {"protocolVersion": 1}})

m = recv()
assert m["params"]["mcpServers"] == []
send({"jsonrpc": "2.0", "id": m["id"], "result": {"sessionId": "sess-refuse"}})

m = recv()
prompt_id = m["id"]

# Directory read rejected
send({"jsonrpc": "2.0", "id": 201, "method": "fs/read_text_file", "params": {"path": "subdir"}})
r = recv()
assert r["error"]["code"] == -32003

# Dangling symlink rejected
send({"jsonrpc": "2.0", "id": 202, "method": "fs/read_text_file", "params": {"path": "dangling_escape.txt"}})
r = recv()
assert r["error"]["code"] == -32003

send({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "refusal"}})
"#,
        );

        let launcher = ScriptLauncher::new(script);
        let spec = test_spec(&worktree);
        let env = test_env(outer.path());
        let req = RpcTurnRequest {
            cli: AgentCli::Antigravity,
            prompt: "refuse me",
            worktree: &worktree,
            spec: &spec,
            env: &env,
            extra_cli_args: &[],
            model: None,
            effort: None,
            managed_oauth: true,
            timeout: Duration::from_secs(5),
            max_budget_usd: None,
            mcp_url: None,
            mcp_nonce: None,
            event_sink: None,
        };

        let outcome = run_turn(&req, &launcher).await.unwrap();
        assert_eq!(outcome.status, RunStatus::Error);
        assert!(!outcome.quota_limited);

        let seen = launcher.seen_args.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0][2], env["GEMINI_HOME"]);
        assert_eq!(seen[0][4], "antigravity-acp");
    }
}
