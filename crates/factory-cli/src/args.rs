use clap::{
    Args, Parser, Subcommand,
    builder::{PossibleValuesParser, TypedValueParser},
};
use factory_core::*;
use serde::de::DeserializeOwned;
use std::{net::SocketAddr, path::PathBuf};

fn names<T: DeserializeOwned + Clone + Send + Sync + 'static>(
    values: &'static [&'static str],
) -> impl TypedValueParser<Value = T> {
    PossibleValuesParser::new(values.iter().copied())
        .try_map(|s| serde_json::from_value(serde_json::Value::String(s)))
}
fn agent() -> impl TypedValueParser<Value = AgentCli> {
    names(&["codex", "claude", "antigravity", "agy"])
}
fn blueprint() -> impl TypedValueParser<Value = BlueprintKind> {
    names(&["bugfix", "feature", "security", "gc", "compact"])
}
fn seconds(s: &str) -> Result<u32, String> {
    let n = parse_duration_secs(s, 0);
    if n == 0 {
        Err("use a positive duration such as 30s or 5m".into())
    } else {
        Ok(n as u32)
    }
}

#[derive(Parser)]
#[command(
    name = "factory",
    version = crate::CLI_BUILD_ID,
    about = "Run and inspect verified changes locally or on a worker fleet"
)]
pub struct Cli {
    /// Directory containing factory.toml (defaults to the nearest ancestor, then ~/.factory).
    #[arg(long, global = true, env = "FACTORY_ROOT")]
    pub root: Option<PathBuf>,
    /// Coordinator URL. Omit for embedded execution.
    #[arg(long, global = true, env = "FACTORY_SERVER")]
    pub server: Option<String>,
    /// Bearer token for the coordinator API.
    #[arg(
        long,
        global = true,
        env = "FACTORY_SERVER_TOKEN",
        hide_env_values = true
    )]
    pub token: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}
#[derive(Args, Default)]
pub struct Target {
    pub repo: Option<String>,
    #[arg(long)]
    pub cwd: Option<PathBuf>,
}
#[derive(Args, Default)]
pub struct ReviewFlags {
    /// Choose a reviewer CLI with a connection in Settings > Providers.
    #[arg(long, value_parser=agent())]
    pub reviewer_cli: Option<AgentCli>,
    #[arg(long)]
    pub full: bool,
    #[arg(long, conflicts_with = "no_ui")]
    pub ui: bool,
    #[arg(long)]
    pub no_ui: bool,
    #[arg(long)]
    pub skip_holdout: bool,
    #[arg(long,value_parser=seconds,value_name="DURATION")]
    pub timeout: Option<u32>,
}
#[derive(Args, Default)]
pub struct Run {
    #[arg(skip)]
    pub compact_findings: Vec<RecurringFinding>,
    pub repo: String,
    #[arg(required_unless_present = "issue")]
    pub task: Option<String>,
    #[arg(long,value_parser=blueprint())]
    pub blueprint: Option<BlueprintKind>,
    #[arg(long, value_parser=clap::value_parser!(u64).range(1..))]
    pub issue: Option<u64>,
    /// Pin an open GitHub issue with this label for a supervised local bugfix.
    #[arg(long, requires_all = ["issue", "issue_path"], conflicts_with_all = ["no_gate", "no_ui", "skip_holdout", "allow_config_edit", "unsafe_no_sandbox", "base"])]
    pub issue_label: Option<String>,
    /// Exact permitted file for a supervised issue. Repeat for each file.
    #[arg(long, requires = "issue_label")]
    pub issue_path: Vec<String>,
    /// Explicit local approval of a T2 assessment, bound to the default tip and exact files.
    #[arg(long, requires_all = ["issue_label", "draft_pr"])]
    pub approve_scope: Option<String>,
    #[arg(long,value_parser=names::<RiskTier>(&["t0","t1","t2"]))]
    pub risk_tier: Option<RiskTier>,
    /// Choose a builder CLI with a connection in Settings > Providers.
    #[arg(long,value_parser=agent())]
    pub builder: Option<AgentCli>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long)]
    pub effort: Option<String>,
    /// Use this local Git ref instead of fetching the configured default branch.
    #[arg(long)]
    pub base: Option<String>,
    /// Create the candidate worktree on this new branch.
    #[arg(long)]
    pub branch: Option<String>,
    /// Override the configured number of deterministic-check repairs.
    #[arg(long)]
    pub max_repairs: Option<u32>,
    /// Override the configured number of reviewer-requested fixes.
    #[arg(long)]
    pub max_review_fixes: Option<u32>,
    #[arg(long)]
    pub max_budget_usd: Option<f64>,
    /// Skip cross-model review after deterministic checks and sealing.
    #[arg(long, conflicts_with = "draft_pr")]
    pub no_gate: bool,
    /// Leave the verified changes in the worktree.
    #[arg(long, conflicts_with = "draft_pr")]
    pub no_commit: bool,
    #[arg(long)]
    pub no_hydrate: bool,
    /// Disable the API key relay. Requires managed OAuth and strict sandboxing.
    #[arg(long)]
    pub no_proxy: bool,
    /// Explicitly opt out of the native sandbox for this local run.
    #[arg(long)]
    pub unsafe_no_sandbox: bool,
    /// Permit changes to protected verification configuration for this local run.
    #[arg(long)]
    pub allow_config_edit: bool,
    /// Push the verified commit and open a draft PR or MR.
    #[arg(long)]
    pub draft_pr: bool,
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub review: ReviewFlags,
}
#[derive(Clone, Copy, clap::ValueEnum)]
pub enum AutomationAction {
    Pause,
    Resume,
    Status,
}

