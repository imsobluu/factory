use crate::{
    accounts::{
        AccountAccess, AccountPolicy, AccountState, TurnAuth, resolve_coordinator_auth,
        sanitize_quota_reason,
    },
    builder::{RpcRuntimeOptions, run_builder_turn_with_auth_and_rpc},
    coordinator_auth::{COORDINATOR_QUOTA_COOLDOWN_SEC, LeaseCredentialProvider},
    providers::{
        RpcEventSink, RpcProcessLauncher, RpcTurnEvent, SandboxProcessLauncher,
        resolve_transport_mode,
    },
    remote::RemoteAttempt,
    repro::assertion,
    *,
};
use factory_core::*;
use factory_proxy::{
    FeatureMapTool, PricingTable, ProxyConfigRuntime, ProxyServer, RepoInfoTool, ToolScope,
};
use factory_sandbox::{
    BuildSemaphore, build_default_policy, build_tool_env, default_backend, hydrate_worktree,
};
use factory_verify::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::task::JoinSet;

const MAX_LOCAL_TRANSCRIPT_BYTES: usize = 16 * 1024 * 1024;
const RPC_EVENT_THROTTLE: Duration = Duration::from_millis(500);
const RPC_EVENT_MAX_PER_TURN: usize = 64;

struct RpcEventThrottle {
    last_emitted: Option<Instant>,
    emitted_count: usize,
}

fn build_rpc_event_sink(
    auth: Option<&TurnAuth<'_>>,
    proxy: Option<&ProxyServer>,
    accounts: &Arc<AccountState>,
) -> (RpcEventSink, tokio::sync::mpsc::Receiver<String>) {
    let mut redactions = Vec::new();
    if let Some(auth) = auth {
        redactions.extend(auth.redactions.iter().filter(|s| !s.is_empty()).cloned());
        for key in ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "FACTORY_PROXY_NONCE"] {
            if let Some(val) = auth.env.get(key)
                && !val.is_empty()
            {
                redactions.push(val.clone());
            }
        }
    }
    if let Some(proxy) = proxy {
        let nonce = proxy.handle().nonce;
        if !nonce.is_empty() {
            redactions.push(nonce);
        }
    }
    let (log, rx) = build_rpc_event_sink_with_limits(
        redactions.clone(),
        RPC_EVENT_THROTTLE,
        RPC_EVENT_MAX_PER_TURN,
    );
    let instance_id = auth
        .filter(|a| a.managed_oauth)
        .and_then(|a| a.id.strip_prefix("coord:"))
        .map(str::to_owned);
    let accounts = accounts.clone();
    let sink = Arc::new(move |event| {
        if let RpcTurnEvent::ModelCatalog(catalog) = event {
            // Do not forward any credential-bearing CLI metadata to the coordinator.
            if !catalog.models.iter().any(|model| {
                std::iter::once(&model.id)
                    .chain(&model.display_name)
                    .chain(&model.supported_efforts)
                    .chain(&model.default_effort)
                    .any(|value| redactions.iter().any(|secret| value.contains(secret)))
            }) {
                crate::plan_limits::record_model_catalog(catalog);
            }
        } else if let RpcTurnEvent::PlanLimits(plan) = event {
            let Some(instance_id) = &instance_id else {
                return;
            };
            // The driver only parses structured quota fields. Drop any sample
            // containing credential material before it can reach a heartbeat.
            if !redactions.iter().any(|secret| {
                plan.plan_type.as_ref().is_some_and(|s| s.contains(secret))
                    || plan
                        .windows
                        .iter()
                        .any(|w| w.label.contains(secret) || w.id.contains(secret))
            }) {
                accounts.record_managed_plan(instance_id, plan);
            }
        } else {
            log(event);
        }
    });
    (sink, rx)
}

fn build_rpc_event_sink_with_limits(
    redactions: Vec<String>,
    throttle: Duration,
    max_events: usize,
) -> (RpcEventSink, tokio::sync::mpsc::Receiver<String>) {
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(max_events.max(1));
    let state = Mutex::new(RpcEventThrottle {
        last_emitted: None,
        emitted_count: 0,
    });
    let sink: RpcEventSink = Arc::new(move |event: RpcTurnEvent| {
        let Some(mut line) = event.format_log_line() else {
            return;
        };
        {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.emitted_count >= max_events {
                return;
            }
            let now = Instant::now();
            if let Some(last) = guard.last_emitted
                && now.duration_since(last) < throttle
            {
                return;
            }
            guard.last_emitted = Some(now);
            guard.emitted_count += 1;
        }
        for secret in &redactions {
            if !secret.is_empty() && line.contains(secret.as_str()) {
                line = line.replace(secret.as_str(), "[redacted]");
            }
        }
        let _ = tx.try_send(line);
    });
    (sink, rx)
}

fn save_turn_transcript(
    run_dir: &Path,
    turn_id: Uuid,
    transcript: Option<(&str, &str)>,
) -> Option<String> {
    let (ext, content) = transcript?;
    if content.trim().is_empty() || content.len() > MAX_LOCAL_TRANSCRIPT_BYTES {
        return None;
    }
    let dir = run_dir.join("transcripts");
    if let Err(e) = fs::create_dir_all(&dir) {
        tracing::warn!(%turn_id, error = %e, "failed to create transcripts directory");
        return None;
    }
    let path = dir.join(format!("{turn_id}.{ext}"));
    if let Err(e) = atomic_write(&path, content.as_bytes()) {
        tracing::warn!(%turn_id, error = %e, "failed to write turn transcript");
        return None;
    }
    Some(sha256(content.as_bytes()))
}

#[derive(Clone)]
pub struct RunTaskOptions {
    pub factory_root: PathBuf,
    pub config: Arc<FactoryConfig>,
    pub request: NewRun,
    pub worker_id: String,
    pub port_base: u16,
    pub skip_holdout: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub timeout: Duration,
    pub(crate) account_state: Arc<AccountState>,
    pub lease_credentials: Option<Arc<dyn LeaseCredentialProvider>>,
    pub lease_token: Option<Uuid>,
}
impl RunTaskOptions {
    pub fn new(factory_root: PathBuf, config: Arc<FactoryConfig>, request: NewRun) -> Self {
        Self {
            factory_root,
            config,
            request,
            worker_id: format!("local-{}", std::process::id()),
            port_base: 22000,
            skip_holdout: false,
            model: None,
            effort: None,
            timeout: Duration::from_secs(900),
            account_state: Arc::default(),
            lease_credentials: None,
            lease_token: None,
        }
    }

    fn builder_routing(&self, installed: impl FnOnce(AgentCli) -> bool) -> BuilderRouting {
        let run = &self.request;
        let default_cli = self.config.factory.default_builder;
        let mut cli = run.builder;
        if cli != default_cli
            && run.options.builder_route.as_ref().and_then(|rule| rule.cli) == Some(cli)
            && !installed(cli)
        {
            cli = default_cli;
        }
        let mut routing = self.config.resolve_builder(run, cli);
        if run.options.execution.model.is_none() && self.model.is_some() {
            routing.model.clone_from(&self.model);
        }
        if run.options.execution.effort.is_none() && self.effort.is_some() {
            routing.effort.clone_from(&self.effort);
            routing.repair_effort = None;
        }
        routing
    }
}

#[test]
fn builder_settings_resolve_each_field_for_the_selected_cli() {
    let config = FactoryConfig::parse(
        include_str!("../../../factory.toml"),
        Some("[builder.codex]\nmodel = 'gpt-fixture'\neffort = 'high'"),
    )
    .unwrap();
    let request = NewRun::new(
        "factory",
        "fixture",
        BlueprintKind::Feature,
        RiskTier::T1,
        AgentCli::Codex,
    );
    let mut opts = RunTaskOptions::new(PathBuf::new(), Arc::new(config), request);
    fn settings(opts: &RunTaskOptions) -> (Option<String>, Option<String>) {
        let routing = opts.builder_routing(|_| true);
        (routing.model, routing.effort)
    }
    assert_eq!(
        settings(&opts),
        (Some("gpt-fixture".into()), Some("high".into()))
    );
    opts.request.options.execution.effort = Some("low".into());
    assert_eq!(
        settings(&opts),
        (Some("gpt-fixture".into()), Some("low".into()))
    );
    opts.request.options.execution.model = Some("run-fixture".into());
    opts.effort = Some("medium".into());
    assert_eq!(
        settings(&opts),
        (Some("run-fixture".into()), Some("low".into()))
    );
    opts.request.options.execution = ExecutionOptions::default();
    assert_eq!(
        settings(&opts),
        (Some("gpt-fixture".into()), Some("medium".into()))
    );
    opts.effort = None;
    opts.request.builder = AgentCli::Claude;
    assert_eq!(settings(&opts), (None, None));
}

#[test]
fn unavailable_routed_builder_falls_back_without_reusing_its_settings() {
    let config = FactoryConfig::parse(
        include_str!("../../../factory.toml"),
        Some(
            r#"
            [builder.codex]
            model = 'codex-default'
            effort = 'medium'
            [[builder.routes]]
            name = 'design'
            cli = 'agy'
            model = 'gemini-design'
            effort = 'low'
            repair_effort = 'high'
        "#,
        ),
    )
    .unwrap();
    let mut run = NewRun::new(
        "factory",
        "fixture",
        BlueprintKind::Feature,
        RiskTier::T1,
        AgentCli::Codex,
    );
    config.route_builder(&mut run, None);
    let mut opts = RunTaskOptions::new(PathBuf::new(), Arc::new(config), run);
    let routed = opts.builder_routing(|cli| cli == AgentCli::Antigravity);
    assert_eq!(routed.cli, AgentCli::Antigravity);
    assert_eq!(routed.model.as_deref(), Some("gemini-design"));
    assert_eq!(routed.fallback_from, None);
    let fallback = opts.builder_routing(|_| false);
    assert_eq!(fallback.cli, AgentCli::Codex);
    assert_eq!(fallback.rule.as_deref(), Some("design"));
    assert_eq!(fallback.fallback_from, Some(AgentCli::Antigravity));
    assert_eq!(fallback.model.as_deref(), Some("codex-default"));
    assert_eq!(fallback.effort_for(RunPhase::ReviewFixing), Some("medium"));
    assert!(
        fallback
            .summary()
            .contains("Antigravity unavailable on worker")
    );

    opts.request.options.execution.effort = Some("high".into());
    assert_eq!(
        opts.builder_routing(|_| false).effort.as_deref(),
        Some("high")
    );
    opts.config
        .route_builder(&mut opts.request, Some(AgentCli::Antigravity));
    assert_eq!(opts.builder_routing(|_| false).cli, AgentCli::Antigravity);
}

pub struct ResumeTaskOptions {
    pub options: RunTaskOptions,
}
#[derive(Debug)]
pub struct RunTaskOutcome {
    pub proof: ProofPacket,
    pub run_dir: PathBuf,
    pub artifact_sha: String,
}
pub struct FleetTaskSpec {
    pub request: NewRun,
}
pub async fn run_factory_fleet(
    template: RunTaskOptions,
    tasks: Vec<FleetTaskSpec>,
    store: Arc<WorkerStore>,
) -> Result<Vec<Result<RunTaskOutcome>>> {
    let slots = BuildSemaphore::from_defaults(&template.config.factory);
    let defaults = &template.config.factory;
    let capacity = defaults
        .default_concurrency
        .min(
            template
                .config
                .fleet
                .devices
                .get(&template.worker_id)
                .map_or(defaults.default_concurrency, |d| d.max_concurrency),
        )
        .max(1) as usize;
    let count = tasks.len().min(capacity);
    let ports = (0..count)
        .map(|i| {
            u16::try_from(i)
                .ok()
                .and_then(|i| i.checked_mul(32))
                .and_then(|offset| template.port_base.checked_add(offset))
                .ok_or_else(|| WorkerError::Invalid("fleet port overflow".into()))
        })
        .collect::<Result<Vec<_>>>()?;
    let ports = Arc::new(tokio::sync::Mutex::new(ports));
    let capacity = Arc::new(tokio::sync::Semaphore::new(capacity));
    let mut jobs = JoinSet::new();
    let mut results = BTreeMap::new();
    for (i, task) in tasks.into_iter().enumerate() {
        let mut opts = template.clone();
        let ports = ports.clone();
        opts.request = task.request;
        let store = store.clone();
        let slots = slots.clone();
        let capacity = capacity.clone();
        jobs.spawn(async move {
            let result = async {
                let repo = lookup(&opts)?;
                let _slot = slots
                    .acquire(repo.build_class)
                    .await
                    .map_err(|e| WorkerError::Invalid(e.to_string()))?;
                let _capacity = capacity
                    .acquire()
                    .await
                    .map_err(|e| WorkerError::Invalid(e.to_string()))?;
                let port = ports
                    .lock()
                    .await
                    .pop()
                    .ok_or_else(|| WorkerError::Invalid("fleet slot lacks port".into()))?;
                opts.port_base = port;
                let result = run_factory_task(opts, store.as_ref()).await;
                ports.lock().await.push(port);
                result
            }
            .await;
            (i, result)
        });
    }
    while let Some(job) = jobs.join_next().await {
        let (i, result) = job?;
        results.insert(i, result);
    }
    Ok(results.into_values().collect())
}

fn lookup(opts: &RunTaskOptions) -> Result<&RepoConfig> {
    let key = &opts.request.repo;
    if key.is_empty() || key == "." || key == ".." || key.contains(['/', '\\', '\0']) {
        return Err(WorkerError::Invalid("invalid repository name".into()));
    }
    opts.config
        .repos
        .get(key)
        .ok_or_else(|| WorkerError::Invalid(format!("unknown repository {key}")))
}
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    cmd.current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "--literal-pathspecs",
        ])
        .args(args);
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(WorkerError::Invalid(format!(
            "git {} failed ({})",
            args.first().unwrap_or(&""),
            out.status
        )));
    }
    Ok(String::from_utf8(out.stdout)
        .map_err(|_| WorkerError::Invalid("git returned non UTF-8".into()))?
        .trim_end_matches(['\r', '\n'])
        .into())
}

pub(crate) fn initial_proof(run: &NewRun) -> ProofPacket {
    ProofPacket {
        run_id: run.run_id,
        repo: run.repo.clone(),
        blueprint: run.blueprint,
        risk_tier: run.risk_tier,
        status: RunStatus::Running,
        branch: None,
        base_sha: None,
        verified_tree_sha: None,
        commit_sha: None,
        pr_url: None,
        repro: ReproProof {
            required: matches!(
                run.blueprint,
                BlueprintKind::Bugfix | BlueprintKind::Security
            ),
            base_failed: None,
            patched_passed: None,
            test_command: None,
            excerpt: None,
        },
        verify: VerifySummary {
            ok: false,
            tamper_ok: false,
            secrets_ok: false,
            mode: "pending".into(),
            steps: vec![],
        },
        holdout: pending_holdout(),
        review: ReviewSummary {
            ok: false,
            results: vec![],
        },
        cost: CostSummary {
            total_usd: 0.,
            input_tokens: 0,
            output_tokens: 0,
            budget_usd: run.options.budget.max_budget_usd,
        },
        diff_stat: String::new(),
        account_events: Vec::new(),
        builder_routing: None,
    }
}

pub async fn shutdown_signal() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {r=tokio::signal::ctrl_c()=>r?,_=term.recv()=>{}}
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

/// Enqueue a new run and execute it under a fenced local lease.
pub async fn run_factory_task(opts: RunTaskOptions, store: &WorkerStore) -> Result<RunTaskOutcome> {
    execute(opts, store, false, None).await
}
/// Reclaim a queued attempt, restore its host-side checkpoint and verify the candidate again.
pub async fn resume_factory_task(
    opts: ResumeTaskOptions,
    store: &WorkerStore,
) -> Result<RunTaskOutcome> {
    execute(opts.options, store, true, None).await
}

fn infra_error_detail(error: WorkerError) -> String {
    // Transport URLs, invalid JSON values and panic payloads can include private input.
    let message = match error {
        WorkerError::Http(e) | WorkerError::Proxy(factory_proxy::ProxyError::Client(e)) => {
            e.without_url().to_string()
        }
        WorkerError::Json(e)
        | WorkerError::Verify(VerifyError::Json(e) | VerifyError::Review(ReviewError::Json(e)))
        | WorkerError::Store(factory_store::StoreError::Json(e)) => {
            format!("invalid JSON at line {} column {}", e.line(), e.column())
        }
        WorkerError::Join(e) if e.is_panic() => "worker task panicked".into(),
        e => e.to_string(),
    };
    message
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(1024)
        .collect()
}

