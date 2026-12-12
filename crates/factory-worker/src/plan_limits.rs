//! Live subscription plan-limits prober for installed provider CLIs.
//!
//! Uses only official CLI protocols (zero tokens consumed, zero private API scraping):
//! - Codex: `codex app-server` JSON-RPC `account/rateLimits/read`
//! - Claude: `claude -p --input-format stream-json --output-format stream-json --verbose --setting-sources ""` control request `get_usage`
//! - Antigravity: `agy usage --json`
//!
//! Window mapping and pace conventions adapted from `pingdotgg/t3code` (MIT License).

use crate::accounts::AccountPolicy;
use factory_core::{
    AgentCli, FactoryConfig, PlanUsageWindow, PlanWindowKind, ProviderAccount,
    ProviderModelCatalog, ProviderModelInfo, ProviderPlanLimits, SandboxMode, SandboxNetwork,
    SandboxSpec, SandboxedCommand, sha256,
};
use factory_sandbox::{build_default_policy, find_on_path, spawn_sandboxed_process};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};

static DEFAULT_MODELS: OnceLock<Mutex<BTreeMap<AgentCli, String>>> = OnceLock::new();
static MODEL_CATALOGS: OnceLock<Mutex<BTreeMap<AgentCli, ProviderModelCatalog>>> = OnceLock::new();

fn record_default_model(cli: AgentCli, model: String) {
    let trimmed = model.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
        return;
    }
    if let Ok(mut map) = DEFAULT_MODELS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
    {
        map.insert(cli, trimmed.to_owned());
    }
}

/// Returns the default model last observed for `cli` during plan-limits probing, if any.
pub fn cached_default_model(cli: AgentCli) -> Option<String> {
    DEFAULT_MODELS
        .get()
        .and_then(|lock| lock.lock().ok())
        .and_then(|map| map.get(&cli).cloned())
}

pub(crate) fn record_model_catalog(catalog: ProviderModelCatalog) {
    if catalog.models.is_empty() || !catalog.is_valid() {
        return;
    }
    if let Ok(mut map) = MODEL_CATALOGS
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
    {
        map.insert(catalog.provider, catalog);
    }
}

/// Returns all live provider model catalogs observed during worker probes, sorted by provider.
pub(crate) fn cached_model_catalogs() -> Vec<ProviderModelCatalog> {
    MODEL_CATALOGS
        .get()
        .and_then(|lock| lock.lock().ok())
        .map(|map| map.values().cloned().collect())
        .unwrap_or_default()
}

const MAX_CATALOG_MODELS: usize = 128;
const MAX_MODEL_EFFORTS: usize = 16;

fn clean_catalog_text(raw: &str, max_len: usize) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn extract_efforts_from_array(items: &[Value]) -> Vec<String> {
    let mut efforts = Vec::new();
    for item in items {
        let candidate = item.as_str().or_else(|| {
            item.get("reasoningEffort")
                .or_else(|| item.get("reasoning_effort"))
                .or_else(|| item.get("effort"))
                .or_else(|| item.get("value"))
                .or_else(|| item.get("level"))
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
        });
        if let Some(raw) = candidate
            && let Some(clean) = clean_catalog_text(raw, 32)
            && !efforts.contains(&clean)
        {
            efforts.push(clean);
            if efforts.len() >= MAX_MODEL_EFFORTS {
                break;
            }
        }
    }
    efforts
}

fn push_or_merge_model(models: &mut Vec<ProviderModelInfo>, info: ProviderModelInfo) {
    if !info.is_valid() {
        return;
    }
    if let Some(existing) = models.iter_mut().find(|m| m.id == info.id) {
        existing.is_default |= info.is_default;
        if existing.display_name.is_none() {
            existing.display_name = info.display_name;
        }
        for effort in info.supported_efforts {
            if existing.supported_efforts.len() >= MAX_MODEL_EFFORTS {
                break;
            }
            if !existing.supported_efforts.contains(&effort) {
                existing.supported_efforts.push(effort);
            }
        }
        if existing.default_effort.is_none() {
            existing.default_effort = info.default_effort;
        }
    } else if models.len() < MAX_CATALOG_MODELS {
        models.push(info);
    }
}

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_MINS: u32 = 5 * 60;
const WEEK_MINS: u32 = 7 * 24 * 60;
const MONTH_MINS: u32 = 30 * 24 * 60;

fn now_epoch_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn account_fingerprint(
    provider: AgentCli,
    email: &str,
    workspace: Option<&str>,
) -> Option<String> {
    let email = email.trim().to_ascii_lowercase();
    if email.is_empty() {
        return None;
    }
    let mut input = format!("{}:{email}", provider.binary());
    if let Some(ws) = workspace.map(str::trim).filter(|s| !s.is_empty()) {
        input.push(':');
        input.push_str(&ws.to_ascii_lowercase());
    }
    let digest = sha256(input.as_bytes());
    Some(format!("acct_{}", &digest[..16]))
}

fn clamp_percent(value: f64) -> f64 {
    if !value.is_finite() {
        0.0
    } else {
        value.clamp(0.0, 100.0)
    }
}

fn parse_reset_epoch(value: Option<&Value>) -> Option<i64> {
    let val = value?;
    if let Some(n) = val.as_i64() {
        return (n > 0).then_some(n);
    }
    if let Some(n) = val.as_f64() {
        return (n.is_finite() && n > 0.0).then_some(n as i64);
    }
    if let Some(s) = val.as_str()
        && let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s)
    {
        let ts = dt.timestamp();
        return (ts > 0).then_some(ts);
    }
    None
}

fn kind_for_duration(mins: u32) -> PlanWindowKind {
    if mins >= MONTH_MINS {
        PlanWindowKind::Monthly
    } else if mins >= WEEK_MINS {
        PlanWindowKind::Weekly
    } else {
        PlanWindowKind::Session
    }
}

fn label_for_kind(kind: PlanWindowKind) -> &'static str {
    match kind {
        PlanWindowKind::Session => "Session",
        PlanWindowKind::Weekly => "Weekly",
        PlanWindowKind::Monthly => "Monthly",
        PlanWindowKind::Other => "Quota",
    }
}

/// A pool replaces the ambient login. The catalog remains provider-wide, so only
/// the first OAuth entry in priority order may update it, independent of probe order.
struct Probe {
    cli: AgentCli,
    pool_account_id: Option<String>,
    read_limits: bool,
    read_catalog: bool,
}

fn probes(installed: &[AgentCli], local: &FactoryConfig) -> Vec<Probe> {
    let mut targets = Vec::new();
    for &cli in installed {
        let pool = local.accounts.get(&cli);
        let mut first = true;
        for entry in pool.into_iter().flat_map(|pool| &pool.entries) {
            if let ProviderAccount::OAuth { id, .. } = entry {
                targets.push(Probe {
                    cli,
                    pool_account_id: Some(id.clone()),
                    read_limits: true,
                    read_catalog: first,
                });
                first = false;
            }
        }
        if first {
            // A pool containing only API keys has no subscription to query.
            targets.push(Probe {
                cli,
                pool_account_id: None,
                read_limits: pool.is_none(),
                read_catalog: true,
            });
        }
    }
    targets
}