#[derive(Subcommand)]
pub enum Command {
    /// Show repositories, checks, recent verdicts, and worker availability.
    Status,
    /// Pause, resume or inspect automation for this local Factory root.
    Automation {
        #[arg(value_enum)]
        action: AutomationAction,
    },
    /// Audit up to ten consecutive supervised issue runs without authorizing publication.
    Qualify { repo: String },
    /// Check this machine's tools, configuration and repository paths.
    Doctor,
    /// List recorded runs, newest first.
    Runs {
        repo: Option<String>,
        #[arg(long,value_parser=parse_status)]
        status: Option<RunStatus>,
        #[arg(long,default_value="20",value_parser=clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    /// Summarize outcomes, cost and recurring review findings.
    Stats {
        repo: Option<String>,
        #[arg(long,default_value="30",value_parser=clap::value_parser!(u32).range(1..=365))]
        days: u32,
    },
    /// Inspect a finalized or in-progress proof packet.
    Proof {
        run_id: Uuid,
        #[arg(long)]
        json: bool,
    },
    /// Scaffold verification, external holdout, and feature map.
    Init {
        repo: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        force: bool,
    },
    /// Run a sandboxed QA sweep twice on independent checkouts.
    Qa(QaArgs),
    /// Assess exact paths against repository policy without starting work.
    Assess {
        repo: String,
        #[arg(long, required = true)]
        path: Vec<String>,
        #[arg(long)]
        base: String,
        #[arg(long, requires = "label")]
        issue: Option<u64>,
        #[arg(long, requires = "issue")]
        label: Option<String>,
    },
    /// Queue one eligible open issue per invocation in the local coordinator database.
    Dispatch {
        repo: String,
        /// Trusted forge login that applied the current approval label.
        #[arg(long)]
        approver: String,
        #[arg(long)]
        label: String,
        #[arg(long)]
        max_budget_usd: f64,
        #[arg(long)]
        draft_pr: bool,
    },
    /// Audit policy coverage and stale guidance at a pinned commit.
    Audit {
        repo: String,
        #[arg(long, default_value = "HEAD")]
        base: String,
    },
    /// Compare matched recorded runs without promoting policy changes.
    Evaluate { manifest: PathBuf },
    /// List open issues on the repository's configured host.
    Issues {
        repo: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long, default_value = "20")]
        limit: u32,
    },
    /// Execute a blueprint locally or enqueue it on a coordinator.
    Run(Box<Run>),
    /// Resume a local run from its recorded request and checkpoint.
    Resume {
        run_id: Uuid,
        /// Renew a protected draft for one hour on this exact tree, without builder turns.
        #[arg(long, requires = "draft_pr")]
        renew_verification: Option<String>,
        /// Keep a retry within the original approval window (Unix seconds).
        #[arg(long, requires = "renew_verification")]
        verification_until: Option<i64>,
        #[arg(long, requires = "renew_verification")]
        draft_pr: bool,
    },
    /// Run a JSON array of repository tasks under the configured build slot limits.
    Fleet {
        tasks: PathBuf,
        #[arg(long,value_parser=clap::value_parser!(u32).range(1..))]
        concurrency: Option<u32>,
        #[arg(long)]
        draft_pr: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Land the reviewed remote head by exact SHA.
    Land {
        repo: String,
        number: u64,
        #[arg(long)]
        ready: bool,
        #[arg(long,default_value="squash",value_parser=["squash","rebase","merge"])]
        strategy: String,
        #[arg(long)]
        skip_checks: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        keep_branch: bool,
    },
    /// Scan secrets and run deterministic stack checks.
    Verify {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        skip_repo_hook: bool,
        /// Trusted commit for policy and change selection.
        #[arg(long, default_value = "HEAD")]
        base: String,
        #[arg(long)]
        unsafe_no_sandbox: bool,
    },
    /// Run an external holdout and report its evidence.
    Holdout {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        evidence: Option<PathBuf>,
        #[arg(long)]
        unsafe_no_sandbox: bool,
    },
    /// Check and review the current candidate against its base.
    Gate {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        base: Option<String>,
        #[arg(long)]
        evidence: Option<PathBuf>,
        #[arg(long)]
        unsafe_no_sandbox: bool,
        #[command(flatten)]
        review: ReviewFlags,
        #[arg(long)]
        dry_run: bool,
    },
    /// Start the coordinator and Proof-Packet UI.
    Server {
        #[arg(long)]
        bind: Option<SocketAddr>,
        /// Directory with published binaries and SHA256SUMS.
        #[arg(long)]
        release_dir: Option<PathBuf>,
        /// Pause new claims while this deployment marker exists.
        #[arg(long, env = "FACTORY_DRAIN_FILE")]
        drain_file: Option<PathBuf>,
        /// Touch this file on `POST /api/v1/system/update` so a host systemd `.path` unit pulls the latest image immediately.
        #[arg(long, env = "FACTORY_UPDATE_TRIGGER_FILE")]
        update_trigger_file: Option<PathBuf>,
    },
    /// Install the Coordinator's release into this stopped worker installation.
    Upgrade,
    /// Register this host and pull matching coordinator jobs.
    Worker {
        #[arg(long)]
        worker_id: Option<String>,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long,default_value="2000",value_parser=clap::value_parser!(u64).range(1..))]
        poll_ms: u64,
        /// Serve unauthenticated GET /health on this loopback socket.
        #[arg(long, env = "FACTORY_WORKER_HEALTH_BIND")]
        health_bind: Option<SocketAddr>,
    },
    /// Ingest a JSON webhook payload (use - for stdin).
    Watch {
        #[arg(long,value_parser=["sentry","coolify","github","gitlab","generic"])]
        source: String,
        #[arg(long)]
        payload: PathBuf,
        #[arg(long)]
        auto_enqueue: bool,
    },
    /// Inspect repository drift, defensive regressions, or ordinary bugs.
    Hunt {
        repo: String,
        #[arg(long,default_value="gc",value_parser=names::<BlueprintKind>(&["gc","security","bugfix"]))]
        kind: BlueprintKind,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        draft_pr: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Promote recurring BLOCK findings into deterministic linter rules.
    Compact {
        repo: String,
        #[arg(long,default_value="30",value_parser=clap::value_parser!(u32).range(1..=365))]
        days: u32,
        #[arg(long,default_value="2",value_parser=clap::value_parser!(u64).range(1..))]
        min_count: u64,
        #[arg(long)]
        draft_pr: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// List managed worktrees.
    Worktrees { repo: Option<String> },
    /// Remove completed clean worktrees. --all also selects unsuccessful runs.
    Clean {
        repo: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        delete_branch: bool,
    },
    /// Internal managed OAuth token broker client (invoked by sandboxed Codex).
    #[command(name = "__broker-token", hide = true)]
    BrokerToken { socket_path: PathBuf, nonce: String },
}
fn parse_status(s: &str) -> Result<RunStatus, serde_json::Error> {
    serde_json::from_value(serde_json::Value::String(s.replace('-', "_")))
}

#[derive(Args)]
pub struct QaArgs {
    /// Bounded JSON input shared by both isolated QA attempts.
    #[arg(long, conflicts_with_all = ["every", "enqueue"])]
    pub plan_json: Option<String>,
    pub repo: String,
    #[arg(long)]
    pub base: Option<String>,
    /// Run continuously at this interval. Omit for a single sweep.
    #[arg(long,value_parser=seconds)]
    pub every: Option<u32>,
    /// Queue reproducible findings on the local coordinator.
    #[arg(long)]
    pub enqueue: bool,
    #[arg(long, requires = "enqueue")]
    pub draft_pr: bool,
    #[arg(long, required_if_eq("enqueue", "true"))]
    pub max_budget_usd: Option<f64>,
    /// Emit one machine-readable result per sweep with both evidence manifests.
    #[arg(long)]
    pub json: bool,
}