pub(crate) async fn execute(
    mut opts: RunTaskOptions,
    store: &WorkerStore,
    resume: bool,
    remote: Option<RemoteAttempt>,
) -> Result<RunTaskOutcome> {
    lookup(&opts)?;
    opts.factory_root = opts.factory_root.canonicalize()?;
    let exec = &opts.request.options.execution;
    exec.validate(opts.request.options.draft_pr, opts.request.builder, false)
        .map_err(|s| WorkerError::Invalid(s.into()))?;
    let cfg = Arc::make_mut(&mut opts.config);
    cfg.proxy.enabled &= !exec.no_proxy;
    if opts.request.options.budget.max_budget_usd.is_some() && !exec.no_gate && !cfg.proxy.enabled {
        return Err(WorkerError::Invalid(
            "capped reviewer turns require proxy accounting".into(),
        ));
    }
    cfg.factory.hydrate_worktrees &= !exec.no_hydrate;
    if let Some(n) = exec.max_repairs {
        cfg.factory.max_repairs = n;
    }
    if let Some(n) = exec.max_review_fixes {
        cfg.factory.max_review_fixes = n;
    }
    if let Some(n) = exec.timeout_sec {
        opts.timeout = Duration::from_secs(n.into());
        cfg.review.default_timeout_sec = n;
    }
    opts.skip_holdout |= exec.skip_holdout;
    let run = &opts.request;
    let id = run.run_id;
    let defaults = &opts.config.factory;
    let interval = Duration::from_secs(defaults.heartbeat_interval_sec.into());
    if interval.is_zero() || defaults.lease_ttl_sec <= defaults.heartbeat_interval_sec {
        return Err(WorkerError::Invalid("invalid lease interval".into()));
    }
    let lease = if let Some(remote) = &remote {
        remote.start_local(store, run, defaults.lease_ttl_sec, resume)?
    } else {
        let registration = crate::remote::registration(&opts.worker_id, &opts.config);
        store.register_local_worker(&registration)?;
        store.start_local_attempt(run, &opts.worker_id, defaults.lease_ttl_sec, resume)?
    };
    // Dropping a run future (including remote lease loss) abandons only our fenced attempt.
    struct Guard<'a>(&'a WorkerStore, &'a Lease, bool);
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            if self.2 {
                let _ = self.0.release_lease(self.1);
            }
        }
    }
    let mut guard = Guard(store, &lease, true);
    let run_dir = opts
        .factory_root
        .join("runs")
        .join(format!("{}-{id}", run.repo));
    fs::create_dir_all(&run_dir)?;
    let mut proof = initial_proof(run);
    let (status, detail) = {
        let work = pipeline(
            &opts,
            store,
            &lease,
            &run_dir,
            &mut proof,
            resume,
            remote.as_ref(),
        );
        tokio::pin!(work);
        let cancel = remote.as_ref().map(|r| r.cancel.clone());
        let cancel = async move {
            if let Some(mut rx) = cancel {
                let _ = rx.wait_for(|v| *v).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::pin!(cancel);
        let mut beat = tokio::time::interval(interval);
        let signal = shutdown_signal();
        tokio::pin!(signal);
        let result = loop {
            tokio::select! {
                biased;
                _ = &mut cancel => break Err(WorkerError::Stopped(RunStatus::Interrupted)),
                result = &mut signal => {
                    result?;
                    break Err(WorkerError::Stopped(RunStatus::Interrupted));
                }
                _ = beat.tick() => { store.renew_lease(&lease, defaults.lease_ttl_sec)?; }
                result = &mut work => break result,
            }
        };
        match result {
            Ok(status) => (status, None),
            Err(WorkerError::Stopped(status)) => (status, None),
            Err(WorkerError::QuotaDeferred {
                retry_after,
                reason,
            }) => {
                return Err(WorkerError::QuotaDeferred {
                    retry_after,
                    reason,
                });
            }
            Err(e) => (RunStatus::InfraError, Some(infra_error_detail(e))),
        }
    };
    proof.status = status;
    if !opts.config.accounts.is_empty() || opts.lease_credentials.is_some() {
        proof.account_events = store
            .events(id)?
            .into_iter()
            .filter(|event| event.message.starts_with(ACCOUNT_EVENT_PREFIX))
            .map(|event| event.message)
            .collect();
    }
    let record = store
        .get_run(id)?
        .ok_or_else(|| WorkerError::Invalid("run missing".into()))?;
    if let Some(message) = &detail {
        // A claimed run is still Queued until the first pipeline milestone.
        let phase = if record.phase == RunPhase::Queued {
            RunPhase::Building
        } else {
            record.phase
        };
        store.append_event(&lease, phase, &format!("infra error: {message}"))?;
    }
    proof.cost = CostSummary {
        total_usd: record.usage.cost_usd,
        input_tokens: record.usage.input_tokens,
        output_tokens: record.usage.output_tokens,
        budget_usd: run.options.budget.max_budget_usd,
    };
    store.renew_lease(&lease, defaults.lease_ttl_sec)?;
    let bytes = serde_json::to_vec_pretty(&proof)?;
    atomic_write(&run_dir.join("proof-packet.json"), &bytes)?;
    atomic_write(&run_dir.join("report.json"), &bytes)?;
    let report = format!(
        "# Factory run {id}\n\nRepository: {}\n\nBlueprint: {:?}\n\nStatus: {:?}\n\n{}\n\n{}\n",
        run.repo,
        run.blueprint,
        status,
        detail.unwrap_or_default(),
        proof.diff_stat
    );
    atomic_write(&run_dir.join("report.md"), report.as_bytes())?;
    let artifact_sha = store.put_artifact("application/json", &bytes)?;
    store.complete_run(&lease, status, Some(&proof))?;
    guard.2 = false;
    Ok(RunTaskOutcome {
        proof,
        run_dir,
        artifact_sha,
    })
}

#[tokio::test]
async fn pipeline_infra_error_records_reason_before_completion() {
    let root = tempfile::tempdir().unwrap();
    let store = factory_store::SqliteStore::open(root.path().join("state.db")).unwrap();
    let mut config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let repo = config.repos.get_mut("factory").unwrap();
    repo.path = root.path().join("missing");
    repo.remote_pattern = None;
    let request = NewRun::new(
        "factory",
        "fixture",
        BlueprintKind::Feature,
        RiskTier::T0,
        AgentCli::Codex,
    );
    let id = request.run_id;
    let opts = RunTaskOptions::new(root.path().into(), Arc::new(config), request);
    assert_eq!(
        run_factory_task(opts, &store).await.unwrap().proof.status,
        RunStatus::InfraError
    );
    let events = store.events(id).unwrap();
    let [.., diagnostic, completion] = &events[..] else {
        panic!("missing failure events")
    };
    assert!(diagnostic.message.starts_with("infra error: "));
    assert!(diagnostic.message.contains("no remote_url is configured"));
    assert_eq!(completion.phase, RunPhase::Failed);
    assert_eq!(completion.message, "completed");
}

#[test]
fn infra_errors_omit_multiline_details_and_bound_display_text() {
    let detail = infra_error_detail(WorkerError::Invalid(format!(
        "a\0{}\nprivate fixture",
        "é".repeat(2000)
    )));
    assert_eq!(detail.chars().count(), 1024);
    assert!(detail.chars().all(|c| c == 'a' || c == 'é'));
}

#[test]
fn execute_future_fits_stack_budget() {
    let root = tempfile::tempdir().unwrap();
    let store = factory_store::SqliteStore::open(root.path().join("state.db")).unwrap();
    let config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let request = NewRun::new(
        "fixture",
        "Measure the worker future",
        BlueprintKind::Feature,
        RiskTier::T0,
        AgentCli::Codex,
    );
    let opts = RunTaskOptions::new(root.path().into(), Arc::new(config), request);
    let future = execute(opts, &store, false, None);
    let size = std::mem::size_of_val(&future);
    assert!(size <= 16 * 1024, "Worker execute future is {size} bytes");
}

// The stack-check API builds its own command environment. Apply the same slot settings
// to checks, regression assertions and builders at the common sandbox boundary.
struct BuildBackend {
    inner: Box<dyn SandboxBackend>,
    env: BTreeMap<String, String>,
}
impl SandboxBackend for BuildBackend {
    fn platform(&self) -> SandboxPlatform {
        self.inner.platform()
    }
    fn run<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        mut command: SandboxedCommand,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = std::result::Result<std::process::Output, SandboxError>,
                > + Send
                + 'a,
        >,
    > {
        command.env.extend(self.env.clone());
        self.inner.run(spec, command)
    }
}
struct Task<'a> {
    opts: &'a RunTaskOptions,
    store: &'a WorkerStore,
    lease: &'a Lease,
    dir: &'a Path,
    repo: &'a RepoConfig,
    meta: WorktreeMeta,
    remote: Option<&'a RemoteAttempt>,
    backend: BuildBackend,
    spec: SandboxSpec,
    proxy: Option<Arc<ProxyServer>>,
    accounts: Option<AccountPolicy>,
    routing: BuilderRouting,
    rpc_launcher: Option<Arc<dyn RpcProcessLauncher>>,
}
fn now_epoch_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
fn merge_future_reset_at(current: Option<i64>, candidate: Option<i64>, now: i64) -> Option<i64> {
    let current = current.filter(|&ts| ts > now);
    let candidate = candidate.filter(|&ts| ts > now);
    match (current, candidate) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}
async fn report_coordinator_quota_hit(
    provider: &dyn LeaseCredentialProvider,
    run_id: &str,
    instance_id: &str,
    cooldown_sec: Option<u64>,
    resets_at: Option<i64>,
    reason: Option<&str>,
) {
    let reason = reason.and_then(sanitize_quota_reason);
    if let Err(err) = provider
        .report_quota_hit(
            run_id,
            instance_id,
            cooldown_sec.or(Some(COORDINATOR_QUOTA_COOLDOWN_SEC)),
            resets_at,
            reason.as_deref(),
        )
        .await
    {
        let detail = match err {
            WorkerError::Http(e) => e.without_url().to_string(),
            other => other.to_string(),
        };
        tracing::warn!(
            run_id,
            instance_id,
            error = %detail,
            "failed to report coordinator quota hit"
        );
    }
}
fn spent_usd(store: &WorkerStore, id: Uuid, remote: Option<&RemoteAttempt>) -> Result<f64> {
    let run = store
        .get_run(id)?
        .ok_or_else(|| WorkerError::Invalid("run missing".into()))?;
    Ok(run.usage.cost_usd + remote.map_or(0., |r| r.spent_elsewhere))
}