impl Probe {
    async fn read(
        &self,
        checked_at: i64,
        stdin: ChildStdin,
        stdout: ChildStdout,
    ) -> Option<ProviderPlanLimits> {
        match self.cli {
            AgentCli::Codex => probe_codex(checked_at, stdin, stdout, self).await,
            AgentCli::Claude => probe_claude(checked_at, stdin, stdout, self).await,
            AgentCli::Antigravity => None,
        }
    }

    async fn query(
        &self,
        bin: &Path,
        config: &FactoryConfig,
        root: &Path,
        checked_at: i64,
    ) -> Option<ProviderPlanLimits> {
        // Never load project-local settings from a repository or a builder worktree.
        let scratch = tempfile::tempdir().ok()?;
        let cwd = scratch.path().canonicalize().ok()?;
        let mut env = crate::builder::cli_env(self.cli, None, &cwd);
        let args = match self.cli {
            AgentCli::Codex if self.pool_account_id.is_some() => {
                vec!["app-server", "-c", "cli_auth_credentials_store=\"file\""]
            }
            AgentCli::Codex => vec!["app-server"],
            AgentCli::Claude => {
                env.insert("CLAUDE_CODE_SAFE_MODE".into(), "1".into());
                vec![
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--setting-sources",
                    "",
                ]
            }
            AgentCli::Antigravity => Vec::new(),
        };
        if let Some(id) = &self.pool_account_id {
            let mut spec = SandboxSpec {
                policy: build_default_policy(
                    &cwd,
                    std::slice::from_ref(&config.factory.holdouts_dir),
                    Some(root),
                    None,
                    &[],
                    SandboxMode::Strict,
                    SandboxNetwork::Denied,
                ),
                worktree: cwd.clone(),
            };
            spec.policy
                .deny_read
                .extend([root.join("factory.local.toml"), root.join("worktrees")]);
            spec.policy.deny_read.extend(
                config
                    .repos
                    .values()
                    .filter_map(|r| r.path.canonicalize().ok()),
            );
            // No build caches or ambient profiles are writable during a probe.
            spec.policy
                .writable
                .retain(|dir| dir == &cwd || dir == Path::new("/dev"));
            let policy = AccountPolicy::new(config, &mut spec).ok()??;
            policy
                .configure_oauth(self.cli, id, &mut spec, &mut env)
                .ok()?;
            for key in ["HOME", "USERPROFILE", "TMPDIR", "TMP", "TEMP"] {
                env.insert(key.into(), cwd.to_str()?.into());
            }
            let command = SandboxedCommand {
                program: bin.to_owned(),
                args: args.into_iter().map(String::from).collect(),
                cwd,
                env,
                stdin: None,
                timeout: PROBE_TIMEOUT,
            };
            let mut child = spawn_sandboxed_process(&spec, &command).ok()?;
            let mut stderr = child.stderr.take()?;
            let result = tokio::select! {
                result = self.read(checked_at, child.stdin.take()?, child.stdout.take()?) => result,
                // Drain diagnostics without retaining any potentially sensitive content.
                _ = async {
                    let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
                    std::future::pending::<()>().await
                } => None,
            };
            let _ = child.terminate().await;
            return result;
        }
        let mut command = Command::new(bin);
        command
            .env_clear()
            .envs(env)
            .current_dir(cwd)
            .args(args)
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        if self.cli == AgentCli::Antigravity {
            return probe_antigravity(checked_at, command).await;
        }
        let mut child = command.stdin(Stdio::piped()).spawn().ok()?;
        let result = self
            .read(checked_at, child.stdin.take()?, child.stdout.take()?)
            .await;
        let _ = child.kill().await;
        result
    }

    async fn run(
        self,
        bin: &Path,
        config: &FactoryConfig,
        root: &Path,
    ) -> Option<ProviderPlanLimits> {
        let checked_at = now_epoch_sec();
        let result = self.query(bin, config, root, checked_at).await;
        if !self.read_limits {
            return None;
        }
        // Keep the failed slot visible to the Coordinator's refresh clock, without
        // reusing an old login's quota or forwarding CLI errors or profile paths.
        let mut limits = result
            .filter(ProviderPlanLimits::is_valid)
            .unwrap_or_else(|| ProviderPlanLimits {
                provider: self.cli,
                account_id: None,
                pool_account_id: None,
                instance_id: None,
                plan_type: None,
                checked_at,
                windows: vec![],
                error: Some("Plan limits unavailable".into()),
            });
        limits.pool_account_id = self.pool_account_id;
        Some(limits)
    }
}

/// Bound simultaneous CLI processes independently of the number of configured profiles.
pub(crate) async fn probe_installed_plan_limits(
    installed: &[AgentCli],
    config: Arc<FactoryConfig>,
    factory_root: PathBuf,
) -> Vec<ProviderPlanLimits> {
    let mut targets = probes(installed, &config).into_iter();
    let mut set = tokio::task::JoinSet::new();
    let mut results = Vec::new();
    loop {
        while set.len() < 3
            && let Some(target) = targets.next()
        {
            let config = config.clone();
            let root = factory_root.clone();
            set.spawn(async move {
                let bin = resolve_cli_bin(target.cli);
                target.run(&bin, &config, &root).await
            });
        }
        let Some(joined) = set.join_next().await else {
            break;
        };
        if let Ok(Some(limit)) = joined {
            results.push(limit);
        }
    }
    results
}

fn resolve_cli_bin(cli: AgentCli) -> PathBuf {
    find_on_path(cli.binary()).unwrap_or_else(|| PathBuf::from(cli.binary()))
}

async fn probe_codex(
    checked_at: i64,
    mut stdin: ChildStdin,
    stdout: ChildStdout,
    probe: &Probe,
) -> Option<ProviderPlanLimits> {
    let run = async {
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"factory","version":"0.1.0"}}}"#;
        let read = r#"{"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{}}"#;
        let models = r#"{"jsonrpc":"2.0","id":3,"method":"model/list","params":{}}"#;
        let account = r#"{"jsonrpc":"2.0","id":4,"method":"account/read","params":{}}"#;
        stdin.write_all(init.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        if probe.read_limits {
            stdin.write_all(read.as_bytes()).await.ok()?;
            stdin.write_all(b"\n").await.ok()?;
            stdin.write_all(account.as_bytes()).await.ok()?;
            stdin.write_all(b"\n").await.ok()?;
        }
        if probe.read_catalog {
            stdin.write_all(models.as_bytes()).await.ok()?;
            stdin.write_all(b"\n").await.ok()?;
        }
        let _ = stdin.flush().await;

        let mut lines = BufReader::new(stdout).lines();
        let mut limits = None;
        let mut account_id = None;
        let mut got_limits = !probe.read_limits;
        let mut got_models = !probe.read_catalog;
        let mut got_account = !probe.read_limits;
        for _ in 0..64 {
            let Some(line) = lines.next_line().await.ok()? else {
                break;
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match value.get("id").and_then(Value::as_i64) {
                Some(2) => {
                    limits = parse_codex_rate_limits(&value, checked_at);
                    got_limits = true;
                }
                Some(3) if probe.read_catalog => {
                    if let Some(default_model) = parse_codex_default_model(&value) {
                        record_default_model(AgentCli::Codex, default_model);
                    }
                    if let Some(catalog) = parse_codex_model_catalog(&value, checked_at) {
                        record_model_catalog(catalog);
                    }
                    got_models = true;
                }
                Some(4) => {
                    account_id = parse_codex_account_id(&value);
                    got_account = true;
                }
                _ => {}
            }
            if got_limits && got_models && got_account {
                break;
            }
        }
        if let Some(ref mut l) = limits {
            l.account_id = account_id;
        }
        limits
    };
    tokio::time::timeout(PROBE_TIMEOUT, run)
        .await
        .ok()
        .flatten()
}