impl Task<'_> {
    fn event(&self, phase: RunPhase, message: &str) -> Result<()> {
        Ok(self.store.append_event(self.lease, phase, message)?)
    }
    fn account_event(&self, phase: RunPhase, message: &str) -> Result<()> {
        tracing::info!(run_id = %self.lease.run_id, "{message}");
        self.event(phase, message)
    }
    fn repro_options(&self) -> ReproCheckOptions<'_> {
        ReproCheckOptions {
            meta: &self.meta,
            repo: self.repo,
            spec: &self.spec,
            hydrate: self.opts.config.factory.hydrate_worktrees,
            timeout: self.opts.timeout,
        }
    }
    fn fence(&self) -> Result<()> {
        if self
            .remote
            .is_some_and(|r| *r.cancel.borrow() || r.cancel.has_changed().is_err())
        {
            return Err(WorkerError::Stopped(RunStatus::Interrupted));
        }
        self.store
            .renew_lease(self.lease, self.opts.config.factory.lease_ttl_sec)?;
        Ok(())
    }
    fn check_branch(&self) -> Result<()> {
        self.fence()?;
        let m = &self.meta;
        if git(&m.worktree_dir, &["rev-parse", "--abbrev-ref", "HEAD"])? != m.branch
            || git(&m.worktree_dir, &["rev-parse", "HEAD"])? != m.base_sha
        {
            return Err(WorkerError::Stopped(RunStatus::FailBranchDrift));
        }
        Ok(())
    }
    fn spent(&self) -> Result<f64> {
        spent_usd(self.store, self.lease.run_id, self.remote)
    }
    async fn record_turn_with_transcript(
        &self,
        turn: &Turn,
        findings: &[StructuredFinding],
        transcript: Option<(&str, &str)>,
    ) -> Result<()> {
        let transcript_sha = save_turn_transcript(self.dir, turn.turn_id, transcript);
        self.store.record_turn(self.lease, turn, findings)?;
        if turn.cli == AgentCli::Codex
            && let Some(id) = turn
                .account_id
                .as_deref()
                .and_then(|id| id.strip_prefix("coord:"))
            && let Some(("jsonl", raw)) = transcript
            && let Some(plan) = crate::plan_limits::codex_rollout_limits(raw, now_epoch_sec())
        {
            self.opts.account_state.record_managed_plan(id, plan);
        }
        if let (Some(sha), Some((_, raw))) = (transcript_sha, transcript) {
            let telemetry = scan_turn_transcript(turn.cli, raw);
            let model = telemetry
                .model
                .filter(|m| !m.trim().is_empty() && !m.eq_ignore_ascii_case("unknown"))
                .unwrap_or_else(|| turn.model.clone());
            let pricing = PricingTable::from_config(&self.opts.config.pricing);
            let metrics = telemetry
                .usage
                .as_ref()
                .map(|tokens| pricing.cli_usage(&model, tokens))
                .unwrap_or(turn.usage);
            let cache_savings_usd = pricing.cache_savings_usd(&model, metrics.cached_input_tokens);
            let (fast_usd, ultrafast_usd) = match telemetry.speed.as_deref() {
                Some("priority" | "fast") => (metrics.cost_usd, 0.0),
                Some("ultrafast") => (0.0, metrics.cost_usd),
                _ => (0.0, 0.0),
            };
            let _ = self.store.record_transcript_usage(&TranscriptUsageRecord {
                turn_id: turn.turn_id,
                run_id: self.lease.run_id,
                repo: self.opts.request.repo.clone(),
                worker_id: self.opts.worker_id.clone(),
                cli: turn.cli,
                model,
                effort: telemetry.effort.or_else(|| turn.effort.clone()),
                cost_usd: metrics.cost_usd,
                cache_savings_usd,
                fast_usd,
                ultrafast_usd,
                input_tokens: metrics.input_tokens,
                cached_input_tokens: metrics.cached_input_tokens,
                cache_write_tokens: telemetry
                    .usage
                    .as_ref()
                    .map_or(0, |u| u.cache_creation_input_tokens),
                output_tokens: metrics.output_tokens,
                transcript_sha256: sha,
                created_at: None,
            });
        }
        if let Some(remote) = self.remote {
            remote.submit(turn, findings).await?;
        }
        Ok(())
    }
    async fn try_defer_for_quota(
        &self,
        run_id_str: &str,
        latest_quota_reset_at: Option<i64>,
        last_quota_reason: Option<&str>,
    ) -> Option<WorkerError> {
        let (Some(cred_provider), Some(lease_token)) = (
            self.opts.lease_credentials.as_deref(),
            self.opts.lease_token,
        ) else {
            return None;
        };
        let now = now_epoch_sec();
        let retry_after = latest_quota_reset_at.filter(|&ts| ts > now)?;
        let reason = last_quota_reason
            .and_then(sanitize_quota_reason)
            .unwrap_or_else(|| "provider quota exhausted".into());
        match cred_provider
            .defer_run_for_quota(run_id_str, lease_token, retry_after, Some(&reason))
            .await
        {
            Ok(()) => Some(WorkerError::QuotaDeferred {
                retry_after,
                reason,
            }),
            Err(err) => {
                let detail = match err {
                    WorkerError::Http(e) => e.without_url().to_string(),
                    other => other.to_string(),
                };
                tracing::warn!(
                    run_id = run_id_str,
                    retry_after,
                    error = %detail,
                    "failed to defer run for quota reset; falling through to turn failure"
                );
                None
            }
        }
    }
    async fn turn(&self, phase: RunPhase, prompt: String) -> Result<String> {
        let run = &self.opts.request;
        let cli = self.routing.cli;
        let model = self.routing.model.as_deref();
        let effort = self.routing.effort_for(phase);
        let pricing = PricingTable::from_config(&self.opts.config.pricing);
        let run_id_str = self.lease.run_id.to_string();
        let mut tried = BTreeSet::new();
        let mut tried_coordinator_ids: Vec<String> = Vec::new();
        let mut coordinator_exhausted = false;
        let mut latest_quota_reset_at: Option<i64> = None;
        let mut last_quota_reason: Option<String> = None;
        let mut had_quota_hit = false;
        loop {
            let spent = self.spent()?;
            if !run.options.budget.allows_turn(spent) {
                return Err(WorkerError::Stopped(RunStatus::BudgetExceeded));
            }
            if effort != self.routing.effort.as_deref()
                && let Some(effort) = effort
            {
                self.event(phase, &format!("builder turn (repair effort {effort:?})"))?;
            } else {
                self.event(phase, "builder turn")?;
            }
            let capped = run.options.budget.max_budget_usd.is_some();
            let mut coordinator_instance_id = None;
            let mut auth = None;
            if !coordinator_exhausted
                && let Some(cred_provider) = self.opts.lease_credentials.as_deref()
            {
                if let Some((instance_id, turn_auth)) = resolve_coordinator_auth(
                    cred_provider,
                    &run_id_str,
                    &self.opts.account_state,
                    cli,
                    &mut tried_coordinator_ids,
                    &self.spec,
                    self.proxy.as_deref(),
                    capped,
                    true,
                )
                .await
                {
                    self.account_event(
                        phase,
                        &format!(
                            "{ACCOUNT_EVENT_PREFIX}{cli:?}/{} active for builder",
                            turn_auth.id
                        ),
                    )?;
                    coordinator_instance_id = Some(instance_id);
                    auth = Some(turn_auth);
                } else {
                    coordinator_exhausted = true;
                }
            }
            if auth.is_none()
                && let Some(accounts) = &self.accounts
                && cli != AgentCli::Antigravity
            {
                let Some(turn_auth) = accounts.prepare(
                    &self.opts.account_state,
                    cli,
                    &mut tried,
                    &self.spec,
                    self.proxy.as_deref(),
                    AccountAccess {
                        capped: run.options.budget.max_budget_usd.is_some(),
                        allow_mcp: true,
                    },
                )?
                else {
                    if had_quota_hit
                        && let Some(deferred) = self
                            .try_defer_for_quota(
                                &run_id_str,
                                latest_quota_reset_at,
                                last_quota_reason.as_deref(),
                            )
                            .await
                    {
                        return Err(deferred);
                    }
                    let message =
                        format!("{ACCOUNT_EVENT_PREFIX}{cli:?} builder has no eligible account");
                    self.account_event(phase, &message)?;
                    return Err(WorkerError::Invalid(message));
                };
                self.account_event(
                    phase,
                    &format!(
                        "{ACCOUNT_EVENT_PREFIX}{cli:?}/{} active for builder",
                        turn_auth.id
                    ),
                )?;
                auth = Some(turn_auth);
            }
            if auth.is_none()
                && coordinator_exhausted
                && had_quota_hit
                && !tried_coordinator_ids.is_empty()
            {
                let has_local_fallback = self.proxy.is_some()
                    && cli
                        .api_key_env()
                        .and_then(|k| std::env::var(k).ok())
                        .is_some_and(|v| !v.is_empty());
                if !has_local_fallback {
                    if let Some(deferred) = self
                        .try_defer_for_quota(
                            &run_id_str,
                            latest_quota_reset_at,
                            last_quota_reason.as_deref(),
                        )
                        .await
                    {
                        return Err(deferred);
                    }
                    return Err(WorkerError::Stopped(RunStatus::Error));
                }
            }
            let (account_id, _default_account) = self.opts.account_state.begin_turn(
                &self.opts.config,
                cli,
                self.proxy.is_some(),
                auth.as_ref(),
            );
            let id = Uuid::new_v4();
            let transport = resolve_transport_mode(self.opts.config.factory.provider_transport);
            let log_path = self.dir.join(format!("turn-{id}.log"));
            let builder_opts = BuilderTurnOptions {
                cli,
                prompt: &prompt,
                model,
                effort,
                budget: run.options.budget,
                spent_usd: spent,
                spec: &self.spec,
                proxy_server: self.proxy.as_deref(),
                pricing: &pricing,
                tool_env: &self.backend.env,
                log_path: &log_path,
                timeout: self.opts.timeout,
            };
            let result = if transport == ProviderTransportMode::Cli {
                run_builder_turn_with_auth_and_rpc(
                    &builder_opts,
                    self.backend.inner.as_ref(),
                    auth.as_ref(),
                    None,
                )
                .await?
            } else {
                let (sink, mut rx) = build_rpc_event_sink(
                    auth.as_ref(),
                    self.proxy.as_deref(),
                    &self.opts.account_state,
                );
                let default_launcher = SandboxProcessLauncher;
                let launcher: &dyn RpcProcessLauncher =
                    self.rpc_launcher.as_deref().unwrap_or(&default_launcher);
                let rpc_opts = RpcRuntimeOptions {
                    transport,
                    launcher,
                    event_sink: Some(sink),
                };
                let turn_fut = Box::pin(run_builder_turn_with_auth_and_rpc(
                    &builder_opts,
                    self.backend.inner.as_ref(),
                    auth.as_ref(),
                    Some(rpc_opts),
                ));
                let drain_fut = async {
                    while let Some(line) = rx.recv().await {
                        let _ = self.event(phase, &line);
                    }
                };
                let (res, ()) = tokio::join!(turn_fut, drain_fut);
                res?
            };
            if result.launched {
                self.record_turn_with_transcript(
                    &Turn {
                        turn_id: id,
                        role: TurnRole::Builder,
                        cli,
                        account_id: Some(account_id),
                        model: result.model,
                        effort: result.effort,
                        verdict: None,
                        usage: result.usage,
                    },
                    &[],
                    result.transcript.as_ref().map(|(e, s)| (*e, s.as_str())),
                )
                .await?;
            }
            if result.quota_limited {
                had_quota_hit = true;
                let now = now_epoch_sec();
                latest_quota_reset_at =
                    merge_future_reset_at(latest_quota_reset_at, result.quota_reset_at, now);
                if let Some(reason) = sanitize_quota_reason(&result.last_message) {
                    last_quota_reason = Some(reason);
                }
            }
            if result.quota_limited && auth.is_none() {
                self.opts
                    .account_state
                    .note_default_quota(cli, self.proxy.is_some());
            }
            if result.quota_limited
                && let (Some(cred_provider), Some(instance_id)) = (
                    self.opts.lease_credentials.as_deref(),
                    coordinator_instance_id,
                )
            {
                let now = now_epoch_sec();
                let cooldown_sec = match result.quota_reset_at {
                    Some(ts) if ts > now => (ts - now).clamp(30, 86_400) as u64,
                    _ => COORDINATOR_QUOTA_COOLDOWN_SEC,
                };
                report_coordinator_quota_hit(
                    cred_provider,
                    &run_id_str,
                    &instance_id,
                    Some(cooldown_sec),
                    result.quota_reset_at,
                    Some(result.last_message.as_str()),
                )
                .await;
                self.account_event(
                    phase,
                    &format!(
                        "{ACCOUNT_EVENT_PREFIX}{cli:?}/coord:{instance_id} cooldown for {cooldown_sec}s (builder)"
                    ),
                )?;
                tried_coordinator_ids.push(instance_id);
                self.check_branch()?;
                continue;
            }
            if result.quota_limited
                && let (Some(accounts), Some(auth)) = (&self.accounts, auth)
            {
                let seconds = accounts.cooldown(&auth);
                self.account_event(
                    phase,
                    &format!(
                        "{ACCOUNT_EVENT_PREFIX}{cli:?}/{} cooldown for {seconds}s (builder)",
                        auth.id
                    ),
                )?;
                self.check_branch()?;
                continue;
            }
            if result.status != RunStatus::Pass {
                if result.quota_limited
                    && result.status != RunStatus::BudgetExceeded
                    && let Some(deferred) = self
                        .try_defer_for_quota(
                            &run_id_str,
                            latest_quota_reset_at,
                            last_quota_reason.as_deref(),
                        )
                        .await
                {
                    return Err(deferred);
                }
                return Err(WorkerError::Stopped(result.status));
            }
            self.check_branch()?;
            return Ok(result.last_message);
        }
    }
    fn blocking<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        let interval = Duration::from_secs(self.opts.config.factory.heartbeat_interval_sec.into());
        self.store
            .renew_lease(self.lease, self.opts.config.factory.lease_ttl_sec)?;
        std::thread::scope(|scope| {
            let (stop, wait) = std::sync::mpsc::channel::<()>();
            let pulse = scope.spawn(move || {
                while wait.recv_timeout(interval) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                {
                    self.store
                        .renew_lease(self.lease, self.opts.config.factory.lease_ttl_sec)?;
                }
                Ok::<_, WorkerError>(())
            });
            let result = work();
            drop(stop);
            pulse
                .join()
                .map_err(|_| WorkerError::Invalid("lease heartbeat terminated".into()))??;
            result
        })
    }
    fn tree(&self) -> Result<String> {
        self.blocking(|| Ok(compute_worktree_tree_sha(&self.meta.worktree_dir)?))
    }
    fn scan(&self, staged_only: bool, history_only: bool) -> Result<bool> {
        Ok(scan_repo_secrets(
            &self.meta.worktree_dir,
            &SecretScanOptions {
                staged_only,
                history_only,
                base_ref: self.meta.base_sha.clone(),
                public: self.repo.public,
                ..Default::default()
            },
            Some(self.store),
        )?
        .ok)
    }
}
async fn pipeline(
    opts: &RunTaskOptions,
    store: &WorkerStore,
    lease: &Lease,
    dir: &Path,
    proof: &mut ProofPacket,
    resume: bool,
    remote: Option<&RemoteAttempt>,
) -> Result<RunStatus> {
    let repo = lookup(opts)?;
    let run = &opts.request;
    let defaults = &opts.config.factory;
    let routing = opts.builder_routing(|cli| factory_sandbox::find_on_path(cli.binary()).is_some());
    proof.builder_routing = Some(routing.clone());
    run.options
        .execution
        .validate(
            run.options.draft_pr,
            routing.cli,
            opts.config.review.cross_model_diversity,
        )
        .map_err(|s| WorkerError::Invalid(s.into()))?;
    let root = opts.factory_root.join("worktrees");
    let existing = if resume {
        list_worktrees(&root, Some(&run.repo))?
            .into_iter()
            .find(|w| w.run_id == run.run_id)
    } else {
        None
    };
    let meta = match existing {
        Some(w) if w.repo_dir == repo.path.canonicalize()? => w.meta,
        Some(_) => return Err(WorkerError::Invalid("resume repository mismatch".into())),
        None => {
            let repo = repo.clone();
            let run = run.clone();
            tokio::task::spawn_blocking(move || {
                create_worktree_at(
                    &root,
                    &run.repo,
                    &repo,
                    run.run_id,
                    &run.task,
                    "factory",
                    &run.options.execution,
                )
            })
            .await??
        }
    };
    proof.branch = Some(meta.branch.clone());
    proof.base_sha = Some(meta.base_sha.clone());
    store.append_event(lease, RunPhase::WorktreeReady, "worktree ready")?;
    let message = routing.summary();
    tracing::info!(run_id = %run.run_id, "{message}");
    store.append_event(lease, RunPhase::WorktreeReady, &message)?;
    let wt = meta.worktree_dir.canonicalize()?;
    let mode = defaults
        .sandbox_mode
        .for_run(run.options.unsafe_no_sandbox)?;
    let backend = default_backend(mode)?;
    let common = git(
        &wt,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let holdouts = std::path::absolute(&defaults.holdouts_dir)?;
    let siblings = opts
        .config
        .repos
        .values()
        .filter_map(|r| r.path.canonicalize().ok())
        .collect::<Vec<_>>();
    let mut policy = build_default_policy(
        &wt,
        &[holdouts],
        Some(&opts.factory_root),
        Some(Path::new(&common)),
        &siblings,
        mode,
        SandboxNetwork::loopback_only(),
    );
    policy
        .deny_read
        .push(opts.factory_root.join("factory.local.toml"));
    let mut env = build_tool_env(defaults, repo);
    if mode == SandboxMode::Strict {
        env.remove("RUSTC_WRAPPER");
    }
    env.insert("FACTORY_PORT_BASE".into(), opts.port_base.to_string());
    let map = ["feature-map.json", "feature-map.toml"]
        .into_iter()
        .map(|f| wt.join(f))
        .find(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()))
        .map(|p| FeatureMap::load(&p))
        .transpose()
        .map_err(|e| WorkerError::Invalid(e.to_string()))?;
    if opts.config.proxy.enabled && opts.config.accounts.is_empty() {
        for root in std::env::home_dir()
            .into_iter()
            .flat_map(|p| [p.join(".codex"), p.join(".claude")])
            .chain(
                ["CODEX_HOME", "CLAUDE_CONFIG_DIR"]
                    .into_iter()
                    .filter_map(std::env::var_os)
                    .map(PathBuf::from),
            )
        {
            policy
                .deny_read
                .extend(["auth.json", ".credentials.json"].map(|f| root.join(f)));
        }
    }
    let mut spec = SandboxSpec {
        worktree: wt,
        policy,
    };
    let accounts = AccountPolicy::new(&opts.config, &mut spec)?;
    let mut frozen = None;
    let proxy = if opts.config.proxy.enabled {
        if !opts.config.proxy.bind.ip().is_loopback() {
            return Err(WorkerError::Invalid("run proxy must bind loopback".into()));
        }
        let budget = run
            .options
            .budget
            .remaining(spent_usd(store, run.run_id, remote)?);
        let mut cfg = ProxyConfigRuntime::from_config(&opts.config, budget);
        let accounts = opts.account_state.clone();
        cfg.rate_limit_hook = Some(Arc::new(move |provider, id, limits, quota| {
            accounts.record_proxy_limits(provider, id, limits, quota);
        }));
        cfg.tool_scope = ToolScope::for_blueprint(run.blueprint, &opts.config.proxy)?;
        cfg.tools.push(Arc::new(RepoInfoTool::new(&run.repo, repo)));
        if let Some(map) = &map {
            let mut f = tempfile::Builder::new().suffix(".json").tempfile_in(dir)?;
            serde_json::to_writer(f.as_file_mut(), map)?;
            cfg.tools.push(Arc::new(FeatureMapTool::new(f.path())));
            frozen = Some(f);
        }
        Some(Arc::new(ProxyServer::start(cfg).await?))
    } else {
        None
    };
    let task = Task {
        opts,
        store,
        lease,
        dir,
        repo,
        meta,
        remote,
        backend: BuildBackend {
            inner: backend,
            env,
        },
        spec,
        proxy,
        accounts,
        routing,
        rpc_launcher: None,
    };
    let result = phases(&task, proof, map.as_ref(), resume).await;
    if let Some(proxy) = task.proxy
        && let Ok(proxy) = Arc::try_unwrap(proxy)
    {
        proxy.shutdown().await;
    }
    drop(frozen);
    result
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Checkpoint {
    base_sha: String,
    repro: Option<ReproGateResult>,
    implemented: bool,
}

async fn phases(
    t: &Task<'_>,
    p: &mut ProofPacket,
    map: Option<&FeatureMap>,
    resume: bool,
) -> Result<RunStatus> {
    t.check_branch()?;
    let mut request = t.opts.request.clone();
    if let Some(number) = request.issue.as_ref().and_then(serde_json::Value::as_u64) {
        let repo = t.repo.clone();
        let detail = tokio::task::spawn_blocking(move || fetch_issue(&repo, number)).await??;
        request.issue = Some(serde_json::to_value(detail)?);
    }
    let run = &request;
    let plan = BlueprintPlan::new(run.blueprint);
    let wt = &t.meta.worktree_dir;
    let path = t.dir.join("checkpoint.json");
    let mut checkpoint: Checkpoint = if resume && path.try_exists()? {
        serde_json::from_reader(fs::File::open(&path)?)?
    } else {
        Checkpoint {
            base_sha: t.meta.base_sha.clone(),
            repro: None,
            implemented: false,
        }
    };
    if checkpoint.base_sha != t.meta.base_sha {
        return Ok(RunStatus::FailBranchDrift);
    }
    let prior = t.store.events(run.run_id)?;
    let mut recurring = vec![];
    for step in plan.steps {
        match step {
            BlueprintStep::Hydrate => {
                if resume
                    || t.tree()?
                        != git(wt, &["rev-parse", &format!("{}^{{tree}}", t.meta.base_sha)])?
                {
                    t.event(
                        RunPhase::Hydrating,
                        "hydration skipped on resumed or modified worktree",
                    )?;
                    continue;
                }
                t.event(RunPhase::Hydrating, "hydrate build dependencies")?;
                // Installers execute repo code: run them in the worktree sandbox, offline.
                let mut spec = t.spec.clone();
                spec.policy.network = SandboxNetwork::Denied;
                let r = hydrate_worktree(
                    &t.meta.repo_dir,
                    wt,
                    t.repo,
                    t.opts.config.factory.hydrate_worktrees,
                    Some((&t.backend, &spec)),
                )
                .await;
                for warning in r.warnings {
                    t.event(RunPhase::Hydrating, &warning)?;
                }
            }
            BlueprintStep::Repro | BlueprintStep::SecurityRegression => {
                if let Some(gate) = &checkpoint.repro {
                    p.repro = gate.proof.clone();
                    continue;
                }
                let base_tree = git(wt, &["rev-parse", "HEAD^{tree}"])?;
                // Never mistake a preexisting red gate for a new regression.
                if t.tree()? != base_tree {
                    p.repro.excerpt =
                        Some("worktree was modified before base regression pre-check".into());
                    t.event(
                        RunPhase::Reproducing,
                        "worktree modified before base pre-check",
                    )?;
                    return Ok(RunStatus::FailRepro);
                }
                let (clean, _, detail) =
                    assertion(None, &t.backend, &t.spec, t.opts.timeout).await?;
                if !clean {
                    p.repro.excerpt = Some(format!("base check failed before repro: {detail}"));
                    t.event(
                        RunPhase::Reproducing,
                        &format!("base check failed before repro: {detail}"),
                    )?;
                    return Ok(RunStatus::FailRepro);
                }
                if t.tree()? != base_tree {
                    return Ok(RunStatus::FailTreeMutated);
                }
                let mut prompt = build_repro_prompt(run);
                for _ in prior
                    .iter()
                    .filter(|e| e.phase == RunPhase::Reproducing)
                    .count()..2
                {
                    let message = t.turn(RunPhase::Reproducing, prompt.clone()).await?;
                    let gate = verify_repro_fails_on_base(&t.repro_options(), &message, &t.backend)
                        .await?;
                    p.repro = gate.proof.clone();
                    if p.repro.base_failed == Some(true) {
                        checkpoint.repro = Some(gate);
                        atomic_write(&path, &serde_json::to_vec(&checkpoint)?)?;
                        break;
                    }
                    prompt = format!(
                        "{}\nPrevious attempt: {}",
                        build_repro_prompt(run),
                        p.repro.excerpt.as_deref().unwrap_or("")
                    );
                }
                if checkpoint.repro.is_none() {
                    return Ok(RunStatus::FailRepro);
                }
            }
            BlueprintStep::AnalyzeRecurringFindings => {
                recurring = if run.options.execution.compact_findings.is_empty() {
                    t.store
                        .top_recurring_block_findings(Some(&run.repo), 90, 20)?
                } else {
                    run.options.execution.compact_findings.clone()
                };
            }
            BlueprintStep::DriftScan => {
                t.event(RunPhase::Building, "inspect drift in the minimal fix turn")?;
            }
            BlueprintStep::Implement
            | BlueprintStep::Patch
            | BlueprintStep::MinimalFix
            | BlueprintStep::GenerateLinterRule => {
                if checkpoint.implemented {
                    continue;
                }
                t.turn(
                    RunPhase::Building,
                    build_implementation_prompt(run, t.repo, map, &recurring),
                )
                .await?;
                checkpoint.implemented = true;
                atomic_write(&path, &serde_json::to_vec(&checkpoint)?)?;
            }
            BlueprintStep::Verify => {
                return gates(
                    t,
                    p,
                    checkpoint.repro.as_ref(),
                    plan.steps.contains(&BlueprintStep::Holdout),
                )
                .await;
            }
            BlueprintStep::Holdout
            | BlueprintStep::Seal
            | BlueprintStep::Review
            | BlueprintStep::CommitDraftPr => {
                return Err(WorkerError::Invalid("unexpected plan order".into()));
            }
        }
    }
    Err(WorkerError::Invalid("plan lacks verification".into()))
}

async fn gates(
    t: &Task<'_>,
    p: &mut ProofPacket,
    repro: Option<&ReproGateResult>,
    holdout: bool,
) -> Result<RunStatus> {
    let events = t.store.events(t.lease.run_id)?;
    let mut repairs = events
        .iter()
        .filter(|e| e.phase == RunPhase::Repairing)
        .count();
    let mut fixes = events
        .iter()
        .filter(|e| e.phase == RunPhase::ReviewFixing)
        .count();
    let wt = &t.meta.worktree_dir;
    loop {
        t.check_branch()?;
        t.event(RunPhase::Verifying, "verify candidate tree")?;
        let tree = t.tree()?;
        p.repro.patched_passed = None;
        p.holdout = pending_holdout();
        p.diff_stat = git(
            wt,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--stat",
                &t.meta.base_sha,
                &tree,
                "--",
            ],
        )?;
        p.verified_tree_sha = None;
        p.review = ReviewSummary {
            ok: false,
            results: vec![],
        };
        if tree == git(wt, &["rev-parse", "HEAD^{tree}"])? {
            p.verify = initial_proof(&t.opts.request).verify;
            return Ok(RunStatus::NoChanges);
        }
        let mut feedback = None;
        let tamper = check_config_tamper(
            wt,
            &t.meta.base_sha,
            t.opts.request.options.allow_config_edit,
        )?;
        p.verify = VerifySummary {
            mode: "preflight".into(),
            steps: vec![],
            ok: false,
            tamper_ok: tamper.ok,
            secrets_ok: false,
        };
        p.verify.secrets_ok = t.blocking(|| t.scan(false, false))?;
        if !p.verify.secrets_ok {
            feedback =
                Some("Remove files or credentials rejected by the trusted secret scanner.".into());
        } else if !tamper.ok {
            feedback = Some(format!(
                "Restore protected verification configuration: {:?}",
                tamper.violations
            ));
        } else {
            let checks = Box::pin(run_stack_checks(
                wt,
                &StackCheckOptions {
                    secrets_already_verified: true,
                    timeout: t.opts.timeout,
                    ..Default::default()
                },
                Some((&t.backend, &t.spec)),
            ))
            .await?;
            p.verify.mode = checks.mode;
            p.verify.steps = checks.steps.iter().map(|s| s.summary.clone()).collect();
            if !checks.ok {
                feedback = Some(
                    checks
                        .steps
                        .last()
                        .map(|s| {
                            format!(
                                "{} exited {:?}\n{}\n{}",
                                s.summary.name, s.summary.exit_code, s.stdout, s.stderr
                            )
                            .chars()
                            .take(8192)
                            .collect()
                        })
                        .unwrap_or_else(|| "No deterministic checks found".into()),
                );
            }
            if let Some(gate) = repro {
                let mut args = vec!["diff", "--name-only", "-z", &gate.test_tree, &tree, "--"];
                args.extend(gate.test_files.iter().map(String::as_str));
                let intact = git(wt, &args)?.is_empty();
                let pass = if checks.ok && intact {
                    let command = gate
                        .proof
                        .test_command
                        .as_deref()
                        .filter(|c| *c != "repository stack checks");
                    t.repro_options()
                        .check_tree(&tree, command, &t.backend)
                        .await?
                        .0
                } else {
                    false
                };
                p.repro.patched_passed = Some(pass);
                if !pass && feedback.is_none() {
                    feedback =
                        Some("Restore and pass the original pinned regression assertion.".into());
                }
            }
            p.verify.ok = feedback.is_none();
        }
        if p.verify.ok {
            if holdout && !t.opts.skip_holdout {
                t.event(RunPhase::Holdout, "run external holdout")?;
                p.holdout = holdout_check(t).await?;
                if !p.holdout.ok {
                    feedback = Some(
                        p.holdout
                            .symptom_summary
                            .clone()
                            .unwrap_or_else(|| "External holdout failed.".into()),
                    );
                }
            } else {
                p.holdout = skipped_holdout();
            }
        }
        t.check_branch()?;
        if t.tree()? != tree {
            return Ok(RunStatus::FailTreeMutated);
        }
        if p.holdout.infra_error {
            return Ok(RunStatus::InfraError);
        }
        if let Some(feedback) = feedback {
            if repairs >= t.opts.config.factory.max_repairs as usize {
                return Ok(RunStatus::FailVerify);
            }
            repairs += 1;
            t.turn(RunPhase::Repairing, build_repair_prompt(&feedback))
                .await?;
            continue;
        }
        t.event(RunPhase::Sealing, "record verified tree")?;
        p.verified_tree_sha = Some(tree.clone());
        let diff = collect_diff_context(
            wt,
            Some(&t.meta.base_sha),
            &t.repo.default_branch,
            t.repo.remote.as_deref().unwrap_or("origin"),
        )?;
        p.diff_stat = diff.diff_stat.clone();
        if t.opts.request.options.execution.no_gate {
            t.event(RunPhase::Sealing, "review skipped by operator")?;
            return t.blocking(|| seal(t, p, &tree));
        }
        t.event(RunPhase::Reviewing, "stateless cross-model review")?;
        p.review = reviewers(t, &diff).await?;
        t.check_branch()?;
        if t.tree()? != tree {
            return Ok(RunStatus::FailTreeMutated);
        }
        if !p.review.ok {
            if !t.opts.request.options.budget.allows_turn(t.spent()?) {
                return Ok(RunStatus::BudgetExceeded);
            }
            let blocks = p
                .review
                .results
                .iter()
                .filter_map(|r| r.review.as_ref())
                .flat_map(|r| r.findings.iter())
                .filter(|f| f.severity == FindingSeverity::Block)
                .cloned()
                .collect::<Vec<_>>();
            if fixes >= t.opts.config.factory.max_review_fixes as usize || blocks.is_empty() {
                return Ok(RunStatus::Block);
            }
            fixes += 1;
            t.turn(RunPhase::ReviewFixing, build_review_fix_prompt(&blocks))
                .await?;
            continue;
        }
        return t.blocking(|| seal(t, p, &tree));
    }
}
fn pending_holdout() -> HoldoutSummary {
    HoldoutSummary {
        ok: false,
        skipped: false,
        infra_error: false,
        status: "PENDING".into(),
        duration_ms: 0,
        symptom_summary: None,
        evidence: vec![],
    }
}
fn skipped_holdout() -> HoldoutSummary {
    HoldoutSummary {
        ok: true,
        skipped: true,
        infra_error: false,
        status: "SKIPPED".into(),
        duration_ms: 0,
        symptom_summary: None,
        evidence: vec![],
    }
}
async fn holdout_check(t: &Task<'_>) -> Result<HoldoutSummary> {
    let root = std::path::absolute(&t.opts.config.factory.holdouts_dir)?;
    #[cfg(unix)]
    let _cache = if let Some(remote) = t.remote {
        for checkout in [&t.meta.repo_dir, &t.meta.worktree_dir] {
            let checkout = checkout.canonicalize()?;
            if root.starts_with(&checkout) || checkout.starts_with(&root) {
                return Err(WorkerError::Invalid(
                    "holdout cache overlaps a checkout".into(),
                ));
            }
        }
        Some(remote.sync_holdout(&root, &t.opts.request.repo).await?)
    } else {
        None
    };
    #[cfg(not(unix))]
    if let Some(remote) = t.remote {
        remote.check_local_holdout_allowed()?;
    }
    let roots = [root];
    let Some(script) = resolve_holdout_script(&roots, &t.opts.request.repo, &t.meta.repo_dir)
    else {
        return Err(WorkerError::Invalid(
            "configured holdout unavailable; use skip_holdout to skip".into(),
        ));
    };
    let evidence = t.dir.join("evidence");
    if evidence.try_exists()? {
        fs::rename(
            &evidence,
            t.dir.join(format!("evidence-{}", Uuid::new_v4())),
        )?;
    }
    let spec = holdout_sandbox_spec(t.spec.clone(), &t.opts.config, &t.opts.request.repo)?;
    Ok(run_holdout(&HoldoutRunOptions {
        sandbox: Some((t.backend.inner.as_ref(), &spec)),
        sandbox_mode: t.spec.policy.mode,
        script: &script,
        repo_name: &t.opts.request.repo,
        repo_dir: &t.meta.worktree_dir,
        factory_root: &t.opts.factory_root,
        evidence_dir: &evidence,
        port_base: t.opts.port_base,
        timeout: t.opts.timeout,
    })
    .await?
    .into())
}

fn reviewer_fallback_clis(
    primary: AgentCli,
    builder: AgentCli,
    override_cli: Option<AgentCli>,
    cross_model_diversity: bool,
    available: &[AgentCli],
) -> Vec<AgentCli> {
    let mut clis = vec![primary];
    if override_cli.is_none() {
        for &candidate in available {
            if candidate != primary && (!cross_model_diversity || candidate != builder) {
                clis.push(candidate);
            }
        }
    }
    clis
}

async fn reviewers(t: &Task<'_>, diff: &DiffContext) -> Result<ReviewSummary> {
    let run = &t.opts.request;
    let builder = t.routing.cli;
    let spent = t.spent()?;
    if !run.options.budget.allows_turn(spent) {
        return Err(WorkerError::Stopped(RunStatus::BudgetExceeded));
    }
    let execution = &run.options.execution;
    let full = execution.full || run.blueprint == BlueprintKind::Security;
    let (ui, no_ui) = (execution.ui, execution.no_ui);
    let plan = select_reviewers(t.repo, &diff.changed_files, full, ui, no_ui);
    let mut jobs = JoinSet::new();
    let evidence = t.dir.join("evidence");
    let images = if evidence.is_dir() {
        fs::read_dir(&evidence)?
            .collect::<std::io::Result<Vec<_>>>()?
            .into_iter()
            .map(|e| e.path())
            .collect()
    } else {
        vec![]
    };
    if let Some(accounts) = &t.accounts {
        let config = &t.opts.config;
        return Box::pin(
            PooledReview {
                opts: &ReviewGateOptions {
                    worktree_dir: &t.spec.worktree,
                    repo_config: t.repo,
                    review_config: &config.review,
                    diff,
                    builder_cli: Some(builder),
                    override_cli: execution.reviewer_cli,
                    full,
                    ui,
                    no_ui,
                    evidence_root: evidence.is_dir().then_some(evidence.as_path()),
                    evidence_images: &images,
                    env: BTreeMap::new(),
                },
                accounts,
                state: &t.opts.account_state,
                spec: &t.spec,
                backend: t.backend.inner.as_ref(),
                proxy: t.proxy.as_deref(),
                config,
                task: Some(t),
            }
            .run(),
        )
        .await
        .map(|(summary, _)| summary);
    }
    let mut available = available_reviewer_clis();
    let capped = run.options.budget.max_budget_usd.is_some();
    if capped {
        available.retain(|cli| *cli != AgentCli::Antigravity);
    }
    let config = &t.opts.config.review;
    let reviewers = plan
        .into_iter()
        .map(|item| {
            let cli = choose_reviewer_cli(
                config.roles.get(&item.role),
                config,
                execution.reviewer_cli,
                Some(builder),
                &available,
            );
            (item, cli)
        })
        .collect::<Vec<_>>();
    if capped
        && reviewers
            .iter()
            .any(|(_, cli)| *cli == AgentCli::Antigravity)
    {
        return Err(WorkerError::Stopped(RunStatus::BudgetExceeded));
    }
    if config.cross_model_diversity && reviewers.iter().any(|(_, cli)| *cli == builder) {
        return Err(WorkerError::Invalid(
            "no different reviewer CLI available".into(),
        ));
    }
    for (item, primary_cli) in reviewers {
        let role = item.role;
        let candidates = reviewer_fallback_clis(
            primary_cli,
            builder,
            execution.reviewer_cli,
            config.cross_model_diversity,
            &available,
        );
        let mut role_review_cfg = config.clone();
        role_review_cfg.roles.retain(|r, _| *r == role);
        let repo = t.repo.clone();
        let dir = t.meta.worktree_dir.clone();
        let diff = diff.clone();
        let images = images.clone();
        let evidence = evidence.clone();
        let proxy_server = t.proxy.clone();
        let proxy_parent = t.proxy.as_deref().map(ProxyServer::handle);
        let lease_credentials = t.opts.lease_credentials.clone();
        let run_id_str = t.lease.run_id.to_string();
        let spec = t.spec.clone();
        let pricing = PricingTable::from_config(&t.opts.config.pricing);
        let account_state = t.opts.account_state.clone();
        jobs.spawn(async move {
            let mut recorded_turns = Vec::new();
            let mut failover_notes = Vec::new();
            let mut final_result = None;
            'candidates: for (idx, &cli) in candidates.iter().enumerate() {
                let mut attempt_cfg = role_review_cfg.clone();
                if idx > 0
                    && let Some(rc) = attempt_cfg.roles.get_mut(&role)
                {
                    // Avoid forwarding a model ID pinned for a different provider CLI.
                    rc.model = None;
                }
                let review_opts = ReviewGateOptions {
                    worktree_dir: &dir,
                    repo_config: &repo,
                    review_config: &attempt_cfg,
                    diff: &diff,
                    builder_cli: Some(builder),
                    override_cli: Some(cli),
                    full,
                    ui,
                    no_ui,
                    evidence_root: evidence.is_dir().then_some(evidence.as_path()),
                    evidence_images: &images,
                    env: BTreeMap::new(),
                };
                let rc = attempt_cfg.roles.get(&role);
                let next_cli = candidates.get(idx + 1).copied();
                let mut tried_coordinator_ids: Vec<String> = Vec::new();
                if let Some(cred_provider) = lease_credentials.as_deref() {
                    loop {
                        let Some((instance_id, auth)) = resolve_coordinator_auth(
                            cred_provider,
                            &run_id_str,
                            account_state.as_ref(),
                            cli,
                            &mut tried_coordinator_ids,
                            &spec,
                            proxy_server.as_deref(),
                            capped,
                            false,
                        )
                        .await
                        else {
                            break;
                        };
                        failover_notes.push(format!(
                            "{ACCOUNT_EVENT_PREFIX}{cli:?}/{} active for reviewer {role:?}",
                            auth.id
                        ));
                        let (mut result, mut telemetry, quota_limited) = if auth.managed_oauth {
                            let backend = default_backend(auth.spec.policy.mode)?;
                            factory_verify::run_sandboxed_review_role_with_options(
                                &review_opts,
                                &item,
                                cli,
                                backend.as_ref(),
                                &auth.spec,
                                auth.env.clone(),
                                auth.extra_cli_args.clone(),
                                auth.managed_oauth,
                            )
                            .await?
                        } else {
                            factory_verify::run_review_role_with_optional_sandbox(
                                &review_opts,
                                &item,
                                cli,
                                Some(&auth.spec),
                                auth.env.clone(),
                            )
                            .await?
                        };
                        auth.redact_review(&mut result, &mut telemetry);
                        let session = auth.session.as_ref();
                        let (model, effort) = session
                            .map(factory_proxy::ProxySession::last_settings)
                            .unwrap_or_default();
                        telemetry.fill_settings(model.as_deref(), effort.as_deref());
                        telemetry.fill_settings(
                            rc.and_then(|c| c.model.as_deref()),
                            rc.and_then(|c| c.effort.as_deref()),
                        );
                        let model = telemetry
                            .model
                            .unwrap_or_else(|| "unknown".into());
                        let usage = session
                            .map(factory_proxy::ProxySession::usage)
                            .unwrap_or_else(|| {
                                telemetry
                                    .usage
                                    .as_ref()
                                    .map(|tokens| pricing.cli_usage(&model, tokens))
                                    .unwrap_or_default()
                            });
                        let findings = result
                            .review
                            .as_ref()
                            .map(|s| s.findings.clone())
                            .unwrap_or_default();
                        let turn = Turn {
                            turn_id: Uuid::new_v4(),
                            role: TurnRole::Reviewer(role),
                            cli,
                            account_id: Some(auth.id.clone()),
                            model,
                            effort: telemetry.effort,
                            verdict: result.review.as_ref().map(|r| r.verdict),
                            usage,
                        };
                        recorded_turns.push((turn, findings, telemetry.transcript));
                        let quota_hit = result.review.is_none()
                            && session.map_or(quota_limited, |p| {
                                p.quota_limited() || quota_limited
                            });
                        let error_detail = result.error.clone();
                        final_result = Some(result);
                        if quota_hit {
                            report_coordinator_quota_hit(
                                cred_provider,
                                &run_id_str,
                                &instance_id,
                                Some(COORDINATOR_QUOTA_COOLDOWN_SEC),
                                None,
                                error_detail.as_deref(),
                            )
                            .await;
                            failover_notes.push(format!(
                                "{ACCOUNT_EVENT_PREFIX}{cli:?}/coord:{instance_id} cooldown for {COORDINATOR_QUOTA_COOLDOWN_SEC}s (reviewer {role:?})"
                            ));
                            tried_coordinator_ids.push(instance_id);
                            continue;
                        }
                        break 'candidates;
                    }
                    let has_local_key = cli
                        .api_key_env()
                        .and_then(|k| std::env::var(k).ok())
                        .is_some_and(|v| !v.is_empty());
                    if !tried_coordinator_ids.is_empty() && !has_local_key {
                        if let Some(fallback) = next_cli {
                            failover_notes.push(format!(
                                "Reviewer {role:?} exhausted coordinator instances on {cli:?}; failing over to {fallback:?}"
                            ));
                            continue 'candidates;
                        }
                        break 'candidates;
                    }
                }
                let upstream = proxy_parent
                    .as_ref()
                    .filter(|_| cli != AgentCli::Antigravity);
                let (account_id, _account) = account_state.activate_default(cli, upstream.is_some());
                // Per-role meters forward to the run-wide proxy so concurrent requests share its cap.
                let meter = if let Some(parent) = upstream {
                    let mut cfg =
                        ProxyConfigRuntime::new((std::net::Ipv4Addr::LOCALHOST, 0).into());
                    cfg.openai_upstream = format!("http://{}/openai", parent.listen_addr);
                    cfg.anthropic_upstream = format!("http://{}/anthropic", parent.listen_addr);
                    cfg.openai_api_key = Some(parent.nonce.clone());
                    cfg.anthropic_api_key = Some(parent.nonce.clone());
                    cfg.pricing = pricing.clone();
                    Some(ProxyServer::start(cfg).await?)
                } else {
                    None
                };
                let scratch = tempfile::tempdir()?;
                let (result, mut telemetry, quota_limited) =
                    factory_verify::run_review_role_with_optional_sandbox(
                        &review_opts,
                        &item,
                        cli,
                        Some(&spec),
                        crate::builder::cli_env(cli, meter.as_ref(), scratch.path()),
                    )
                    .await?;
                let (model, effort) = meter
                    .as_ref()
                    .map(ProxyServer::last_settings)
                    .unwrap_or_default();
                telemetry.fill_settings(model.as_deref(), effort.as_deref());
                telemetry.fill_settings(
                    rc.and_then(|c| c.model.as_deref()),
                    rc.and_then(|c| c.effort.as_deref()),
                );
                let model = telemetry
                    .model
                    .unwrap_or_else(|| "unknown".into());
                let usage = meter.as_ref().map(ProxyServer::usage).unwrap_or_else(|| {
                    telemetry
                        .usage
                        .as_ref()
                        .map(|tokens| pricing.cli_usage(&model, tokens))
                        .unwrap_or_default()
                });
                if let Some(meter) = meter {
                    meter.shutdown().await;
                }
                let findings = result
                    .review
                    .as_ref()
                    .map(|s| s.findings.clone())
                    .unwrap_or_default();
                let turn = Turn {
                    turn_id: Uuid::new_v4(),
                    role: TurnRole::Reviewer(role),
                    cli,
                    account_id: Some(account_id),
                    model,
                    effort: telemetry.effort,
                    verdict: result.review.as_ref().map(|r| r.verdict),
                    usage,
                };
                recorded_turns.push((turn, findings, telemetry.transcript));
                final_result = Some(result);
                if quota_limited && let Some(fallback) = next_cli {
                    failover_notes.push(format!(
                        "Reviewer {role:?} hit quota on {cli:?}; failing over to {fallback:?}"
                    ));
                    continue;
                }
                break;
            }
            let result =
                final_result.ok_or_else(|| WorkerError::Invalid("missing review role".into()))?;
            Ok::<_, WorkerError>((result, recorded_turns, failover_notes))
        });
    }
    let mut results = vec![];
    while let Some(job) = jobs.join_next().await {
        let (r, turns, notes) = job??;
        for note in notes {
            t.event(RunPhase::Reviewing, &note)?;
        }
        for (turn, findings, transcript) in turns {
            t.record_turn_with_transcript(
                &turn,
                &findings,
                transcript.as_ref().map(|(e, s)| (*e, s.as_str())),
            )
            .await?;
        }
        results.push(r);
    }
    results.sort_by_key(|r| r.role);
    Ok(ReviewSummary {
        ok: !results.is_empty()
            && results.iter().all(|r| {
                r.review
                    .as_ref()
                    .is_some_and(|s| s.verdict == ReviewVerdict::Pass)
            }),
        results,
    })
}