pub(crate) fn parse_codex_default_model(rpc_response: &Value) -> Option<String> {
    let list = rpc_response
        .get("result")
        .and_then(|r| r.get("data").or_else(|| r.get("models")))
        .and_then(Value::as_array)?;
    list.iter()
        .find(|m| m.get("isDefault").and_then(Value::as_bool) == Some(true))
        .and_then(|m| {
            m.get("model")
                .or_else(|| m.get("id"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_codex_model_catalog(
    rpc_response: &Value,
    updated_at: i64,
) -> Option<ProviderModelCatalog> {
    let list = rpc_response
        .get("result")
        .and_then(|r| r.get("data").or_else(|| r.get("models")))
        .and_then(Value::as_array)?;
    let mut models = Vec::new();
    for item in list {
        let Some(id) = item
            .get("model")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 128))
        else {
            continue;
        };
        let display_name = item
            .get("displayName")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 128));
        let is_default = item
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let supported_efforts = item
            .get("supportedReasoningEfforts")
            .or_else(|| item.get("supportedEfforts"))
            .and_then(Value::as_array)
            .map(|arr| extract_efforts_from_array(arr))
            .unwrap_or_default();
        let default_effort = item
            .get("defaultReasoningEffort")
            .or_else(|| item.get("defaultEffort"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 32));
        push_or_merge_model(
            &mut models,
            ProviderModelInfo {
                id,
                display_name,
                is_default,
                supported_efforts,
                default_effort,
            },
        );
    }
    if models.is_empty() {
        return None;
    }
    let catalog = ProviderModelCatalog {
        provider: AgentCli::Codex,
        models,
        updated_at: updated_at.max(0),
    };
    catalog.is_valid().then_some(catalog)
}

pub(crate) fn parse_claude_default_model(control_response: &Value) -> Option<String> {
    let list = control_response
        .get("response")
        .and_then(|r| r.get("response"))
        .and_then(|r| r.get("models"))
        .and_then(Value::as_array)?;
    list.iter()
        .find(|m| m.get("value").and_then(Value::as_str) == Some("default"))
        .and_then(|m| m.get("resolvedModel").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn parse_claude_model_catalog(
    control_response: &Value,
    updated_at: i64,
) -> Option<ProviderModelCatalog> {
    let list = control_response
        .get("response")
        .and_then(|r| {
            r.get("response")
                .and_then(|inner| inner.get("models"))
                .or_else(|| r.get("models"))
        })
        .and_then(Value::as_array)?;
    let mut models = Vec::new();
    for item in list {
        let value_str = item.get("value").and_then(Value::as_str).map(str::trim);
        let is_default = item
            .get("isDefault")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || value_str == Some("default");
        let raw_id = item
            .get("resolvedModel")
            .and_then(Value::as_str)
            .or_else(|| item.get("id").and_then(Value::as_str))
            .or_else(|| value_str.filter(|v| !v.eq_ignore_ascii_case("default")));
        let Some(id) = raw_id.and_then(|s| clean_catalog_text(s, 128)) else {
            continue;
        };
        let display_name = item
            .get("displayName")
            .or_else(|| item.get("label"))
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 128));
        let default_effort = item
            .get("defaultEffort")
            .or_else(|| item.get("defaultReasoningEffort"))
            .or_else(|| item.get("defaultEffortLevel"))
            .and_then(Value::as_str)
            .and_then(|s| clean_catalog_text(s, 32));
        let mut supported_efforts = item
            .get("supportedEfforts")
            .or_else(|| item.get("efforts"))
            .or_else(|| item.get("supportedEffortLevels"))
            .or_else(|| item.get("supportedReasoningEfforts"))
            .and_then(Value::as_array)
            .map(|arr| extract_efforts_from_array(arr))
            .unwrap_or_default();
        if supported_efforts.is_empty() {
            let advertises_effort = [
                "supportsEffort",
                "supportsThinking",
                "supportsAdaptiveThinking",
                "thinking",
            ]
            .iter()
            .any(|k| item.get(*k).and_then(Value::as_bool) == Some(true))
                || default_effort.is_some();
            if advertises_effort {
                supported_efforts = ["low", "medium", "high", "xhigh"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
            }
        }
        push_or_merge_model(
            &mut models,
            ProviderModelInfo {
                id,
                display_name,
                is_default,
                supported_efforts,
                default_effort,
            },
        );
    }
    if models.is_empty() {
        return None;
    }
    let catalog = ProviderModelCatalog {
        provider: AgentCli::Claude,
        models,
        updated_at: updated_at.max(0),
    };
    catalog.is_valid().then_some(catalog)
}

pub(crate) fn parse_codex_account_id(rpc_response: &Value) -> Option<String> {
    let account = rpc_response.get("result")?.get("account")?;
    let email = account.get("email").and_then(Value::as_str)?;
    let workspace = account
        .get("workspaceId")
        .or_else(|| account.get("accountId"))
        .and_then(Value::as_str);
    account_fingerprint(AgentCli::Codex, email, workspace)
}

pub(crate) fn parse_claude_account_id(control_response: &Value) -> Option<String> {
    let account = control_response
        .get("response")
        .and_then(|r| r.get("response"))
        .and_then(|r| r.get("account"))?;
    let email = account.get("email").and_then(Value::as_str)?;
    let workspace = account
        .get("organizationUuid")
        .or_else(|| account.get("organizationId"))
        .or_else(|| account.get("organization"))
        .and_then(Value::as_str);
    account_fingerprint(AgentCli::Claude, email, workspace)
}

/// Only consider the provider's structured token-count events from the current
/// isolated CLI turn. A model's answer can contain arbitrary JSON examples.
pub(crate) fn codex_rollout_limits(content: &str, checked_at: i64) -> Option<ProviderPlanLimits> {
    content
        .lines()
        .rev()
        .filter(|line| line.contains("rate_limits"))
        .find_map(|line| {
            let event: Value = serde_json::from_str(line).ok()?;
            if event["type"] != "event_msg" || event["payload"]["type"] != "token_count" {
                return None;
            }
            parse_codex_snapshot(event["payload"].get("rate_limits")?, checked_at)
                .filter(|p| !p.windows.is_empty())
        })
}

pub(crate) fn parse_codex_rate_limits(
    rpc_response: &Value,
    checked_at: i64,
) -> Option<ProviderPlanLimits> {
    let result = rpc_response.get("result")?;
    let snapshot = result
        .get("rateLimitsByLimitId")
        .and_then(|m| m.get("codex"))
        .filter(|v| v.is_object())
        .or_else(|| result.get("rateLimits").filter(|v| v.is_object()))?;
    parse_codex_snapshot(snapshot, checked_at)
}

fn parse_codex_snapshot(snapshot: &Value, checked_at: i64) -> Option<ProviderPlanLimits> {
    if let Some(limit_id) = snapshot
        .get("limitId")
        .or_else(|| snapshot.get("limit_id"))
        .and_then(Value::as_str)
        && limit_id != "codex"
    {
        return None;
    }
    let plan_type = snapshot
        .get("planType")
        .or_else(|| snapshot.get("plan_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let is_monthly_plan = matches!(plan_type.as_deref(), Some("free" | "go"));
    let mut windows = Vec::new();
    for (id, fallback_mins) in [
        (
            "primary",
            if is_monthly_plan {
                MONTH_MINS
            } else {
                SESSION_MINS
            },
        ),
        ("secondary", WEEK_MINS),
    ] {
        let Some(win) = snapshot.get(id).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = win
            .get("usedPercent")
            .or_else(|| win.get("used_percent"))
            .and_then(Value::as_f64)
        else {
            continue;
        };
        if !used.is_finite() {
            continue;
        }
        let mins = win
            .get("windowDurationMins")
            .or_else(|| win.get("window_minutes"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|&v| v > 0)
            .unwrap_or(fallback_mins);
        let kind = kind_for_duration(mins);
        windows.push(PlanUsageWindow {
            id: id.to_string(),
            kind,
            label: label_for_kind(kind).to_string(),
            used_percent: clamp_percent(used),
            window_duration_mins: Some(mins),
            resets_at: parse_reset_epoch(win.get("resetsAt").or_else(|| win.get("resets_at"))),
        });
    }
    if let Some(ind) = snapshot.get("individualLimit").filter(|v| v.is_object())
        && let Some(remaining) = ind.get("remainingPercent").and_then(Value::as_f64)
        && remaining.is_finite()
    {
        windows.push(PlanUsageWindow {
            id: "individual".to_string(),
            kind: PlanWindowKind::Monthly,
            label: "Monthly credit limit".to_string(),
            used_percent: clamp_percent(100.0 - remaining),
            window_duration_mins: None,
            resets_at: parse_reset_epoch(ind.get("resetsAt")),
        });
    }
    if windows.is_empty() && plan_type.is_none() {
        return None;
    }
    Some(ProviderPlanLimits {
        provider: AgentCli::Codex,
        account_id: None,
        pool_account_id: None,
        instance_id: None,
        plan_type,
        checked_at,
        windows,
        error: None,
    })
}

async fn probe_claude(
    checked_at: i64,
    mut stdin: ChildStdin,
    stdout: ChildStdout,
    probe: &Probe,
) -> Option<ProviderPlanLimits> {
    let run = async {
        let init =
            r#"{"type":"control_request","request_id":"1","request":{"subtype":"initialize"}}"#;
        let usage =
            r#"{"type":"control_request","request_id":"2","request":{"subtype":"get_usage"}}"#;
        stdin.write_all(init.as_bytes()).await.ok()?;
        stdin.write_all(b"\n").await.ok()?;
        if probe.read_limits {
            stdin.write_all(usage.as_bytes()).await.ok()?;
            stdin.write_all(b"\n").await.ok()?;
        }
        let _ = stdin.flush().await;

        let mut lines = BufReader::new(stdout).lines();
        let mut account_id = None;
        for _ in 0..64 {
            let Some(line) = lines.next_line().await.ok()? else {
                break;
            };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) == Some("control_response") {
                match value
                    .get("response")
                    .and_then(|r| r.get("request_id"))
                    .and_then(Value::as_str)
                {
                    Some("1") => {
                        if probe.read_catalog {
                            if let Some(default_model) = parse_claude_default_model(&value) {
                                record_default_model(AgentCli::Claude, default_model);
                            }
                            if let Some(catalog) = parse_claude_model_catalog(&value, checked_at) {
                                record_model_catalog(catalog);
                            }
                        }
                        if !probe.read_limits {
                            break;
                        }
                        account_id = parse_claude_account_id(&value);
                    }
                    Some("2") => {
                        let mut limits = parse_claude_usage(&value, checked_at)?;
                        limits.account_id = account_id;
                        return Some(limits);
                    }
                    _ => {}
                }
            }
        }
        None
    };
    tokio::time::timeout(PROBE_TIMEOUT, run)
        .await
        .ok()
        .flatten()
}

fn claude_window_percent(bucket: &Value) -> Option<f64> {
    if let Some(u) = bucket.get("utilization").and_then(Value::as_f64)
        && u.is_finite()
    {
        // Claude returns either 0..100 or 0..1 depending on CLI version; values > 1 are percentages.
        return Some(clamp_percent(if u > 0.0 && u <= 1.0 {
            u * 100.0
        } else {
            u
        }));
    }
    if let Some(u) = bucket.get("used_percent").and_then(Value::as_f64)
        && u.is_finite()
    {
        return Some(clamp_percent(u));
    }
    if let (Some(used), Some(limit)) = (
        bucket.get("used_credits").and_then(Value::as_f64),
        bucket.get("monthly_limit").and_then(Value::as_f64),
    ) && used.is_finite()
        && limit.is_finite()
        && limit > 0.0
    {
        return Some(clamp_percent((used / limit) * 100.0));
    }
    None
}

fn scope_token(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_sep = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn read_claude_spend_percent(rates: &Value) -> Option<(f64, Option<i64>)> {
    if let Some(spend) = rates.get("spend").filter(|v| v.is_object())
        && spend.get("enabled").and_then(Value::as_bool) == Some(true)
        && let (Some(used), Some(limit)) = (spend.get("used"), spend.get("limit"))
    {
        let used_cur = used
            .get("currency")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let limit_cur = limit
            .get("currency")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let used_exp = used.get("exponent").and_then(Value::as_u64);
        let limit_exp = limit.get("exponent").and_then(Value::as_u64);
        let used_amt = used.get("amount_minor").and_then(Value::as_f64);
        let limit_amt = limit.get("amount_minor").and_then(Value::as_f64);
        if !used_cur.is_empty()
            && used_cur == limit_cur
            && used_exp.is_some()
            && used_exp == limit_exp
            && let (Some(u), Some(l)) = (used_amt, limit_amt)
            && u.is_finite()
            && l.is_finite()
            && u >= 0.0
            && l > 0.0
        {
            return Some((
                clamp_percent((u / l) * 100.0),
                parse_reset_epoch(spend.get("resets_at")),
            ));
        }
    }
    if let Some(extra) = rates.get("extra_usage").filter(|v| v.is_object())
        && extra.get("is_enabled").and_then(Value::as_bool) == Some(true)
        && let Some(pct) = claude_window_percent(extra)
    {
        return Some((pct, parse_reset_epoch(extra.get("resets_at"))));
    }
    None
}

pub(crate) fn parse_claude_usage(
    control_response: &Value,
    checked_at: i64,
) -> Option<ProviderPlanLimits> {
    let resp = control_response.get("response")?;
    if resp.get("subtype").and_then(Value::as_str) != Some("success") {
        return None;
    }
    let body = resp.get("response")?;
    let plan_type = body
        .get("subscription_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let mut windows = Vec::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    if let Some(rates) = body.get("rate_limits").filter(|v| v.is_object()) {
        for (key, kind, label, mins) in [
            (
                "five_hour",
                PlanWindowKind::Session,
                "Session",
                SESSION_MINS,
            ),
            ("seven_day", PlanWindowKind::Weekly, "Weekly", WEEK_MINS),
        ] {
            let Some(bucket) = rates.get(key).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(used_percent) = claude_window_percent(bucket) else {
                continue;
            };
            seen_ids.insert(key.to_string());
            windows.push(PlanUsageWindow {
                id: key.to_string(),
                kind,
                label: label.to_string(),
                used_percent,
                window_duration_mins: Some(mins),
                resets_at: parse_reset_epoch(bucket.get("resets_at")),
            });
        }
        if let Some(scoped) = rates.get("model_scoped").and_then(Value::as_array) {
            for entry in scoped {
                let Some(display_name) = entry
                    .get("display_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let Some(used_percent) = claude_window_percent(entry) else {
                    continue;
                };
                let token = scope_token(display_name);
                if token.is_empty() {
                    continue;
                }
                let id = format!("seven_day_{token}");
                if !seen_ids.insert(id.clone()) {
                    continue;
                }
                windows.push(PlanUsageWindow {
                    id: id.chars().take(128).collect(),
                    kind: PlanWindowKind::Weekly,
                    label: format!("Weekly · {display_name}")
                        .chars()
                        .take(128)
                        .collect(),
                    used_percent,
                    window_duration_mins: Some(WEEK_MINS),
                    resets_at: parse_reset_epoch(entry.get("resets_at")),
                });
            }
        }
        // Fallback for older Claude CLIs that emit fixed seven_day_opus / seven_day_sonnet keys.
        for (key, label) in [
            ("seven_day_opus", "Weekly · Opus"),
            ("seven_day_sonnet", "Weekly · Sonnet"),
        ] {
            if seen_ids.contains(key) {
                continue;
            }
            let Some(bucket) = rates.get(key).filter(|v| v.is_object()) else {
                continue;
            };
            let Some(used_percent) = claude_window_percent(bucket) else {
                continue;
            };
            seen_ids.insert(key.to_string());
            windows.push(PlanUsageWindow {
                id: key.to_string(),
                kind: PlanWindowKind::Weekly,
                label: label.to_string(),
                used_percent,
                window_duration_mins: Some(WEEK_MINS),
                resets_at: parse_reset_epoch(bucket.get("resets_at")),
            });
        }
        if let Some((used_percent, resets_at)) = read_claude_spend_percent(rates) {
            windows.push(PlanUsageWindow {
                id: "monthly_spend".to_string(),
                kind: PlanWindowKind::Monthly,
                label: "Monthly spend".to_string(),
                used_percent,
                window_duration_mins: Some(MONTH_MINS),
                resets_at,
            });
        }
    }
    if windows.is_empty() && plan_type.is_none() {
        return None;
    }
    Some(ProviderPlanLimits {
        provider: AgentCli::Claude,
        account_id: None,
        pool_account_id: None,
        instance_id: None,
        plan_type,
        checked_at,
        windows,
        error: None,
    })
}

fn read_antigravity_account_id() -> Option<String> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let path = PathBuf::from(home)
        .join(".gemini")
        .join("antigravity-cli")
        .join("antigravity-oauth-token");
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let email = val.get("id_token_email").and_then(Value::as_str)?;
    account_fingerprint(AgentCli::Antigravity, email, None)
}

fn read_antigravity_settings_catalog(updated_at: i64) -> Option<ProviderModelCatalog> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let path = PathBuf::from(home)
        .join(".gemini")
        .join("antigravity-cli")
        .join("settings.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    parse_antigravity_model_catalog(&val, updated_at)
}

fn push_antigravity_model_entry(models: &mut Vec<ProviderModelInfo>, item: &Value) {
    if let Some(id_str) = item.as_str() {
        if let Some(id) = clean_catalog_text(id_str, 128) {
            push_or_merge_model(
                models,
                ProviderModelInfo {
                    id,
                    display_name: None,
                    is_default: false,
                    supported_efforts: Vec::new(),
                    default_effort: None,
                },
            );
        }
        return;
    }
    let Some(id) = item
        .get("id")
        .or_else(|| item.get("model"))
        .or_else(|| item.get("value"))
        .or_else(|| item.get("name"))
        .and_then(Value::as_str)
        .and_then(|s| clean_catalog_text(s, 128))
    else {
        return;
    };
    let display_name = item
        .get("displayName")
        .or_else(|| item.get("display_name"))
        .or_else(|| item.get("label"))
        .or_else(|| item.get("name"))
        .and_then(Value::as_str)
        .and_then(|s| clean_catalog_text(s, 128));
    let is_default = item
        .get("isDefault")
        .or_else(|| item.get("is_default"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let supported_efforts = item
        .get("supportedEfforts")
        .or_else(|| item.get("supported_efforts"))
        .or_else(|| item.get("efforts"))
        .and_then(Value::as_array)
        .map(|arr| extract_efforts_from_array(arr))
        .unwrap_or_default();
    let default_effort = item
        .get("defaultEffort")
        .or_else(|| item.get("default_effort"))
        .and_then(Value::as_str)
        .and_then(|s| clean_catalog_text(s, 32));
    push_or_merge_model(
        models,
        ProviderModelInfo {
            id,
            display_name,
            is_default,
            supported_efforts,
            default_effort,
        },
    );
}

pub(crate) fn parse_antigravity_model_catalog(
    settings_or_usage: &Value,
    updated_at: i64,
) -> Option<ProviderModelCatalog> {
    let mut models = Vec::new();
    let data = settings_or_usage
        .get("command")
        .and_then(|c| c.get("data"))
        .unwrap_or(settings_or_usage);
    if let Some(groups) = data.get("groups").and_then(Value::as_array) {
        for group in groups {
            if let Some(group_models) = group.get("models").and_then(Value::as_array) {
                for item in group_models {
                    push_antigravity_model_entry(&mut models, item);
                }
            }
        }
    }
    if let Some(list) = data.get("models").and_then(Value::as_array) {
        for item in list {
            push_antigravity_model_entry(&mut models, item);
        }
    }
    if let Some(default_id) = settings_or_usage
        .get("defaultModel")
        .or_else(|| settings_or_usage.get("default_model"))
        .or_else(|| settings_or_usage.get("selectedModel"))
        .or_else(|| settings_or_usage.get("selected_model"))
        .or_else(|| settings_or_usage.get("model"))
        .and_then(Value::as_str)
        .and_then(|s| clean_catalog_text(s, 128))
    {
        push_or_merge_model(
            &mut models,
            ProviderModelInfo {
                id: default_id,
                display_name: None,
                is_default: true,
                supported_efforts: Vec::new(),
                default_effort: None,
            },
        );
    }
    if models.is_empty() {
        return None;
    }
    let catalog = ProviderModelCatalog {
        provider: AgentCli::Antigravity,
        models,
        updated_at: updated_at.max(0),
    };
    catalog.is_valid().then_some(catalog)
}

async fn probe_antigravity(checked_at: i64, mut command: Command) -> Option<ProviderPlanLimits> {
    let run = async {
        let output = command
            .args(["usage", "--json"])
            .stdin(Stdio::null())
            .output()
            .await
            .ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let usage_catalog = serde_json::from_str::<Value>(stdout.trim())
            .ok()
            .and_then(|v| parse_antigravity_model_catalog(&v, checked_at));
        if let Some(catalog) =
            usage_catalog.or_else(|| read_antigravity_settings_catalog(checked_at))
        {
            record_model_catalog(catalog);
        }
        let mut limits = parse_antigravity_usage(&stdout, checked_at)?;
        limits.account_id = read_antigravity_account_id();
        Some(limits)
    };
    tokio::time::timeout(PROBE_TIMEOUT, run)
        .await
        .ok()
        .flatten()
}

pub(crate) fn parse_antigravity_usage(stdout: &str, checked_at: i64) -> Option<ProviderPlanLimits> {
    let value: Value = serde_json::from_str(stdout.trim()).ok()?;
    if value.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return None;
    }
    let groups = value
        .get("command")?
        .get("data")?
        .get("groups")?
        .as_array()?;
    let mut windows = Vec::new();
    for group in groups {
        let group_name = group
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Antigravity");
        let Some(buckets) = group.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        for bucket in buckets {
            let Some(id) = bucket
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(remaining) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            if !remaining.is_finite() {
                continue;
            }
            let (kind, suffix, mins) = match bucket.get("window").and_then(Value::as_str) {
                Some("5h") => (PlanWindowKind::Session, "5-hour", Some(SESSION_MINS)),
                Some("weekly") => (PlanWindowKind::Weekly, "Weekly", Some(WEEK_MINS)),
                _ => (
                    PlanWindowKind::Other,
                    bucket
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Quota"),
                    None,
                ),
            };
            let label: String = format!("{group_name} · {suffix}")
                .chars()
                .take(128)
                .collect();
            windows.push(PlanUsageWindow {
                id: id.chars().take(128).collect(),
                kind,
                label,
                used_percent: clamp_percent((1.0 - remaining) * 100.0),
                window_duration_mins: mins,
                resets_at: parse_reset_epoch(bucket.get("reset_time")),
            });
        }
    }
    if windows.is_empty() {
        return None;
    }
    // Sort 5h session windows before weekly windows within each group.
    windows.sort_by_key(|w| match w.kind {
        PlanWindowKind::Session => 0,
        PlanWindowKind::Weekly => 1,
        PlanWindowKind::Monthly => 2,
        PlanWindowKind::Other => 3,
    });
    Some(ProviderPlanLimits {
        provider: AgentCli::Antigravity,
        account_id: None,
        pool_account_id: None,
        instance_id: None,
        plan_type: None,
        checked_at,
        windows,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[tokio::test]
    async fn probes_each_local_oauth_profile_without_ambient_credentials_or_key_entries() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("factory");
        std::fs::create_dir_all(root.join("worktrees")).unwrap();
        let local = FactoryConfig::parse_at(
            temp.path(),
            include_str!("../../../factory.toml"),
            Some(
                r#"
            [repos.factory]
            path = "factory"
            [accounts.codex]
            entries = [
                { id = "one", kind = "oauth", profile = "personal" },
                { id = "api", kind = "api_key" },
                { id = "two", kind = "oauth", profile = "work" },
                { id = "blocked", kind = "oauth", profile = "repo-link" },
            ]
            [accounts.claude]
            entries = [{ id = "key", kind = "api_key" }]
        "#,
            ),
        )
        .unwrap();
        for name in ["personal", "work", "repo-link"] {
            std::fs::create_dir(temp.path().join(name)).unwrap();
            std::fs::write(temp.path().join(name).join("marker"), name).unwrap();
        }
        let bad_file = temp.path().join("repo-link/auth.json");
        symlink(root.join("worktrees/forbidden"), &bad_file).unwrap();
        let bin = temp.path().join("probe-cli");
        std::fs::write(&bin, r#"#!/bin/sh
set -eu
test "$1" = app-server
test "$HOME" -ef .
test -z "${OPENAI_API_KEY:-}${CLAUDE_CONFIG_DIR:-}${FACTORY_SERVER_TOKEN:-}"
case "$CODEX_HOME" in
    */personal) used=25; login=personal; other=work ;;
    */work) used=75; login=work; other=personal ;;
    *) used=99; login=unexpected; other=personal ;;
esac
test -r "$CODEX_HOME/marker"
if cat "$CODEX_HOME/../$other/marker" >/dev/null 2>&1; then exit 2; fi
if (echo changed > "$CODEX_HOME/marker") 2>/dev/null; then exit 3; fi
while read -r cmd; do
    case "$cmd" in
        */rateLimits/read*) printf '{"id":2,"result":{"rateLimits":{"primary":{"usedPercent":%s}}}}\n' "$used" ;;
        *account/read*) printf '{"id":4,"result":{"account":{"email":"%s@example.test"}}}\n' "$login" ;;
        *model/list*) printf '{"id":3,"result":{"data":[]}}\n' ;;
    esac
done
"#).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut targets = probes(&[AgentCli::Codex, AgentCli::Claude], &local);
        assert_eq!(targets.len(), 4);
        let key_only = targets.pop().unwrap();
        assert!(!key_only.read_limits && key_only.read_catalog);
        assert!(targets[0].read_catalog && !targets[1].read_catalog);
        let mut plans = Vec::new();
        for (target, dir) in targets.into_iter().zip(["personal", "work", "repo-link"]) {
            let fixture = temp.path().join(dir).join("probe-cli");
            std::fs::copy(&bin, &fixture).unwrap();
            plans.push(target.run(&fixture, &local, &root).await.unwrap());
        }
        if crate::tests::seatbelt::seatbelt_blocked()
            || !factory_sandbox::is_native_sandbox_available()
        {
            assert!(
                plans
                    .iter()
                    .all(|p| p.windows.is_empty() && p.error.is_some())
            );
            return;
        }
        assert_eq!(plans[0].pool_account_id.as_deref(), Some("one"));
        assert_eq!(plans[1].pool_account_id.as_deref(), Some("two"));
        assert_eq!(plans[0].windows[0].used_percent, 25.0);
        assert_eq!(plans[1].windows[0].used_percent, 75.0);
        assert_ne!(plans[0].account_id, plans[1].account_id);
        assert_eq!(plans[2].pool_account_id.as_deref(), Some("blocked"));
        assert!(plans[2].error.is_some() && plans[2].windows.is_empty());
        let wire = serde_json::to_string(&plans).unwrap();
        assert!(!wire.contains("example.test") && !wire.contains("repo-link"));
        let blocked = temp.path().join("repo-link/probe-cli");
        std::fs::remove_file(&bad_file).unwrap();
        std::fs::hard_link(temp.path().join("repo-link/marker"), &bad_file).unwrap();
        let target = probes(&[AgentCli::Codex], &local).pop().unwrap();
        assert!(
            target
                .run(&blocked, &local, &root)
                .await
                .unwrap()
                .error
                .is_some()
        );
    }

    #[test]
    fn managed_codex_rollout_uses_only_latest_token_count_quota() {
        let content = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":10}}}}
{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"plan_type":"plus","primary":{"used_percent":35,"window_minutes":300,"resets_at":456}}}}
{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"unrelated","primary":{"used_percent":99}}}}
{"type":"response_item","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":65}}}}"#;
        let plan = codex_rollout_limits(content, 123).unwrap();
        assert_eq!(plan.checked_at, 123);
        assert_eq!(plan.plan_type.as_deref(), Some("plus"));
        assert_eq!(plan.windows[0].used_percent, 35.);
        assert_eq!(plan.windows[0].resets_at, Some(456));
    }

    #[test]
    fn parses_codex_rate_limits_snapshot() {
        let resp = json!({
            "id": 2,
            "result": {
                "rateLimits": {
                    "limitId": "codex",
                    "planType": "prolite",
                    "primary": { "usedPercent": 26, "windowDurationMins": 10080, "resetsAt": 1796888292 },
                    "secondary": null
                }
            }
        });
        let parsed = parse_codex_rate_limits(&resp, 1_796_676_637).expect("codex limits");
        assert_eq!(parsed.provider, AgentCli::Codex);
        assert_eq!(parsed.plan_type.as_deref(), Some("prolite"));
        assert_eq!(parsed.windows.len(), 1);
        assert_eq!(parsed.windows[0].kind, PlanWindowKind::Weekly);
        assert_eq!(parsed.windows[0].label, "Weekly");
        assert!((parsed.windows[0].used_percent - 26.0).abs() < 0.01);
        assert_eq!(parsed.windows[0].resets_at, Some(1_796_888_292));
    }

    #[test]
    fn parses_claude_get_usage_with_extra_usage_and_windows() {
        let resp = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "2",
                "response": {
                    "subscription_type": "enterprise",
                    "rate_limits": {
                        "five_hour": { "utilization": 42.5, "resets_at": "2026-12-08T05:00:00Z" },
                        "seven_day": null,
                        "extra_usage": { "is_enabled": true, "monthly_limit": 5000, "used_credits": 5015 }
                    }
                }
            }
        });
        let parsed = parse_claude_usage(&resp, 1_796_676_637).expect("claude limits");
        assert_eq!(parsed.provider, AgentCli::Claude);
        assert_eq!(parsed.plan_type.as_deref(), Some("enterprise"));
        assert_eq!(parsed.windows.len(), 2);
        assert_eq!(parsed.windows[0].label, "Session");
        assert!((parsed.windows[0].used_percent - 42.5).abs() < 0.01);
        assert_eq!(parsed.windows[1].label, "Monthly spend");
        assert!((parsed.windows[1].used_percent - 100.0).abs() < 0.01);
    }

    #[test]
    fn parses_codex_rate_limits_by_limit_id_and_account_fingerprint() {
        let resp = json!({
            "id": 2,
            "result": {
                "rateLimits": {
                    "limitId": "other_model",
                    "primary": { "usedPercent": 99, "windowDurationMins": 300 }
                },
                "rateLimitsByLimitId": {
                    "codex": {
                        "limitId": "codex",
                        "planType": "plus",
                        "primary": { "usedPercent": 15, "windowDurationMins": 300, "resetsAt": 1796888292 }
                    }
                }
            }
        });
        let parsed = parse_codex_rate_limits(&resp, 1_796_676_637).expect("codex limits");
        assert_eq!(parsed.plan_type.as_deref(), Some("plus"));
        assert_eq!(parsed.windows.len(), 1);
        assert!((parsed.windows[0].used_percent - 15.0).abs() < 0.01);

        let acct1 = parse_codex_account_id(&json!({
            "id": 4,
            "result": { "account": { "email": "User@Example.com ", "workspaceId": "ws-1" } }
        }));
        let acct2 = parse_codex_account_id(&json!({
            "id": 4,
            "result": { "account": { "email": "user@example.com", "workspaceId": "WS-1" } }
        }));
        assert!(acct1.as_deref().is_some_and(|s| s.starts_with("acct_")));
        assert_eq!(acct1, acct2);
    }

    #[test]
    fn parses_claude_model_scoped_and_prefers_spend_over_extra() {
        let resp = json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "2",
                "response": {
                    "subscription_type": "max",
                    "rate_limits": {
                        "five_hour": { "utilization": 12.0, "resets_at": "2026-12-08T05:00:00Z" },
                        "model_scoped": [
                            { "display_name": "Sonnet", "utilization": 33.5, "resets_at": "2026-12-13T00:00:00Z" }
                        ],
                        "seven_day_sonnet": { "utilization": 99.0 },
                        "spend": {
                            "enabled": true,
                            "used": { "amount_minor": 2500, "currency": "USD", "exponent": 2 },
                            "limit": { "amount_minor": 10000, "currency": "USD", "exponent": 2 }
                        },
                        "extra_usage": { "is_enabled": true, "monthly_limit": 5000, "used_credits": 5000 }
                    }
                }
            }
        });
        let parsed = parse_claude_usage(&resp, 1_796_676_637).expect("claude limits");
        assert_eq!(parsed.windows.len(), 3);
        assert_eq!(parsed.windows[1].id, "seven_day_sonnet");
        assert_eq!(parsed.windows[1].label, "Weekly · Sonnet");
        assert!((parsed.windows[1].used_percent - 33.5).abs() < 0.01);
        assert_eq!(parsed.windows[2].id, "monthly_spend");
        assert!((parsed.windows[2].used_percent - 25.0).abs() < 0.01);
    }

    #[test]
    fn parses_antigravity_usage_json_and_ignores_epoch_reset() {
        let raw = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.875, "reset_time": "2026-12-13T08:39:45Z"},
                                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 1.0, "reset_time": "1970-01-01T00:00:00Z"}
                            ]
                        }
                    ]
                }
            }
        }"#;
        let parsed = parse_antigravity_usage(raw, 1_796_676_637).expect("agy limits");
        assert_eq!(parsed.provider, AgentCli::Antigravity);
        assert_eq!(parsed.windows.len(), 2);
        assert_eq!(parsed.windows[0].id, "gemini-5h");
        assert_eq!(parsed.windows[0].label, "Gemini Models · 5-hour");
        assert_eq!(parsed.windows[0].resets_at, None);
        assert_eq!(parsed.windows[1].id, "gemini-weekly");
        assert!((parsed.windows[1].used_percent - 12.5).abs() < 0.01);
        assert!(parsed.windows[1].resets_at.is_some());
    }

    #[test]
    fn parses_default_models_from_codex_and_claude_probes() {
        let codex = json!({
            "id": 3,
            "result": {
                "data": [
                    { "id": "gpt-6.2-sol", "model": "gpt-6.2-sol", "isDefault": true },
                    { "id": "gpt-6.1-sol", "model": "gpt-6.1-sol", "isDefault": false }
                ]
            }
        });
        assert_eq!(
            parse_codex_default_model(&codex).as_deref(),
            Some("gpt-6.2-sol")
        );

        let claude = json!({
            "type": "control_response",
            "response": {
                "request_id": "1",
                "response": {
                    "models": [
                        { "value": "default", "resolvedModel": "claude-sonnet-5-5" },
                        { "value": "opus", "resolvedModel": "claude-opus-5-5" }
                    ]
                }
            }
        });
        assert_eq!(
            parse_claude_default_model(&claude).as_deref(),
            Some("claude-sonnet-5-5")
        );
    }

    #[test]
    fn parses_codex_model_catalog_with_string_and_object_efforts() {
        let rpc = json!({
            "id": 3,
            "result": {
                "data": [
                    {
                        "id": "gpt-5.4",
                        "model": "gpt-5.4",
                        "displayName": "GPT-5.4",
                        "isDefault": true,
                        "supportedReasoningEfforts": [
                            { "reasoningEffort": "low", "description": "Fast" },
                            { "reasoningEffort": "medium", "description": "Balanced" },
                            { "reasoningEffort": "high", "description": "Deep" },
                            { "reasoningEffort": "xhigh", "description": "Max" }
                        ],
                        "defaultReasoningEffort": "medium"
                    },
                    {
                        "id": "gpt-5.3-codex",
                        "name": "GPT-5.3 Codex",
                        "isDefault": false,
                        "supportedReasoningEfforts": ["low", "medium", "high"],
                        "defaultReasoningEffort": "high"
                    },
                    {
                        "id": "bad\ncontrol",
                        "displayName": "Invalid"
                    }
                ]
            }
        });
        let catalog = parse_codex_model_catalog(&rpc, 1_796_700_000).expect("codex catalog");
        assert!(catalog.is_valid());
        assert_eq!(catalog.provider, AgentCli::Codex);
        assert_eq!(catalog.updated_at, 1_796_700_000);
        assert_eq!(catalog.models.len(), 2);

        assert_eq!(catalog.models[0].id, "gpt-5.4");
        assert_eq!(catalog.models[0].display_name.as_deref(), Some("GPT-5.4"));
        assert!(catalog.models[0].is_default);
        assert_eq!(
            catalog.models[0].supported_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );
        assert_eq!(catalog.models[0].default_effort.as_deref(), Some("medium"));

        assert_eq!(catalog.models[1].id, "gpt-5.3-codex");
        assert_eq!(
            catalog.models[1].display_name.as_deref(),
            Some("GPT-5.3 Codex")
        );
        assert!(!catalog.models[1].is_default);
        assert_eq!(
            catalog.models[1].supported_efforts,
            vec!["low", "medium", "high"]
        );
        assert_eq!(catalog.models[1].default_effort.as_deref(), Some("high"));
    }

    #[test]
    fn parses_claude_model_catalog_with_explicit_and_default_efforts() {
        let resp = json!({
            "type": "control_response",
            "response": {
                "request_id": "1",
                "response": {
                    "models": [
                        {
                            "value": "default",
                            "resolvedModel": "claude-sonnet-4-6",
                            "displayName": "Sonnet 4.6",
                            "supportsThinking": true
                        },
                        {
                            "value": "opus",
                            "resolvedModel": "claude-opus-4-6",
                            "label": "Opus 4.6",
                            "supportedEfforts": ["low", "medium", "high"],
                            "defaultEffort": "high"
                        },
                        {
                            "id": "claude-haiku-4-5",
                            "displayName": "Haiku 4.5"
                        }
                    ]
                }
            }
        });
        let catalog = parse_claude_model_catalog(&resp, 1_796_700_123).expect("claude catalog");
        assert!(catalog.is_valid());
        assert_eq!(catalog.provider, AgentCli::Claude);
        assert_eq!(catalog.models.len(), 3);

        assert_eq!(catalog.models[0].id, "claude-sonnet-4-6");
        assert_eq!(
            catalog.models[0].display_name.as_deref(),
            Some("Sonnet 4.6")
        );
        assert!(catalog.models[0].is_default);
        assert_eq!(
            catalog.models[0].supported_efforts,
            vec!["low", "medium", "high", "xhigh"]
        );

        assert_eq!(catalog.models[1].id, "claude-opus-4-6");
        assert_eq!(catalog.models[1].display_name.as_deref(), Some("Opus 4.6"));
        assert!(!catalog.models[1].is_default);
        assert_eq!(
            catalog.models[1].supported_efforts,
            vec!["low", "medium", "high"]
        );
        assert_eq!(catalog.models[1].default_effort.as_deref(), Some("high"));

        assert_eq!(catalog.models[2].id, "claude-haiku-4-5");
        assert!(catalog.models[2].supported_efforts.is_empty());

        // Also supports `response.models` shape directly.
        let flat = json!({
            "type": "control_response",
            "response": {
                "models": [
                    { "value": "claude-opus-4-6", "isDefault": true, "efforts": ["medium", "high"] }
                ]
            }
        });
        let flat_catalog = parse_claude_model_catalog(&flat, 1_796_700_200).expect("flat catalog");
        assert_eq!(flat_catalog.models.len(), 1);
        assert_eq!(flat_catalog.models[0].id, "claude-opus-4-6");
        assert!(flat_catalog.models[0].is_default);
        assert_eq!(
            flat_catalog.models[0].supported_efforts,
            vec!["medium", "high"]
        );
    }

    #[test]
    fn parses_antigravity_model_catalog_from_usage_groups_and_settings() {
        let usage = json!({
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "models": [
                                { "id": "gemini-3-pro", "displayName": "Gemini 3 Pro", "isDefault": true },
                                "gemini-3-flash"
                            ]
                        }
                    ]
                }
            }
        });
        let usage_catalog =
            parse_antigravity_model_catalog(&usage, 1_796_700_300).expect("agy usage catalog");
        assert!(usage_catalog.is_valid());
        assert_eq!(usage_catalog.provider, AgentCli::Antigravity);
        assert_eq!(usage_catalog.models.len(), 2);
        assert_eq!(usage_catalog.models[0].id, "gemini-3-pro");
        assert!(usage_catalog.models[0].is_default);
        assert_eq!(usage_catalog.models[1].id, "gemini-3-flash");

        let settings = json!({
            "selectedModel": "gemini-3-pro-high",
            "models": ["gemini-3-pro-high", "gemini-3-flash"]
        });
        let settings_catalog = parse_antigravity_model_catalog(&settings, 1_796_700_400)
            .expect("agy settings catalog");
        assert!(settings_catalog.is_valid());
        assert_eq!(settings_catalog.models.len(), 2);
        assert_eq!(settings_catalog.models[0].id, "gemini-3-pro-high");
        assert!(settings_catalog.models[0].is_default);
        assert!(!settings_catalog.models[1].is_default);

        record_model_catalog(usage_catalog.clone());
        assert!(
            cached_model_catalogs()
                .iter()
                .any(|c| c.provider == AgentCli::Antigravity && c.models.len() == 2)
        );
    }
}