pub async fn run_account_review_gate(
    opts: &ReviewGateOptions<'_>,
    config: &FactoryConfig,
    mut spec: SandboxSpec,
) -> Result<(ReviewSummary, f64)> {
    let accounts = AccountPolicy::new(config, &mut spec)?
        .ok_or_else(|| WorkerError::Invalid("no account pools configured".into()))?;
    let backend = default_backend(spec.policy.mode)?;
    let proxy = if config.proxy.enabled {
        if !config.proxy.bind.ip().is_loopback() {
            return Err(WorkerError::Invalid(
                "review proxy must bind loopback".into(),
            ));
        }
        Some(
            ProxyServer::start(ProxyConfigRuntime::from_config(
                config,
                BudgetPolicy::default(),
            ))
            .await?,
        )
    } else {
        None
    };
    let result = PooledReview {
        opts,
        accounts: &accounts,
        state: &AccountState::default(),
        spec: &spec,
        backend: backend.as_ref(),
        proxy: proxy.as_ref(),
        config,
        task: None,
    }
    .run()
    .await;
    if let Some(proxy) = proxy {
        proxy.shutdown().await;
    }
    result
}

struct PooledReview<'a> {
    opts: &'a ReviewGateOptions<'a>,
    accounts: &'a AccountPolicy,
    state: &'a AccountState,
    spec: &'a SandboxSpec,
    backend: &'a dyn SandboxBackend,
    proxy: Option<&'a ProxyServer>,
    config: &'a FactoryConfig,
    task: Option<&'a Task<'a>>,
}

impl PooledReview<'_> {
    fn event(&self, message: &str) -> Result<()> {
        if let Some(task) = self.task {
            task.account_event(RunPhase::Reviewing, message)?;
        } else {
            tracing::info!("{message}");
        }
        Ok(())
    }

    async fn run(&self) -> Result<(ReviewSummary, f64)> {
        let opts = self.opts;
        let pricing = PricingTable::from_config(&self.config.pricing);
        let capped = self
            .task
            .is_some_and(|t| t.opts.request.options.budget.max_budget_usd.is_some());
        let mut available = vec![AgentCli::Codex, AgentCli::Claude];
        if !capped && factory_sandbox::find_on_path(AgentCli::Antigravity.binary()).is_some() {
            available.push(AgentCli::Antigravity);
        }
        let mut cost = 0.;
        let mut results = Vec::new();
        for item in select_reviewers(
            opts.repo_config,
            &opts.diff.changed_files,
            opts.full,
            opts.ui,
            opts.no_ui,
        ) {
            let role = item.role;
            let role_config = opts.review_config.roles.get(&role);
            let cli = choose_reviewer_cli(
                role_config,
                opts.review_config,
                opts.override_cli,
                opts.builder_cli,
                &available,
            );
            let mut tried = BTreeSet::new();
            let mut tried_coordinator_ids: Vec<String> = Vec::new();
            let mut coordinator_exhausted = false;
            let run_id_str = self.task.map(|task| task.lease.run_id.to_string());
            let context = format!("{cli:?} reviewer {role:?}");
            loop {
                if let Some(task) = self.task
                    && !task.opts.request.options.budget.allows_turn(task.spent()?)
                {
                    return Err(WorkerError::Stopped(RunStatus::BudgetExceeded));
                }
                let mut coordinator_instance_id = None;
                let mut auth = None;
                if cli == AgentCli::Antigravity && capped {
                    return Err(WorkerError::Stopped(RunStatus::BudgetExceeded));
                }
                if !coordinator_exhausted
                    && let (Some(task), Some(run_id)) = (self.task, run_id_str.as_deref())
                    && let Some(cred_provider) = task.opts.lease_credentials.as_deref()
                {
                    if let Some((instance_id, turn_auth)) = resolve_coordinator_auth(
                        cred_provider,
                        run_id,
                        self.state,
                        cli,
                        &mut tried_coordinator_ids,
                        self.spec,
                        self.proxy,
                        capped,
                        false,
                    )
                    .await
                    {
                        self.event(&format!(
                            "{ACCOUNT_EVENT_PREFIX}{cli:?}/{} active for reviewer {role:?}",
                            turn_auth.id
                        ))?;
                        coordinator_instance_id = Some(instance_id);
                        auth = Some(turn_auth);
                    } else {
                        coordinator_exhausted = true;
                    }
                }
                if auth.is_none() && cli != AgentCli::Antigravity {
                    let Some(turn_auth) = self.accounts.prepare(
                        self.state,
                        cli,
                        &mut tried,
                        self.spec,
                        self.proxy,
                        AccountAccess {
                            capped,
                            allow_mcp: false,
                        },
                    )?
                    else {
                        let message =
                            format!("{ACCOUNT_EVENT_PREFIX}{context} has no eligible account");
                        self.event(&message)?;
                        results.push(ReviewerSummary {
                            role,
                            cli,
                            review: None,
                            error: Some(message),
                        });
                        break;
                    };
                    self.event(&format!(
                        "{ACCOUNT_EVENT_PREFIX}{cli:?}/{} active for reviewer {role:?}",
                        turn_auth.id
                    ))?;
                    auth = Some(turn_auth);
                }
                let (account_id, _default_account) =
                    self.state
                        .begin_turn(self.config, cli, self.proxy.is_some(), auth.as_ref());
                let session = auth.as_ref().and_then(|auth| auth.session.as_ref());
                let (mut result, mut telemetry, quota) = run_sandboxed_review_role_with_options(
                    opts,
                    &item,
                    cli,
                    self.backend,
                    auth.as_ref().map_or(self.spec, |auth| &auth.spec),
                    auth.as_ref()
                        .map(|auth| auth.env.clone())
                        .unwrap_or_default(),
                    auth.as_ref()
                        .map(|auth| auth.extra_cli_args.clone())
                        .unwrap_or_default(),
                    auth.as_ref().is_some_and(|auth| auth.managed_oauth),
                )
                .await?;
                if let Some(auth) = auth.as_ref() {
                    auth.redact_review(&mut result, &mut telemetry);
                }
                let (model, effort) = session.map(|p| p.last_settings()).unwrap_or_default();
                telemetry.fill_settings(model.as_deref(), effort.as_deref());
                telemetry.fill_settings(
                    role_config.and_then(|c| c.model.as_deref()),
                    role_config.and_then(|c| c.effort.as_deref()),
                );
                let model = telemetry.model.unwrap_or_else(|| "unknown".into());
                let usage = session.map(|p| p.usage()).unwrap_or_else(|| {
                    telemetry
                        .usage
                        .as_ref()
                        .map(|tokens| pricing.cli_usage(&model, tokens))
                        .unwrap_or_default()
                });
                cost += usage.cost_usd;
                if let Some(task) = self.task {
                    let turn = Turn {
                        turn_id: Uuid::new_v4(),
                        role: TurnRole::Reviewer(role),
                        cli,
                        account_id: Some(account_id),
                        model,
                        effort: telemetry.effort,
                        verdict: result.review.as_ref().map(|review| review.verdict),
                        usage,
                    };
                    let findings = result
                        .review
                        .as_ref()
                        .map(|review| review.findings.as_slice())
                        .unwrap_or_default();
                    task.record_turn_with_transcript(
                        &turn,
                        findings,
                        telemetry.transcript.as_ref().map(|(e, s)| (*e, s.as_str())),
                    )
                    .await?;
                }
                if auth.is_none() && quota {
                    self.state.note_default_quota(cli, false);
                }
                let quota_hit =
                    session.map_or(quota, |p| result.review.is_none() && p.quota_limited());
                if quota_hit
                    && let (Some(task), Some(run_id), Some(instance_id)) =
                        (self.task, run_id_str.as_deref(), coordinator_instance_id)
                    && let Some(cred_provider) = task.opts.lease_credentials.as_deref()
                {
                    report_coordinator_quota_hit(
                        cred_provider,
                        run_id,
                        &instance_id,
                        Some(COORDINATOR_QUOTA_COOLDOWN_SEC),
                        None,
                        result.error.as_deref(),
                    )
                    .await;
                    self.event(&format!(
                        "{ACCOUNT_EVENT_PREFIX}{cli:?}/coord:{instance_id} cooldown for {COORDINATOR_QUOTA_COOLDOWN_SEC}s (reviewer {role:?})"
                    ))?;
                    tried_coordinator_ids.push(instance_id);
                    continue;
                }
                if let Some(auth) = auth.as_ref()
                    && quota_hit
                {
                    let seconds = self.accounts.cooldown(auth);
                    self.event(&format!("{ACCOUNT_EVENT_PREFIX}{cli:?}/{} cooldown for {seconds}s (reviewer {role:?})", auth.id))?;
                    continue;
                }
                results.push(result);
                break;
            }
        }
        let ok = !results.is_empty()
            && results.iter().all(|result| {
                result
                    .review
                    .as_ref()
                    .is_some_and(|r| r.verdict == ReviewVerdict::Pass)
            });
        Ok((ReviewSummary { ok, results }, cost))
    }
}

#[cfg(all(test, unix))]
pub(crate) async fn exercise_account_failover(
    opts: RunTaskOptions,
    store: &WorkerStore,
) -> Result<Vec<String>> {
    use std::{
        os::unix::process::ExitStatusExt,
        process::{ExitStatus, Output},
    };

    struct FixtureBackend(PathBuf);

    impl SandboxBackend for FixtureBackend {
        fn platform(&self) -> SandboxPlatform {
            SandboxPlatform::MacOsSeatbelt
        }

        fn run<'a>(
            &'a self,
            spec: &'a SandboxSpec,
            command: SandboxedCommand,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = std::result::Result<Output, SandboxError>> + Send + 'a>,
        > {
            Box::pin(async move {
                let env = &command.env;
                assert!(!env.contains_key("OPENAI_API_KEY_FIXTURE"));
                assert!(!env.contains_key("ANTHROPIC_API_KEY"));
                let (profile, code, output) = if command.program == Path::new("codex") {
                    if let Some(nonce) = env.get("OPENAI_API_KEY") {
                        assert_eq!(nonce, &env["FACTORY_PROXY_NONCE"]);
                        assert!(matches!(spec.policy.network, SandboxNetwork::ProxyOnly(_)));
                        for file in ["auth.json", ".credentials.json"] {
                            assert!(
                                spec.policy
                                    .deny_read
                                    .contains(&Path::new(&env["CODEX_HOME"]).join(file))
                            );
                        }
                        (None, 0, "done")
                    } else {
                        assert_eq!(Path::new(&env["CODEX_HOME"]), self.0.join("pro"));
                        (
                            Some("pro"),
                            1,
                            r#"{"type":"turn.failed","error":{"code":"usage_limit_reached"}}"#,
                        )
                    }
                } else {
                    assert!(spec.policy.deny_write.contains(&spec.worktree));
                    match Path::new(&env["CLAUDE_CONFIG_DIR"])
                        .file_name()
                        .and_then(|name| name.to_str())
                    {
                        Some("first") => (
                            Some("first"),
                            0,
                            r#"{"type":"result","is_error":true,"result":"You've hit your limit"}"#,
                        ),
                        Some("second") => (
                            Some("second"),
                            0,
                            r#"{"verdict":"PASS","summary":"ok","findings":[]}"#,
                        ),
                        other => panic!("unexpected fixture account {other:?}"),
                    }
                };
                for account in ["pro", "first", "second"] {
                    let path = self.0.join(account);
                    let selected = Some(account) == profile;
                    assert_eq!(spec.policy.readable.contains(&path), selected);
                    assert_eq!(
                        spec.policy.deny_write.contains(&path),
                        selected && cfg!(target_os = "macos")
                    );
                    assert_eq!(spec.policy.deny_read.contains(&path), !selected);
                    let credential = path.join(if account == "pro" {
                        "auth.json"
                    } else {
                        ".credentials.json"
                    });
                    let writable = spec.policy.writable.iter().filter(|p| p.starts_with(&path));
                    assert!(writable.eq(selected.then_some(&credential)));
                    if selected {
                        let mounts = factory_sandbox::bwrap_args(spec, &command)?;
                        for (flag, source) in [("--ro-bind", path), ("--bind", credential)] {
                            assert!(mounts.windows(3).any(|args| {
                                args[0] == flag
                                    && args[1] == source.as_os_str()
                                    && args[2] == source.as_os_str()
                            }));
                        }
                    }
                }
                Ok(Output {
                    status: ExitStatus::from_raw(code << 8),
                    stdout: output.as_bytes().to_vec(),
                    stderr: Vec::new(),
                })
            })
        }
    }

    let repo = lookup(&opts)?;
    let run = &opts.request;
    let worktree = repo.path.canonicalize()?;
    let mut spec = SandboxSpec {
        policy: build_default_policy(
            &worktree,
            &[],
            Some(&opts.factory_root),
            None,
            &[],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        ),
        worktree: worktree.clone(),
    };
    let accounts = AccountPolicy::new(&opts.config, &mut spec)?;
    let dir = &opts.factory_root;
    let profiles = dir.join("../profiles").canonicalize()?;
    store.register_local_worker(&crate::remote::registration(&opts.worker_id, &opts.config))?;
    let lease = store.start_local_attempt(run, &opts.worker_id, 60, false)?;
    let meta = WorktreeMeta {
        run_id: run.run_id,
        repo_name: run.repo.clone(),
        repo_dir: worktree.clone(),
        worktree_dir: worktree.clone(),
        branch: git(&worktree, &["branch", "--show-current"])?,
        base_sha: git(&worktree, &["rev-parse", "HEAD"])?,
        meta_path: dir.join("fixture-meta"),
    };
    let task = Task {
        opts: &opts,
        store,
        lease: &lease,
        dir,
        repo,
        meta,
        remote: None,
        backend: BuildBackend {
            inner: Box::new(FixtureBackend(profiles)),
            env: BTreeMap::new(),
        },
        spec,
        accounts,
        proxy: Some(Arc::new(
            ProxyServer::start(ProxyConfigRuntime::new(opts.config.proxy.bind)).await?,
        )),
        routing: opts.builder_routing(|_| true),
        rpc_launcher: None,
    };
    assert_eq!(
        task.turn(RunPhase::Building, "fixture".into()).await?,
        "done"
    );
    let diff = collect_diff_context(&worktree, Some("HEAD"), "main", "origin")?;
    assert!(reviewers(&task, &diff).await?.ok);
    let turns = store.turns(run.run_id)?;
    assert_eq!(
        turns
            .iter()
            .map(|turn| turn.account_id.as_deref())
            .collect::<Vec<_>>(),
        ["pool:pro", "pool:host", "pool:first", "pool:second"].map(Some)
    );
    Ok(store
        .events(run.run_id)?
        .into_iter()
        .filter_map(|event| {
            event
                .message
                .starts_with(ACCOUNT_EVENT_PREFIX)
                .then_some(event.message)
        })
        .collect())
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn coordinator_proxy_builder_and_reviewer_rotate_on_quota_and_fallback_when_none() {
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode, header},
        response::{IntoResponse, Response},
        routing::post,
    };
    use std::{
        os::unix::process::ExitStatusExt,
        pin::Pin,
        process::{ExitStatus, Output},
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    #[derive(Default)]
    struct RelayLog {
        openai_auths: Mutex<Vec<Option<String>>>,
        anthropic_keys: Mutex<Vec<Option<String>>>,
        fallback_auths: Mutex<Vec<Option<String>>>,
    }

    async fn relay_openai(State(log): State<Arc<RelayLog>>, headers: HeaderMap) -> Response {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        log.openai_auths.lock().unwrap().push(auth.clone());
        match auth.as_deref() {
            Some("Bearer fpl_codex_1") => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": {"type": "rate_limit_error", "message": "quota exceeded"}
                })),
            )
                .into_response(),
            Some("Bearer fpl_codex_2") => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "id": "resp_coord_2",
                    "model": "gpt-coord-2",
                    "usage": {"input_tokens": 10, "output_tokens": 5}
                })),
            )
                .into_response(),
            _ => StatusCode::UNAUTHORIZED.into_response(),
        }
    }

    async fn relay_anthropic(State(log): State<Arc<RelayLog>>, headers: HeaderMap) -> Response {
        let key = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        log.anthropic_keys.lock().unwrap().push(key.clone());
        match key.as_deref() {
            Some("fpl_claude_1") => (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": {"type": "rate_limit_error", "message": "claude quota exceeded"}
                })),
            )
                .into_response(),
            Some("fpl_claude_2") => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "id": "msg_coord_2",
                    "model": "claude-coord-2",
                    "usage": {"input_tokens": 12, "output_tokens": 4}
                })),
            )
                .into_response(),
            _ => StatusCode::UNAUTHORIZED.into_response(),
        }
    }

    async fn fallback_openai(State(log): State<Arc<RelayLog>>, headers: HeaderMap) -> Response {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        log.fallback_auths.lock().unwrap().push(auth.clone());
        match auth.as_deref() {
            Some("Bearer host-fallback-key") => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "id": "resp_fallback",
                    "model": "gpt-fallback",
                    "usage": {"input_tokens": 6, "output_tokens": 3}
                })),
            )
                .into_response(),
            _ => StatusCode::UNAUTHORIZED.into_response(),
        }
    }

    let relay_log = Arc::new(RelayLog::default());
    let app = Router::new()
        .route(
            "/api/v1/worker/proxy/openai/v1/responses",
            post(relay_openai),
        )
        .route(
            "/api/v1/worker/proxy/anthropic/v1/messages",
            post(relay_anthropic),
        )
        .route("/fallback/v1/responses", post(fallback_openai))
        .with_state(relay_log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = listener.local_addr().unwrap();
    let relay_server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let coordinator_base = format!("http://{relay_addr}");

    struct RecordedQuotaHit {
        instance_id: String,
        cooldown_sec: Option<u64>,
    }

    struct MockCoordCreds {
        base_url: String,
        return_none: AtomicBool,
        requests: Mutex<Vec<(String, AgentCli, Vec<String>)>>,
        quota_hits: Mutex<Vec<RecordedQuotaHit>>,
    }

    impl LeaseCredentialProvider for MockCoordCreds {
        fn request_lease_credentials<'a>(
            &'a self,
            run_id: &'a str,
            provider: AgentCli,
            tried_instance_ids: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Option<LeaseCredentialGrant>>> + Send + 'a>>
        {
            let run_id = run_id.to_owned();
            let tried = tried_instance_ids.to_vec();
            Box::pin(async move {
                self.requests
                    .lock()
                    .unwrap()
                    .push((run_id, provider, tried.clone()));
                if self.return_none.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let candidates: &[(&str, &str, &str)] = match provider {
                    AgentCli::Codex => &[
                        (
                            "coord-codex-1",
                            "/api/v1/worker/proxy/openai",
                            "fpl_codex_1",
                        ),
                        (
                            "coord-codex-2",
                            "/api/v1/worker/proxy/openai",
                            "fpl_codex_2",
                        ),
                    ],
                    AgentCli::Claude => &[
                        (
                            "coord-claude-1",
                            "/api/v1/worker/proxy/anthropic",
                            "fpl_claude_1",
                        ),
                        (
                            "coord-claude-2",
                            "/api/v1/worker/proxy/anthropic",
                            "fpl_claude_2",
                        ),
                    ],
                    AgentCli::Antigravity => &[],
                };
                for &(id, path, tok) in candidates {
                    if !tried.iter().any(|t| t == id) {
                        return Ok(Some(LeaseCredentialGrant::CoordinatorProxy {
                            instance_id: id.into(),
                            provider,
                            relay_path: path.into(),
                            lease_token: tok.into(),
                            expires_at: 2_000_000_000,
                        }));
                    }
                }
                Ok(None)
            })
        }

        fn report_quota_hit<'a>(
            &'a self,
            _run_id: &'a str,
            instance_id: &'a str,
            cooldown_sec: Option<u64>,
            _resets_at: Option<i64>,
            _reason: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            let entry = RecordedQuotaHit {
                instance_id: instance_id.to_owned(),
                cooldown_sec,
            };
            Box::pin(async move {
                self.quota_hits.lock().unwrap().push(entry);
                Ok(())
            })
        }

        fn coordinator_base_url(&self) -> &str {
            &self.base_url
        }
    }

    struct ProxyCallingBackend {
        client: reqwest::Client,
    }

    impl SandboxBackend for ProxyCallingBackend {
        fn platform(&self) -> SandboxPlatform {
            SandboxPlatform::MacOsSeatbelt
        }

        fn run<'a>(
            &'a self,
            spec: &'a SandboxSpec,
            cmd: SandboxedCommand,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<Output, SandboxError>> + Send + 'a>>
        {
            Box::pin(async move {
                assert_eq!(spec.policy.mode, SandboxMode::Strict);
                assert!(matches!(spec.policy.network, SandboxNetwork::ProxyOnly(_)));
                let nonce = cmd.env.get("FACTORY_PROXY_NONCE").cloned().unwrap();
                assert!(nonce.starts_with("fpx_"));
                for leaked in [
                    "fpl_codex_1",
                    "fpl_codex_2",
                    "fpl_claude_1",
                    "fpl_claude_2",
                    "host-fallback-key",
                ] {
                    assert!(
                        cmd.env.values().all(|v| !v.contains(leaked)),
                        "lease or host secret leaked into sandbox env: {leaked}"
                    );
                }
                if cmd.program == Path::new("codex") {
                    assert!(cmd.env.contains_key("FACTORY_MCP_URL"));
                    let base = &cmd.env["OPENAI_BASE_URL"];
                    assert!(base.starts_with("http://127.0.0.1:") && base.ends_with("/openai/v1"));
                    assert_eq!(cmd.env["OPENAI_API_KEY"], nonce);
                    let resp = self
                        .client
                        .post(format!("{base}/responses"))
                        .bearer_auth(&nonce)
                        .json(&serde_json::json!({"model": "gpt-5", "input": "hi"}))
                        .send()
                        .await
                        .unwrap();
                    if resp.status() == StatusCode::TOO_MANY_REQUESTS {
                        return Ok(Output {
                            status: ExitStatus::from_raw(1 << 8),
                            stdout: Vec::new(),
                            stderr: b"rate limit exceeded".to_vec(),
                        });
                    }
                    assert_eq!(resp.status(), StatusCode::OK);
                    Ok(Output {
                        status: ExitStatus::from_raw(0),
                        stdout: b"patched".to_vec(),
                        stderr: Vec::new(),
                    })
                } else {
                    assert_eq!(cmd.program, Path::new("claude"));
                    assert!(
                        !cmd.env.contains_key("FACTORY_MCP_URL"),
                        "reviewer sessions must have allow_mcp = false"
                    );
                    assert!(
                        cmd.args
                            .windows(2)
                            .any(|w| w[0] == "--setting-sources" && w[1] == "user"),
                        "claude reviewer must pass --setting-sources user"
                    );
                    let base = &cmd.env["ANTHROPIC_BASE_URL"];
                    assert!(base.starts_with("http://127.0.0.1:") && base.ends_with("/anthropic"));
                    assert_eq!(cmd.env["ANTHROPIC_API_KEY"], nonce);
                    let resp = self
                        .client
                        .post(format!("{base}/v1/messages"))
                        .header("x-api-key", &nonce)
                        .json(&serde_json::json!({"model": "claude-sonnet-4-5", "messages": []}))
                        .send()
                        .await
                        .unwrap();
                    if resp.status() == StatusCode::TOO_MANY_REQUESTS {
                        return Ok(Output {
                            status: ExitStatus::from_raw(1 << 8),
                            stdout: Vec::new(),
                            stderr: b"rate limit exceeded".to_vec(),
                        });
                    }
                    assert_eq!(resp.status(), StatusCode::OK);
                    Ok(Output {
                        status: ExitStatus::from_raw(0),
                        stdout: br#"{"verdict":"PASS","summary":"looks good","findings":[]}"#
                            .to_vec(),
                        stderr: Vec::new(),
                    })
                }
            })
        }
    }

    let root = tempfile::tempdir().unwrap();
    let repo_dir = root.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-qb", "main"]).unwrap();
    git(&repo_dir, &["config", "user.name", "fixture"]).unwrap();
    git(&repo_dir, &["config", "user.email", "fixture@example.com"]).unwrap();
    fs::write(repo_dir.join("file.txt"), "base\n").unwrap();
    git(&repo_dir, &["add", "-A"]).unwrap();
    git(&repo_dir, &["commit", "-qm", "init"]).unwrap();

    let mut cfg = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let rc = cfg.repos.get_mut("factory").unwrap();
    rc.path = repo_dir.clone();
    rc.remote_pattern = None;
    cfg.proxy.enabled = true;
    cfg.proxy.bind = ([127, 0, 0, 1], 0).into();
    cfg.review
        .roles
        .retain(|role, _| *role == ReviewRole::Change);

    let store = factory_store::SqliteStore::open(root.path().join("state.db")).unwrap();
    let run = NewRun::new(
        "factory",
        "test coordinator credentials",
        BlueprintKind::Feature,
        RiskTier::T0,
        AgentCli::Codex,
    );
    let mock_creds = Arc::new(MockCoordCreds {
        base_url: coordinator_base.clone(),
        return_none: AtomicBool::new(false),
        requests: Mutex::default(),
        quota_hits: Mutex::default(),
    });
    let mut opts = RunTaskOptions::new(root.path().to_owned(), Arc::new(cfg), run.clone());
    opts.lease_credentials = Some(mock_creds.clone());

    let worktree = repo_dir.canonicalize().unwrap();
    let spec = SandboxSpec {
        policy: build_default_policy(
            &worktree,
            &[],
            Some(root.path()),
            None,
            &[],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        ),
        worktree: worktree.clone(),
    };
    store
        .register_local_worker(&crate::remote::registration(&opts.worker_id, &opts.config))
        .unwrap();
    let lease = store
        .start_local_attempt(&run, &opts.worker_id, 60, false)
        .unwrap();
    let meta = WorktreeMeta {
        run_id: run.run_id,
        repo_name: run.repo.clone(),
        repo_dir: worktree.clone(),
        worktree_dir: worktree.clone(),
        branch: git(&worktree, &["branch", "--show-current"]).unwrap(),
        base_sha: git(&worktree, &["rev-parse", "HEAD"]).unwrap(),
        meta_path: root.path().join("fixture-meta"),
    };
    let mut proxy_cfg = ProxyConfigRuntime::new(([127, 0, 0, 1], 0).into());
    proxy_cfg.openai_upstream = format!("{coordinator_base}/fallback");
    proxy_cfg.openai_api_key = Some("host-fallback-key".into());
    let proxy = Arc::new(ProxyServer::start(proxy_cfg).await.unwrap());
    let repo_cfg = lookup(&opts).unwrap();
    let task = Task {
        opts: &opts,
        store: &store,
        lease: &lease,
        dir: root.path(),
        repo: repo_cfg,
        meta,
        remote: None,
        backend: BuildBackend {
            inner: Box::new(ProxyCallingBackend {
                client: reqwest::Client::new(),
            }),
            env: BTreeMap::new(),
        },
        spec: spec.clone(),
        accounts: None,
        proxy: Some(proxy.clone()),
        routing: opts.builder_routing(|_| true),
        rpc_launcher: None,
    };

    // 1. Builder turn rotates from coord-codex-1 (429) -> coord-codex-2 (200)
    assert_eq!(
        task.turn(RunPhase::Building, "fix bug".into())
            .await
            .unwrap(),
        "patched"
    );
    {
        let auths = relay_log.openai_auths.lock().unwrap();
        assert_eq!(
            *auths,
            vec![
                Some("Bearer fpl_codex_1".into()),
                Some("Bearer fpl_codex_2".into()),
            ]
        );
        let reqs = mock_creds.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].1, AgentCli::Codex);
        assert!(reqs[0].2.is_empty());
        assert_eq!(reqs[1].2, vec!["coord-codex-1"]);
        let hits = mock_creds.quota_hits.lock().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].instance_id, "coord-codex-1");
        assert_eq!(hits[0].cooldown_sec, Some(COORDINATOR_QUOTA_COOLDOWN_SEC));
    }
    let turns = store.turns(run.run_id).unwrap();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].account_id.as_deref(), Some("coord:coord-codex-1"));
    assert_eq!(turns[1].account_id.as_deref(), Some("coord:coord-codex-2"));
    assert_eq!(turns[1].model, "gpt-coord-2");
    assert_eq!(turns[1].usage.input_tokens, 10);
    assert_eq!(turns[1].usage.output_tokens, 5);

    // 2. Fallback to local proxy env when Coordinator returns None
    mock_creds.return_none.store(true, Ordering::Relaxed);
    assert_eq!(
        task.turn(RunPhase::Building, "fallback turn".into())
            .await
            .unwrap(),
        "patched"
    );
    assert_eq!(
        *relay_log.fallback_auths.lock().unwrap(),
        vec![Some("Bearer host-fallback-key".into())]
    );

    // 3. Reviewer uses CoordinatorProxy with allow_mcp = false & rotates on quota hit
    mock_creds.return_none.store(false, Ordering::Relaxed);
    let diff = collect_diff_context(&worktree, Some("HEAD"), "main", "origin").unwrap();
    let review_opts = ReviewGateOptions {
        worktree_dir: &worktree,
        repo_config: repo_cfg,
        review_config: &opts.config.review,
        diff: &diff,
        builder_cli: Some(AgentCli::Codex),
        override_cli: Some(AgentCli::Claude),
        full: false,
        ui: false,
        no_ui: false,
        evidence_root: None,
        evidence_images: &[],
        env: BTreeMap::new(),
    };
    let empty_policy = AccountPolicy::empty_for_test();
    let (summary, _cost) = PooledReview {
        opts: &review_opts,
        accounts: &empty_policy,
        state: &opts.account_state,
        spec: &spec,
        backend: task.backend.inner.as_ref(),
        proxy: task.proxy.as_deref(),
        config: &opts.config,
        task: Some(&task),
    }
    .run()
    .await
    .unwrap();
    assert!(summary.ok);
    assert_eq!(
        *relay_log.anthropic_keys.lock().unwrap(),
        vec![Some("fpl_claude_1".into()), Some("fpl_claude_2".into())]
    );
    let turns = store.turns(run.run_id).unwrap();
    assert_eq!(turns[2].account_id.as_deref(), Some("default"));
    assert_eq!(turns[3].account_id.as_deref(), Some("coord:coord-claude-1"));
    assert_eq!(turns[4].account_id.as_deref(), Some("coord:coord-claude-2"));
    {
        let hits = mock_creds.quota_hits.lock().unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].instance_id, "coord-claude-1");
        assert_eq!(hits[1].cooldown_sec, Some(COORDINATOR_QUOTA_COOLDOWN_SEC));
    }

    drop(task);
    if let Ok(proxy) = Arc::try_unwrap(proxy) {
        proxy.shutdown().await;
    }
    relay_server.abort();
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn managed_oauth_builder_rotates_on_quota_hit_without_local_proxy() {
    use std::{
        os::unix::process::ExitStatusExt,
        pin::Pin,
        process::{ExitStatus, Output},
        sync::Mutex,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };

    struct MockManagedCreds {
        requests: Mutex<Vec<(AgentCli, Vec<String>)>>,
        quota_hits: Mutex<Vec<(String, Option<u64>)>>,
    }

    impl LeaseCredentialProvider for MockManagedCreds {
        fn request_lease_credentials<'a>(
            &'a self,
            _run_id: &'a str,
            provider: AgentCli,
            tried_instance_ids: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Option<LeaseCredentialGrant>>> + Send + 'a>>
        {
            let tried = tried_instance_ids.to_vec();
            Box::pin(async move {
                self.requests
                    .lock()
                    .unwrap()
                    .push((provider, tried.clone()));
                let candidates: &[(&str, &str)] = match provider {
                    AgentCli::Codex => &[
                        ("managed-codex-1", "oauth-test-access-1001"),
                        ("managed-codex-2", "oauth-test-access-1002"),
                    ],
                    AgentCli::Antigravity => &[
                        ("managed-agy-1", "oauth-test-access-2001"),
                        ("managed-agy-2", "oauth-test-access-2002"),
                    ],
                    AgentCli::Claude => &[],
                };
                for &(id, tok) in candidates {
                    if !tried.iter().any(|t| t == id) {
                        return Ok(Some(LeaseCredentialGrant::ManagedAccessToken {
                            instance_id: id.into(),
                            provider,
                            access_token: tok.into(),
                            id_token: None,
                            account_id: None,
                            email: Some("dev@example.com".into()),
                            token_mode: None,
                            expires_at: 1_800_000_000,
                        }));
                    }
                }
                Ok(None)
            })
        }

        fn report_quota_hit<'a>(
            &'a self,
            _run_id: &'a str,
            instance_id: &'a str,
            cooldown_sec: Option<u64>,
            _resets_at: Option<i64>,
            _reason: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            let id = instance_id.to_owned();
            Box::pin(async move {
                self.quota_hits.lock().unwrap().push((id, cooldown_sec));
                Ok(())
            })
        }

        fn coordinator_base_url(&self) -> &str {
            "http://127.0.0.1:4100"
        }
    }

    struct ManagedBackend {
        seen_tokens: Arc<Mutex<Vec<String>>>,
    }

    impl SandboxBackend for ManagedBackend {
        fn platform(&self) -> SandboxPlatform {
            SandboxPlatform::MacOsSeatbelt
        }

        fn run<'a>(
            &'a self,
            spec: &'a SandboxSpec,
            cmd: SandboxedCommand,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<Output, SandboxError>> + Send + 'a>>
        {
            Box::pin(async move {
                assert_eq!(spec.policy.mode, SandboxMode::Strict);
                assert!(matches!(spec.policy.network, SandboxNetwork::AllowOutbound));
                if cmd.program == Path::new("codex") {
                    let provider_arg = cmd
                        .args
                        .iter()
                        .find(|a| a.starts_with("model_providers.openai_token_sharing="))
                        .unwrap();
                    let parsed: toml::Value = toml::from_str(provider_arg).unwrap();
                    let auth_args =
                        parsed["model_providers"]["openai_token_sharing"]["auth"]["args"]
                            .as_array()
                            .unwrap();
                    let socket_path = auth_args[1].as_str().unwrap();
                    let nonce = auth_args[2].as_str().unwrap();
                    let mut stream = UnixStream::connect(socket_path).await.unwrap();
                    let req = format!("{}\n", serde_json::json!({ "nonce": nonce }));
                    stream.write_all(req.as_bytes()).await.unwrap();
                    stream.flush().await.unwrap();
                    let mut resp = String::new();
                    stream.read_to_string(&mut resp).await.unwrap();
                    let json: serde_json::Value = serde_json::from_str(resp.trim_end()).unwrap();
                    let tok = json["token"].as_str().unwrap().to_owned();
                    self.seen_tokens.lock().unwrap().push(tok.clone());
                    if tok == "oauth-test-access-1001" {
                        return Ok(Output {
                            status: ExitStatus::from_raw(1 << 8),
                            stdout:
                                br#"{"type":"turn.failed","error":{"code":"usage_limit_reached"}}"#
                                    .to_vec(),
                            stderr: Vec::new(),
                        });
                    }
                    Ok(Output {
                        status: ExitStatus::from_raw(0),
                        stdout: b"codex-managed-ok".to_vec(),
                        stderr: Vec::new(),
                    })
                } else {
                    assert_eq!(cmd.program, Path::new("agy"));
                    let gemini_home = PathBuf::from(cmd.env.get("GEMINI_HOME").unwrap());
                    let token_file = gemini_home
                        .join("antigravity-acp")
                        .join("antigravity-oauth-token");
                    let raw = fs::read_to_string(&token_file).unwrap();
                    let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
                    let tok = json["token"]["access_token"].as_str().unwrap().to_owned();
                    self.seen_tokens.lock().unwrap().push(tok.clone());
                    if tok == "oauth-test-access-2001" {
                        return Ok(Output {
                            status: ExitStatus::from_raw(1 << 8),
                            stdout: r#"{"status":"ERROR","response":"","error":"quota exceeded"}"#
                                .as_bytes()
                                .to_vec(),
                            stderr: b"quota exceeded".to_vec(),
                        });
                    }
                    Ok(Output {
                        status: ExitStatus::from_raw(0),
                        stdout: br#"{"status":"SUCCESS","response":"agy-managed-ok","usage":{"input_tokens":8,"output_tokens":4,"thinking_tokens":0,"cache_read_tokens":0,"total_tokens":12}}"#
                            .to_vec(),
                        stderr: Vec::new(),
                    })
                }
            })
        }
    }

    let root = tempfile::tempdir().unwrap();
    let repo_dir = root.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-qb", "main"]).unwrap();
    git(&repo_dir, &["config", "user.name", "fixture"]).unwrap();
    git(&repo_dir, &["config", "user.email", "fixture@example.com"]).unwrap();
    fs::write(repo_dir.join("file.txt"), "base\n").unwrap();
    git(&repo_dir, &["add", "-A"]).unwrap();
    git(&repo_dir, &["commit", "-qm", "init"]).unwrap();

    let mut cfg = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let rc = cfg.repos.get_mut("factory").unwrap();
    rc.path = repo_dir.clone();
    rc.remote_pattern = None;
    cfg.proxy.enabled = false;
    let cfg = Arc::new(cfg);

    let store = factory_store::SqliteStore::open(root.path().join("state.db")).unwrap();
    let worktree = repo_dir.canonicalize().unwrap();
    let spec = SandboxSpec {
        policy: build_default_policy(
            &worktree,
            &[],
            Some(root.path()),
            None,
            &[],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        ),
        worktree: worktree.clone(),
    };
    let creds = Arc::new(MockManagedCreds {
        requests: Mutex::default(),
        quota_hits: Mutex::default(),
    });
    let seen_tokens = Arc::new(Mutex::new(Vec::new()));

    for (cli, expected_msg) in [
        (AgentCli::Codex, "codex-managed-ok"),
        (AgentCli::Antigravity, "agy-managed-ok"),
    ] {
        let run = NewRun::new(
            "factory",
            "test managed oauth rotation",
            BlueprintKind::Feature,
            RiskTier::T0,
            cli,
        );
        let mut opts = RunTaskOptions::new(root.path().to_owned(), cfg.clone(), run.clone());
        opts.lease_credentials = Some(creds.clone());
        store
            .register_local_worker(&crate::remote::registration(&opts.worker_id, &opts.config))
            .unwrap();
        let lease = store
            .start_local_attempt(&run, &opts.worker_id, 60, false)
            .unwrap();
        let meta = WorktreeMeta {
            run_id: run.run_id,
            repo_name: run.repo.clone(),
            repo_dir: worktree.clone(),
            worktree_dir: worktree.clone(),
            branch: git(&worktree, &["branch", "--show-current"]).unwrap(),
            base_sha: git(&worktree, &["rev-parse", "HEAD"]).unwrap(),
            meta_path: root.path().join("fixture-meta"),
        };
        let repo_cfg = lookup(&opts).unwrap();
        let task = Task {
            opts: &opts,
            store: &store,
            lease: &lease,
            dir: root.path(),
            repo: repo_cfg,
            meta,
            remote: None,
            backend: BuildBackend {
                inner: Box::new(ManagedBackend {
                    seen_tokens: seen_tokens.clone(),
                }),
                env: BTreeMap::new(),
            },
            spec: spec.clone(),
            accounts: None,
            proxy: None,
            routing: opts.builder_routing(|_| true),
            rpc_launcher: None,
        };
        assert_eq!(
            task.turn(RunPhase::Building, "apply change".into())
                .await
                .unwrap(),
            expected_msg
        );
        let turns = store.turns(run.run_id).unwrap();
        assert_eq!(turns.len(), 2);
        for (index, turn) in turns.iter().enumerate() {
            assert_eq!(
                turn.account_id,
                Some(format!("coord:managed-{}-{}", cli.binary(), index + 1))
            );
        }
    }

    assert_eq!(
        *seen_tokens.lock().unwrap(),
        vec![
            "oauth-test-access-1001",
            "oauth-test-access-1002",
            "oauth-test-access-2001",
            "oauth-test-access-2002",
        ]
    );
    assert_eq!(
        *creds.quota_hits.lock().unwrap(),
        vec![
            (
                "managed-codex-1".to_owned(),
                Some(COORDINATOR_QUOTA_COOLDOWN_SEC),
            ),
            (
                "managed-agy-1".to_owned(),
                Some(COORDINATOR_QUOTA_COOLDOWN_SEC),
            ),
        ]
    );
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn coordinator_quota_exhaustion_reports_resets_at_and_defers_run() {
    use factory_sandbox::{SandboxedChild, spawn_sandboxed_process};
    use std::{
        os::unix::fs::PermissionsExt,
        pin::Pin,
        process::Output,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedHit {
        instance_id: String,
        cooldown_sec: Option<u64>,
        resets_at: Option<i64>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedDefer {
        run_id: String,
        lease_token: Uuid,
        retry_after: i64,
        reason: Option<String>,
    }

    struct QuotaDeferCreds {
        instances: Vec<(&'static str, &'static str)>,
        fail_defer: AtomicBool,
        quota_hits: Mutex<Vec<RecordedHit>>,
        defers: Mutex<Vec<RecordedDefer>>,
    }

    impl LeaseCredentialProvider for QuotaDeferCreds {
        fn request_lease_credentials<'a>(
            &'a self,
            _run_id: &'a str,
            provider: AgentCli,
            tried_instance_ids: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Option<LeaseCredentialGrant>>> + Send + 'a>>
        {
            let tried = tried_instance_ids.to_vec();
            let next = self
                .instances
                .iter()
                .find(|(id, _)| !tried.iter().any(|t| t == *id))
                .copied();
            Box::pin(async move {
                Ok(
                    next.map(|(id, tok)| LeaseCredentialGrant::ManagedAccessToken {
                        instance_id: id.into(),
                        provider,
                        access_token: tok.into(),
                        id_token: None,
                        account_id: None,
                        email: Some("dev@example.com".into()),
                        token_mode: None,
                        expires_at: 2_000_000_000,
                    }),
                )
            })
        }

        fn report_quota_hit<'a>(
            &'a self,
            _run_id: &'a str,
            instance_id: &'a str,
            cooldown_sec: Option<u64>,
            resets_at: Option<i64>,
            _reason: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            let entry = RecordedHit {
                instance_id: instance_id.to_owned(),
                cooldown_sec,
                resets_at,
            };
            Box::pin(async move {
                self.quota_hits.lock().unwrap().push(entry);
                Ok(())
            })
        }

        fn defer_run_for_quota<'a>(
            &'a self,
            run_id: &'a str,
            lease_token: Uuid,
            retry_after: i64,
            reason: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            let fail = self.fail_defer.load(Ordering::Relaxed);
            let entry = RecordedDefer {
                run_id: run_id.to_owned(),
                lease_token,
                retry_after,
                reason: reason.map(str::to_owned),
            };
            Box::pin(async move {
                self.defers.lock().unwrap().push(entry);
                if fail {
                    Err(WorkerError::Invalid("404 not found".into()))
                } else {
                    Ok(())
                }
            })
        }

        fn coordinator_base_url(&self) -> &str {
            "http://127.0.0.1:4100"
        }
    }

    struct SequenceRpcLauncher {
        scripts: Vec<PathBuf>,
        idx: AtomicUsize,
    }

    impl RpcProcessLauncher for SequenceRpcLauncher {
        fn spawn(
            &self,
            spec: &SandboxSpec,
            command: &SandboxedCommand,
        ) -> std::result::Result<SandboxedChild, SandboxError> {
            let i = self.idx.fetch_add(1, Ordering::SeqCst);
            let script = &self.scripts[i.min(self.scripts.len() - 1)];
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
                args: vec![script.to_string_lossy().into_owned()],
                cwd: command.cwd.clone(),
                env: command.env.clone(),
                stdin: None,
                timeout: command.timeout,
            };
            spawn_sandboxed_process(&disabled_spec, &mock_cmd)
        }
    }

    struct UnusedCliBackend;
    impl SandboxBackend for UnusedCliBackend {
        fn platform(&self) -> SandboxPlatform {
            SandboxPlatform::MacOsSeatbelt
        }
        fn run<'a>(
            &'a self,
            _spec: &'a SandboxSpec,
            _cmd: SandboxedCommand,
        ) -> Pin<Box<dyn Future<Output = std::result::Result<Output, SandboxError>> + Send + 'a>>
        {
            Box::pin(async { panic!("CLI backend should not be invoked in RPC mode") })
        }
    }

    let root = tempfile::tempdir().unwrap();
    let repo_dir = root.path().join("repo");
    fs::create_dir_all(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-qb", "main"]).unwrap();
    git(&repo_dir, &["config", "user.name", "fixture"]).unwrap();
    git(&repo_dir, &["config", "user.email", "fixture@example.com"]).unwrap();
    fs::write(repo_dir.join("file.txt"), "base\n").unwrap();
    git(&repo_dir, &["add", "-A"]).unwrap();
    git(&repo_dir, &["commit", "-qm", "init"]).unwrap();

    let now = now_epoch_sec();
    let reset_later = now + 600;
    let reset_sooner = now + 300;
    let make_script = |name: &str, resets_at: Option<i64>| -> PathBuf {
        let rate_limit_line = match resets_at {
            Some(ts) => format!(
                r#"echo '{{"jsonrpc":"2.0","method":"account/rateLimits/updated","params":{{"rateLimits":{{"primary":{{"usedPercent":100,"resetsAt":{ts}}}}}}}}}'"#,
            ),
            None => String::new(),
        };
        let body = format!(
            r#"#!/bin/sh
read -r _init
echo '{{"jsonrpc":"2.0","id":1,"result":{{"userAgent":"codex-mock"}}}}'
read -r _initialized
read -r _thread
echo '{{"jsonrpc":"2.0","id":2,"result":{{"thread":{{"id":"thr_q","model":"gpt-5"}}}}}}'
read -r _turn
echo '{{"jsonrpc":"2.0","id":3,"result":{{"turn":{{"id":"turn_q","status":"inProgress"}}}}}}'
{rate_limit_line}
echo '{{"jsonrpc":"2.0","method":"turn/completed","params":{{"threadId":"thr_q","turn":{{"id":"turn_q","status":"failed","error":{{"codexErrorInfo":"usageLimitExceeded","message":"usage limit reached"}}}}}}}}'
"#
        );
        let path = root.path().join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };

    let s1 = make_script("quota-1.sh", Some(reset_later));
    let s2 = make_script("quota-2.sh", Some(reset_sooner));
    let s_none = make_script("quota-none.sh", None);

    let mut cfg = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let rc = cfg.repos.get_mut("factory").unwrap();
    rc.path = repo_dir.clone();
    rc.remote_pattern = None;
    cfg.proxy.enabled = false;
    cfg.factory.provider_transport = ProviderTransportMode::Rpc;
    let cfg = Arc::new(cfg);

    let store = factory_store::SqliteStore::open(root.path().join("state.db")).unwrap();
    let worktree = repo_dir.canonicalize().unwrap();
    let spec = SandboxSpec {
        policy: build_default_policy(
            &worktree,
            &[],
            Some(root.path()),
            None,
            &[],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        ),
        worktree: worktree.clone(),
    };

    // 1. All coordinator instances hit quota with future resets_at -> report_quota_hit WITH resets_at
    //    and defer_run_for_quota with earliest future reset, returning Err(WorkerError::QuotaDeferred).
    let run = NewRun::new(
        "factory",
        "test quota auto-defer",
        BlueprintKind::Feature,
        RiskTier::T0,
        AgentCli::Codex,
    );
    let creds = Arc::new(QuotaDeferCreds {
        instances: vec![
            ("coord-q-1", "oauth-test-access-3001"),
            ("coord-q-2", "oauth-test-access-3002"),
        ],
        fail_defer: AtomicBool::new(false),
        quota_hits: Mutex::default(),
        defers: Mutex::default(),
    });
    let mut opts = RunTaskOptions::new(root.path().to_owned(), cfg.clone(), run.clone());
    store
        .register_local_worker(&crate::remote::registration(&opts.worker_id, &opts.config))
        .unwrap();
    let lease = store
        .start_local_attempt(&run, &opts.worker_id, 60, false)
        .unwrap();
    opts.lease_credentials = Some(creds.clone());
    opts.lease_token = Some(lease.token);
    let meta = WorktreeMeta {
        run_id: run.run_id,
        repo_name: run.repo.clone(),
        repo_dir: worktree.clone(),
        worktree_dir: worktree.clone(),
        branch: git(&worktree, &["branch", "--show-current"]).unwrap(),
        base_sha: git(&worktree, &["rev-parse", "HEAD"]).unwrap(),
        meta_path: root.path().join("fixture-meta-1"),
    };
    let repo_cfg = lookup(&opts).unwrap();
    let launcher = Arc::new(SequenceRpcLauncher {
        scripts: vec![s1.clone(), s2.clone()],
        idx: AtomicUsize::new(0),
    });
    let task = Task {
        opts: &opts,
        store: &store,
        lease: &lease,
        dir: root.path(),
        repo: repo_cfg,
        meta: meta.clone(),
        remote: None,
        backend: BuildBackend {
            inner: Box::new(UnusedCliBackend),
            env: BTreeMap::new(),
        },
        spec: spec.clone(),
        accounts: None,
        proxy: None,
        routing: opts.builder_routing(|_| true),
        rpc_launcher: Some(launcher),
    };
    let err = task
        .turn(RunPhase::Building, "apply fix".into())
        .await
        .unwrap_err();
    match err {
        WorkerError::QuotaDeferred {
            retry_after,
            reason,
        } => {
            assert_eq!(retry_after, reset_sooner);
            assert!(!reason.is_empty());
        }
        other => panic!("expected WorkerError::QuotaDeferred, got {other:?}"),
    }
    {
        let plans = opts.account_state.managed_plans();
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].instance_id.as_deref(), Some("coord-q-1"));
        assert_eq!(plans[0].windows[0].resets_at, Some(reset_later));
        assert_eq!(plans[1].instance_id.as_deref(), Some("coord-q-2"));
        assert_eq!(plans[1].windows[0].resets_at, Some(reset_sooner));
        let hits = creds.quota_hits.lock().unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].instance_id, "coord-q-1");
        assert_eq!(hits[0].resets_at, Some(reset_later));
        assert!(
            hits[0]
                .cooldown_sec
                .is_some_and(|c| (590..=600).contains(&c))
        );
        assert_eq!(hits[1].instance_id, "coord-q-2");
        assert_eq!(hits[1].resets_at, Some(reset_sooner));
        assert!(
            hits[1]
                .cooldown_sec
                .is_some_and(|c| (290..=300).contains(&c))
        );

        let defers = creds.defers.lock().unwrap();
        assert_eq!(defers.len(), 1);
        assert_eq!(defers[0].run_id, run.run_id.to_string());
        assert_eq!(defers[0].lease_token, lease.token);
        assert_eq!(defers[0].retry_after, reset_sooner);
    }

    // 2. If Coordinator defer-quota endpoint fails (e.g. 404), fall through cleanly to RunStatus::Error.
    creds.fail_defer.store(true, Ordering::Relaxed);
    let launcher_404 = Arc::new(SequenceRpcLauncher {
        scripts: vec![s1, s2],
        idx: AtomicUsize::new(0),
    });
    let task_404 = Task {
        opts: &opts,
        store: &store,
        lease: &lease,
        dir: root.path(),
        repo: repo_cfg,
        meta: meta.clone(),
        remote: None,
        backend: BuildBackend {
            inner: Box::new(UnusedCliBackend),
            env: BTreeMap::new(),
        },
        spec: spec.clone(),
        accounts: None,
        proxy: None,
        routing: opts.builder_routing(|_| true),
        rpc_launcher: Some(launcher_404),
    };
    let err = task_404
        .turn(RunPhase::Building, "apply fix".into())
        .await
        .unwrap_err();
    assert!(matches!(err, WorkerError::Stopped(RunStatus::Error)));

    // 3. When quota_reset_at is None -> must NOT call defer_run_for_quota (fail fast!).
    let creds_no_reset = Arc::new(QuotaDeferCreds {
        instances: vec![("coord-nr-1", "oauth-test-access-3003")],
        fail_defer: AtomicBool::new(false),
        quota_hits: Mutex::default(),
        defers: Mutex::default(),
    });
    let mut opts_nr = RunTaskOptions::new(root.path().to_owned(), cfg.clone(), run.clone());
    opts_nr.lease_credentials = Some(creds_no_reset.clone());
    opts_nr.lease_token = Some(lease.token);
    let launcher_nr = Arc::new(SequenceRpcLauncher {
        scripts: vec![s_none],
        idx: AtomicUsize::new(0),
    });
    let task_nr = Task {
        opts: &opts_nr,
        store: &store,
        lease: &lease,
        dir: root.path(),
        repo: repo_cfg,
        meta: meta.clone(),
        remote: None,
        backend: BuildBackend {
            inner: Box::new(UnusedCliBackend),
            env: BTreeMap::new(),
        },
        spec: spec.clone(),
        accounts: None,
        proxy: None,
        routing: opts_nr.builder_routing(|_| true),
        rpc_launcher: Some(launcher_nr),
    };
    let err = task_nr
        .turn(RunPhase::Building, "apply fix".into())
        .await
        .unwrap_err();
    assert!(matches!(err, WorkerError::Stopped(RunStatus::Error)));
    assert_eq!(creds_no_reset.quota_hits.lock().unwrap().len(), 1);
    assert_eq!(creds_no_reset.quota_hits.lock().unwrap()[0].resets_at, None);
    assert_eq!(
        creds_no_reset.quota_hits.lock().unwrap()[0].cooldown_sec,
        Some(COORDINATOR_QUOTA_COOLDOWN_SEC)
    );
    assert!(creds_no_reset.defers.lock().unwrap().is_empty());

    // 4. On BudgetExceeded -> must NOT call defer_run_for_quota (fail fast!).
    let mut budget_run = NewRun::new(
        "factory",
        "test budget exceeded never defers",
        BlueprintKind::Feature,
        RiskTier::T0,
        AgentCli::Codex,
    );
    budget_run.options.budget = BudgetPolicy {
        max_budget_usd: Some(0.0),
    };
    let budget_lease = store
        .start_local_attempt(&budget_run, &opts.worker_id, 60, false)
        .unwrap();
    let creds_budget = Arc::new(QuotaDeferCreds {
        instances: vec![("coord-b-1", "oauth-test-access-3004")],
        fail_defer: AtomicBool::new(false),
        quota_hits: Mutex::default(),
        defers: Mutex::default(),
    });
    let mut opts_budget = RunTaskOptions::new(root.path().to_owned(), cfg, budget_run);
    opts_budget.lease_credentials = Some(creds_budget.clone());
    opts_budget.lease_token = Some(budget_lease.token);
    let task_budget = Task {
        opts: &opts_budget,
        store: &store,
        lease: &budget_lease,
        dir: root.path(),
        repo: repo_cfg,
        meta,
        remote: None,
        backend: BuildBackend {
            inner: Box::new(UnusedCliBackend),
            env: BTreeMap::new(),
        },
        spec,
        accounts: None,
        proxy: None,
        routing: opts_budget.builder_routing(|_| true),
        rpc_launcher: None,
    };
    let err = task_budget
        .turn(RunPhase::Building, "apply fix".into())
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        WorkerError::Stopped(RunStatus::BudgetExceeded)
    ));
    assert!(creds_budget.defers.lock().unwrap().is_empty());
}

fn commit_message(title: &str, turns: &[Turn], review: &ReviewSummary) -> String {
    let model_id = |model: &str| {
        !matches!(model, "" | "unknown" | "unmetered")
            && model.len() <= 160
            && model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._/:".contains(&b))
    };
    let mut builders = BTreeSet::new();
    let mut unknown_builders = BTreeSet::new();
    let mut latest = BTreeMap::new();
    for turn in turns {
        match turn.role {
            TurnRole::Builder if model_id(&turn.model) => {
                builders.insert((turn.cli, Some(turn.model.as_str())));
            }
            TurnRole::Builder if turn.model == "unknown" => {
                unknown_builders.insert(turn.cli);
            }
            TurnRole::Builder => {}
            TurnRole::Reviewer(role) => {
                latest.insert(role, turn);
            }
        }
    }
    for cli in unknown_builders {
        if !builders.iter().any(|&(builder, _)| builder == cli) {
            builders.insert((cli, None));
        }
    }
    let mut reviewers = BTreeMap::<_, Vec<_>>::new();
    for (role, turn) in latest {
        if turn.verdict == Some(ReviewVerdict::Pass)
            && model_id(&turn.model)
            && review.results.iter().any(|r| {
                r.role == role
                    && r.cli == turn.cli
                    && r.review
                        .as_ref()
                        .is_some_and(|r| r.verdict == ReviewVerdict::Pass)
            })
        {
            let label = match role {
                ReviewRole::Change => "change",
                ReviewRole::Security => "security",
                ReviewRole::Qa => "qa",
                ReviewRole::Design => "design",
            };
            reviewers
                .entry((turn.cli, turn.model.as_str()))
                .or_default()
                .push(label);
        }
    }
    let identity = |cli| match cli {
        AgentCli::Codex => ("Codex", "noreply@openai.com"),
        AgentCli::Claude => ("Claude", "noreply@anthropic.com"),
        AgentCli::Antigravity => ("Antigravity", "noreply@google.com"),
    };
    let mut trailers = Vec::new();
    for (cli, model) in builders {
        let (name, email) = identity(cli);
        trailers.push(match model {
            Some(model) => format!("Co-Authored-By: {name} ({model}) <{email}>"),
            None => format!("Co-Authored-By: {name} <{email}>"),
        });
    }
    for ((cli, model), roles) in reviewers {
        let (name, email) = identity(cli);
        trailers.push(format!(
            "Reviewed-by: {name} ({model}, {}) <{email}>",
            roles.join(", ")
        ));
    }
    if trailers.is_empty() {
        title.to_owned()
    } else {
        format!("{title}\n\n{}", trailers.join("\n"))
    }
}

#[test]
fn commit_trailers_credit_only_recorded_builders_and_current_passing_reviewers() {
    use AgentCli::{Antigravity, Claude, Codex};
    use ReviewRole::{Change, Design, Qa, Security};
    use ReviewVerdict::{Block, Pass};
    use TurnRole::{Builder, Reviewer};

    let turn = |role, cli, model: &str, verdict| Turn {
        turn_id: Uuid::new_v4(),
        role,
        cli,
        account_id: None,
        model: model.into(),
        effort: None,
        verdict,
        usage: UsageMetrics::default(),
    };
    let turns = [
        turn(Builder, Codex, "unknown", None),
        turn(Builder, Codex, "gpt-fixture", None),
        turn(Builder, Codex, "gpt-fixture", None),
        turn(Builder, Codex, "unknown", None),
        turn(Builder, Codex, "gpt fixture", None),
        turn(Builder, Claude, "claude-fixture", None),
        turn(Builder, Antigravity, "gemini-builder", None),
        turn(Reviewer(Change), Claude, "claude-old-tree", Some(Pass)),
        turn(Reviewer(Change), Claude, "claude-fixture", Some(Pass)),
        turn(Reviewer(Security), Claude, "claude-fixture", Some(Pass)),
        turn(Reviewer(Qa), Codex, "gpt-fixture", Some(Pass)),
        turn(Reviewer(Qa), Codex, "gpt-fixture", Some(Block)),
        turn(Reviewer(Design), Antigravity, "gemini-design", Some(Pass)),
    ];
    let results = [
        (Change, Claude, Pass),
        (Security, Claude, Pass),
        (Qa, Codex, Block),
        (Design, Antigravity, Pass),
    ]
    .into_iter()
    .map(|(role, cli, verdict)| ReviewerSummary {
        role,
        cli,
        review: Some(StructuredReview {
            verdict,
            summary: "fixture".into(),
            findings: vec![],
        }),
        error: None,
    })
    .collect();
    assert_eq!(
        commit_message("Fixture", &turns, &ReviewSummary { ok: false, results }),
        "Fixture\n\nCo-Authored-By: Codex (gpt-fixture) <noreply@openai.com>\n\
         Co-Authored-By: Claude (claude-fixture) <noreply@anthropic.com>\n\
         Co-Authored-By: Antigravity (gemini-builder) <noreply@google.com>\n\
         Reviewed-by: Claude (claude-fixture, change, security) <noreply@anthropic.com>\n\
         Reviewed-by: Antigravity (gemini-design, design) <noreply@google.com>"
    );
}

#[test]
fn commit_trailers_fall_back_to_the_builder_cli_for_unknown_models() {
    let turns = [AgentCli::Codex, AgentCli::Codex, AgentCli::Claude].map(|cli| Turn {
        turn_id: Uuid::new_v4(),
        role: TurnRole::Builder,
        cli,
        account_id: None,
        model: "unknown".into(),
        effort: None,
        verdict: None,
        usage: UsageMetrics::default(),
    });
    let review = ReviewSummary {
        ok: true,
        results: vec![],
    };
    assert_eq!(
        commit_message("Fixture", &turns, &review),
        "Fixture\n\nCo-Authored-By: Codex <noreply@openai.com>\n\
         Co-Authored-By: Claude <noreply@anthropic.com>"
    );
}

fn seal(t: &Task<'_>, p: &mut ProofPacket, tree: &str) -> Result<RunStatus> {
    let m = &t.meta;
    let wt = &m.worktree_dir;
    let run = &t.opts.request;
    t.fence()?;
    t.check_branch()?;
    if run.options.execution.no_commit {
        return Ok(if t.tree()? == tree {
            RunStatus::Pass
        } else {
            RunStatus::FailTreeMutated
        });
    }
    git(wt, &["add", "-A", "--", "."])?;
    if git(wt, &["write-tree"])? != tree || t.tree()? != tree {
        return Ok(RunStatus::FailTreeMutated);
    }
    if !t.scan(true, false)? {
        return Ok(RunStatus::FailVerify);
    }
    t.check_branch()?;
    let title = run
        .task
        .lines()
        .next()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Factory change")
        .chars()
        .take(180)
        .collect::<String>();
    let turns = t.store.turns(t.lease.run_id)?;
    let message = commit_message(&title, &turns, &p.review);
    let commit = git(
        wt,
        &["commit-tree", tree, "-p", &m.base_sha, "-m", &message],
    )?;
    t.fence()?;
    git(
        wt,
        &[
            "update-ref",
            &format!("refs/heads/{}", m.branch),
            &commit,
            &m.base_sha,
        ],
    )?;
    p.commit_sha = Some(commit.clone());
    if git(wt, &["rev-parse", "--abbrev-ref", "HEAD"])? != m.branch
        || git(wt, &["rev-parse", "HEAD"])? != commit
    {
        return Ok(RunStatus::FailBranchDrift);
    }
    if git(wt, &["rev-parse", "HEAD^{tree}"])? != tree || t.tree()? != tree {
        return Ok(RunStatus::FailTreeMutated);
    }
    t.event(RunPhase::Committed, "committed verified tree")?;
    if run.options.draft_pr {
        if !t.scan(false, true)? {
            return Ok(RunStatus::FailVerify);
        }
        t.fence()?;
        git(
            wt,
            &[
                "push",
                "--",
                t.repo.remote.as_deref().unwrap_or("origin"),
                &format!("{commit}:refs/heads/{}", m.branch),
            ],
        )?;
        t.fence()?;
        let mut cmd = match t.repo.host {
            GitHost::Github => {
                let mut c = Command::new("gh");
                c.args([
                    "pr",
                    "create",
                    "--draft",
                    "--head",
                    &m.branch,
                    "--base",
                    &t.repo.default_branch,
                    "--title",
                    &title,
                    "--body",
                    "Verified by Factory.",
                ]);
                c
            }
            GitHost::Gitlab => {
                let mut c = Command::new("glab");
                c.args([
                    "mr",
                    "create",
                    "--draft",
                    "--source-branch",
                    &m.branch,
                    "--target-branch",
                    &t.repo.default_branch,
                    "--title",
                    &title,
                    "--description",
                    "Verified by Factory.",
                    "--yes",
                ]);
                c
            }
        };
        if let Some(project) = &t.repo.remote_pattern {
            cmd.args(["-R", project]);
        }
        let out = cmd.current_dir(wt).output()?;
        if !out.status.success() {
            return Err(WorkerError::Invalid("draft request creation failed".into()));
        }
        p.pr_url = String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .find(|s| s.starts_with("https://") || s.starts_with("http://"))
            .map(str::to_owned);
        if p.pr_url.is_none() {
            return Err(WorkerError::Invalid("draft request URL missing".into()));
        }
        t.event(RunPhase::PrOpened, "opened draft request")?;
    }
    Ok(RunStatus::Pass)
}

#[cfg(test)]
mod reviewer_fallback_tests {
    use super::*;

    #[test]
    fn cross_model_reviewer_fallback_uses_other_providers_unless_overridden() {
        assert_eq!(
            reviewer_fallback_clis(
                AgentCli::Claude,
                AgentCli::Codex,
                None,
                true,
                &AgentCli::ALL
            ),
            vec![AgentCli::Claude, AgentCli::Antigravity]
        );
        assert_eq!(
            reviewer_fallback_clis(
                AgentCli::Claude,
                AgentCli::Codex,
                Some(AgentCli::Claude),
                true,
                &AgentCli::ALL
            ),
            vec![AgentCli::Claude]
        );
        assert_eq!(
            reviewer_fallback_clis(
                AgentCli::Codex,
                AgentCli::Antigravity,
                None,
                true,
                &AgentCli::ALL
            ),
            vec![AgentCli::Codex, AgentCli::Claude]
        );
    }

    #[test]
    fn rpc_event_sink_throttles_caps_redacts_and_skips_deltas() {
        // 1. Throttling + secret redaction + ignoring AssistantDelta/Usage.
        let (sink, mut rx) = build_rpc_event_sink_with_limits(
            vec!["dummy-secret-0001".into()],
            Duration::from_secs(60),
            64,
        );
        sink(RpcTurnEvent::AssistantDelta("streaming text".into()));
        sink(RpcTurnEvent::Usage(UsageMetrics::default()));
        sink(RpcTurnEvent::Status(
            "running with dummy-secret-0001".into(),
        ));
        // Second event within 60s throttle window must be dropped.
        sink(RpcTurnEvent::ToolActivity {
            tool: "Bash".into(),
            detail: Some("cargo test".into()),
        });
        drop(sink);
        let first = rx.try_recv().expect("first status event emitted");
        assert_eq!(first, "[rpc] running with [redacted]");
        assert!(rx.try_recv().is_err(), "throttled event must be dropped");

        // 2. Per-turn cap bounds event count even without throttling.
        let (sink, mut rx) = build_rpc_event_sink_with_limits(Vec::new(), Duration::ZERO, 3);
        for idx in 0..10 {
            sink(RpcTurnEvent::Status(format!("step {idx}")));
        }
        drop(sink);
        let mut received = Vec::new();
        while let Ok(line) = rx.try_recv() {
            received.push(line);
        }
        assert_eq!(received.len(), 3);
        assert_eq!(received[0], "[rpc] step 0");
        assert_eq!(received[2], "[rpc] step 2");
    }
}
