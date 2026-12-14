use crate::{
    AgentCli, BlueprintKind, BudgetPolicy, BuilderRoute, FindingSeverity, IntakeSourceKind,
    ProofPacket, ReviewRole, ReviewVerdict, RiskTier, RunPhase, RunStatus, SchedulingConfig,
    StructuredFinding, UsageMetrics, WorkerStatus,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub use uuid::Uuid;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunOptions {
    pub draft_pr: bool,
    pub allow_config_edit: bool,
    pub unsafe_no_sandbox: bool,
    pub budget: BudgetPolicy,
    pub execution: ExecutionOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builder_route: Option<Box<BuilderRoute>>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExecutionOptions {
    pub base: Option<String>,
    pub branch: Option<String>,
    pub reviewer_cli: Option<AgentCli>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub max_repairs: Option<u32>,
    pub max_review_fixes: Option<u32>,
    pub timeout_sec: Option<u32>,
    pub skip_holdout: bool,
    pub no_gate: bool,
    pub no_commit: bool,
    pub no_hydrate: bool,
    pub no_proxy: bool,
    pub full: bool,
    pub ui: bool,
    pub no_ui: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub compact_findings: Vec<RecurringFinding>,
}
impl ExecutionOptions {
    pub fn validate(
        &self,
        draft_pr: bool,
        builder: AgentCli,
        diversity: bool,
    ) -> Result<(), &'static str> {
        if self.ui && self.no_ui {
            return Err("choose either --ui or --no-ui");
        }
        if draft_pr && self.skip_holdout {
            return Err("a draft request requires a passing holdout");
        }
        if draft_pr && (self.no_commit || self.no_gate) {
            return Err("a draft request requires a reviewed commit");
        }
        if self.timeout_sec == Some(0) {
            return Err("timeout must be positive");
        }
        if diversity && self.reviewer_cli == Some(builder) {
            return Err("cross-model review requires a different CLI");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewRun {
    pub run_id: Uuid,
    pub repo: String,
    pub task: String,
    pub blueprint: BlueprintKind,
    pub risk_tier: RiskTier,
    pub builder: AgentCli,
    pub required_tags: Vec<String>,
    pub worktree_key: String,
    pub max_attempts: u32,
    pub options: RunOptions,
    pub issue: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    #[serde(flatten)]
    pub request: NewRun,
    pub status: RunStatus,
    pub phase: RunPhase,
    pub attempts: u32,
    pub repairs: u32,
    pub assigned_worker_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub verified_tree_sha: Option<String>,
    pub proof_packet: Option<ProofPacket>,
    pub usage: UsageMetrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunEvent {
    pub sequence: i64,
    pub run_id: Uuid,
    pub phase: RunPhase,
    pub message: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub turn_id: Uuid,
    pub role: TurnRole,
    pub cli: AgentCli,
    /// Settings provider connection (coord:<instance>). Older turns can lack attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub model: String,
    pub effort: Option<String>,
    pub verdict: Option<ReviewVerdict>,
    pub usage: UsageMetrics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredFinding {
    pub run_id: Uuid,
    pub turn_id: Uuid,
    pub finding: StructuredFinding,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecurringFinding {
    pub file: String,
    pub title: String,
    pub occurrences: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub sha256: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lease {
    pub worktree_key: String,
    pub run_id: Uuid,
    pub worker_id: String,
    pub token: Uuid,
    pub acquired_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaimedRun {
    pub run: RunRecord,
    pub lease: Lease,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerRegistration {
    pub worker_id: String,
    pub build_id: Option<String>,
    pub label: String,
    pub t3_environment_id: Option<String>,
    pub os: String,
    pub arch: String,
    pub tags: Vec<String>,
    pub max_concurrency: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    #[serde(rename = "oauth")]
    OAuth,
    ApiKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimit {
    pub remaining: u64,
    pub limit: Option<u64>,
    pub reset_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitSnapshot {
    pub observed_at: i64,
    pub requests: Option<RateLimit>,
    pub tokens: Option<RateLimit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanWindowKind {
    Session,
    Weekly,
    Monthly,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanUsageWindow {
    pub id: String,
    pub kind: PlanWindowKind,
    pub label: String,
    pub used_percent: f64,
    pub window_duration_mins: Option<u32>,
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderResetCreditOption {
    pub credit_id: String,
    pub label: String,
    pub description: String,
    pub available_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderResetCredits {
    pub available_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_credit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ProviderResetCreditOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderPlanLimits {
    pub provider: AgentCli,
    /// Only set for windows observed inside an existing managed OAuth session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub plan_type: Option<String>,
    pub checked_at: i64,
    pub windows: Vec<PlanUsageWindow>,
    /// Claude explicitly reported a zero monthly spend cap. This is not a usage percentage.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub monthly_zero_cap: bool,
    /// A balance reported by the coordinator for this connection. Absent if unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ProviderResetCredits>,
    pub error: Option<String>,
}

impl ProviderPlanLimits {
    pub fn is_valid(&self) -> bool {
        self.instance_id
            .as_deref()
            .is_some_and(crate::valid_provider_instance_id)
            && self.plan_type.as_ref().is_none_or(|p| p.len() <= 64)
            && self.error.as_ref().is_none_or(|e| e.len() <= 256)
            && self.windows.len() <= 16
            && self.windows.iter().all(|w| {
                !w.id.is_empty()
                    && w.id.len() <= 128
                    && !w.label.is_empty()
                    && w.label.len() <= 128
                    && w.used_percent.is_finite()
                    && (0.0..=100.0).contains(&w.used_percent)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueActor {
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLabel {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedIssueComment {
    pub id: String,
    #[serde(default)]
    pub author: Option<IssueActor>,
    #[serde(default)]
    pub body: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedIssueEvent {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub actor: Option<IssueActor>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_url: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncedIssue {
    pub repo: String,
    pub tracker: String,
    pub host: String,
    pub scope: String,
    pub number: u64,
    pub display_key: String,
    pub title: String,
    pub state: String,
    pub url: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub author: Option<IssueActor>,
    #[serde(default)]
    pub assignees: Vec<IssueActor>,
    #[serde(default)]
    pub labels: Vec<IssueLabel>,
    #[serde(default)]
    pub comment_count: u64,
    #[serde(default)]
    pub comments: Vec<SyncedIssueComment>,
    #[serde(default)]
    pub events: Vec<SyncedIssueEvent>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoIssuesSnapshot {
    pub repo: String,
    pub tracker: String,
    pub host: String,
    pub scope: String,
    pub fetched_at: i64,
    #[serde(default)]
    pub issues: Vec<SyncedIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RepoIssuesSnapshot {
    pub fn is_valid(&self) -> bool {
        !self.repo.is_empty()
            && self.repo.len() <= 128
            && matches!(self.tracker.as_str(), "github" | "gitlab")
            && !self.host.is_empty()
            && self.host.len() <= 255
            && !self.scope.is_empty()
            && self.scope.len() <= 255
            && self.error.as_ref().is_none_or(|e| e.len() <= 512)
            && self.issues.len() <= 100
            && self.issues.iter().all(|i| {
                i.number > 0
                    && i.title.len() <= 512
                    && i.body.len() <= 32 * 1024
                    && matches!(i.state.as_str(), "open" | "closed")
                    && i.labels.len() <= 32
                    && i.assignees.len() <= 16
                    && i.comments.len() <= 25
                    && i.comments
                        .iter()
                        .all(|c| c.id.len() <= 64 && c.body.len() <= 16 * 1024)
                    && i.events.len() <= 40
                    && i.events
                        .iter()
                        .all(|e| e.id.len() <= 64 && e.text.len() <= 512)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerResources {
    pub cpu_cores: u32,
    pub cpu_usage_pct: Option<f32>,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub disk_free_bytes: u64,
    pub disk_total_bytes: u64,
}

impl WorkerResources {
    pub fn is_valid(&self) -> bool {
        self.cpu_cores > 0
            && self
                .cpu_usage_pct
                .is_none_or(|pct| (0.0..=100.0).contains(&pct))
            && self.mem_total_bytes > 0
            && self.mem_used_bytes <= self.mem_total_bytes
            && self.disk_total_bytes > 0
            && self.disk_free_bytes <= self.disk_total_bytes
    }

    pub fn pressure(&self, limits: &SchedulingConfig) -> Option<&'static str> {
        if !self.is_valid() {
            return None;
        }
        if u128::from(self.mem_used_bytes) * 100
            > u128::from(self.mem_total_bytes) * u128::from(limits.max_mem_usage_pct)
        {
            Some("memory")
        } else if u128::from(self.disk_free_bytes) * 100
            < u128::from(self.disk_total_bytes) * u128::from(limits.min_free_disk_pct)
        {
            Some("disk")
        } else {
            None
        }
    }
}

#[test]
fn worker_resources_round_trip_and_validate_capacity() {
    let json = serde_json::json!({
        "cpu_cores": 8, "cpu_usage_pct": 12.5,
        "mem_used_bytes": 4_294_967_296u64, "mem_total_bytes": 17_179_869_184u64,
        "disk_free_bytes": 109_951_162_777u64, "disk_total_bytes": 1_099_511_627_776u64,
    });
    let sample: WorkerResources = serde_json::from_value(json.clone()).unwrap();
    assert!(sample.is_valid());
    assert_eq!(serde_json::to_value(&sample).unwrap(), json);

    for (field, value) in [
        ("cpu_cores", serde_json::json!(0)),
        ("cpu_usage_pct", serde_json::json!(-1)),
        ("cpu_usage_pct", serde_json::json!(101)),
        ("mem_total_bytes", serde_json::json!(0)),
        ("mem_used_bytes", serde_json::json!(u64::MAX)),
        ("disk_total_bytes", serde_json::json!(0)),
        ("disk_free_bytes", serde_json::json!(u64::MAX)),
    ] {
        let mut invalid = json.clone();
        invalid[field] = value;
        assert!(
            !serde_json::from_value::<WorkerResources>(invalid)
                .unwrap()
                .is_valid(),
            "{field}"
        );
    }
    let mut without_cpu = json;
    without_cpu.as_object_mut().unwrap().remove("cpu_usage_pct");
    let without_cpu: WorkerResources = serde_json::from_value(without_cpu).unwrap();
    assert_eq!(without_cpu.cpu_usage_pct, None);
    assert!(without_cpu.is_valid());
    assert!(
        !WorkerResources {
            cpu_usage_pct: Some(f32::NAN),
            ..sample
        }
        .is_valid()
    );
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerInfo {
    #[serde(flatten)]
    pub registration: WorkerRegistration,
    pub active_run_id: Option<Uuid>,
    pub last_heartbeat_at: i64,
    pub status: WorkerStatus,
    pub resources: Option<WorkerResources>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntakeEvent {
    pub source: IntakeSourceKind,
    pub repo: String,
    pub external_id: Option<String>,
    pub title: String,
    pub detail: String,
    pub affected_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntakeDecision {
    pub fingerprint: String,
    pub occurrences: u64,
    pub actionability_score: u8,
    pub last_run_id: Option<Uuid>,
    pub queued: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewStats {
    pub turns: u64,
    pub blocks: u64,
    pub block_rate: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreStats {
    pub completed: u64,
    pub passed: u64,
    pub pass_rate: f64,
    pub pass_at_one: f64,
    pub avg_repairs: f64,
    pub avg_review_fixes: f64,
    pub total_usage: UsageMetrics,
    pub builder_cost_usd: f64,
    pub reviewer_cost_usd: f64,
    pub reviewers: BTreeMap<ReviewRole, ReviewStats>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnRole {
    Builder,
    Reviewer(ReviewRole),
}

impl NewRun {
    pub fn new(
        repo: impl Into<String>,
        task: impl Into<String>,
        blueprint: BlueprintKind,
        risk_tier: RiskTier,
        builder: AgentCli,
    ) -> Self {
        let run_id = Uuid::new_v4();
        Self {
            run_id,
            repo: repo.into(),
            task: task.into(),
            blueprint,
            risk_tier,
            builder,
            required_tags: Vec::new(),
            worktree_key: run_id.to_string(),
            max_attempts: 1,
            options: RunOptions::default(),
            issue: None,
        }
    }
}

impl IntakeEvent {
    pub fn fingerprint(&self) -> String {
        let id = self
            .external_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        let identity = match id {
            Some(id) => ("id", id, ""),
            None => (
                "title",
                self.title.trim(),
                self.affected_path.as_deref().unwrap_or("").trim(),
            ),
        };
        // JSON tuple boundaries prevent collisions between concatenated field values.
        let key = serde_json::json!([self.source, self.repo, identity]);
        crate::sha256(key.to_string().as_bytes())
    }

    pub fn actionability_score(&self) -> u8 {
        let present = |s: &str| u8::from(!s.trim().is_empty());
        30 * present(&self.title)
            + 30 * present(&self.detail)
            + 25 * present(self.affected_path.as_deref().unwrap_or(""))
            + 15 * present(self.external_id.as_deref().unwrap_or(""))
    }
}

/// Blocking coordinator persistence. Use a blocking executor from async request handlers.
/// Timestamps are UTC Unix seconds. A lease token fences every attempt's worker writes.
/// Cached usage record extracted from a Factory run transcript.
#[derive(Debug, Clone)]
pub struct TranscriptUsageRecord {
    pub turn_id: Uuid,
    pub run_id: Uuid,
    pub repo: String,
    pub worker_id: String,
    pub cli: AgentCli,
    pub model: String,
    pub effort: Option<String>,
    pub cost_usd: f64,
    /// Raw inputs for historical repricing, independent of the run's recorded cost.
    pub reported_cost_usd: Option<f64>,
    pub cache_creation_1h_tokens: u64,
    pub speed: Option<String>,
    pub cache_savings_usd: f64,
    pub fast_usd: f64,
    pub ultrafast_usd: f64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub transcript_sha256: String,
    pub created_at: Option<i64>,
}

pub trait StateStore: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;
    fn enqueue(&self, run: &NewRun) -> Result<(), Self::Error>;
    fn get_run(&self, run_id: Uuid) -> Result<Option<RunRecord>, Self::Error>;
    fn list_runs(
        &self,
        repo: Option<&str>,
        status: Option<RunStatus>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<RunRecord>, Self::Error>;
    fn get_latest_by_repo(&self) -> Result<Vec<RunRecord>, Self::Error>;
    fn cancel_run(&self, run_id: Uuid) -> Result<bool, Self::Error>;
    fn append_event(
        &self,
        lease: &Lease,
        phase: RunPhase,
        message: &str,
    ) -> Result<(), Self::Error>;
    fn events(&self, run_id: Uuid) -> Result<Vec<RunEvent>, Self::Error>;
    fn record_turn(
        &self,
        lease: &Lease,
        turn: &Turn,
        findings: &[StructuredFinding],
    ) -> Result<(), Self::Error>;
    fn record_transcript_usage(
        &self,
        _record: &TranscriptUsageRecord,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }
    fn turns(&self, run_id: Uuid) -> Result<Vec<Turn>, Self::Error>;
    fn findings(
        &self,
        repo: Option<&str>,
        run_id: Option<Uuid>,
        severity: Option<FindingSeverity>,
        limit: u32,
    ) -> Result<Vec<StoredFinding>, Self::Error>;
    fn complete_run(
        &self,
        lease: &Lease,
        status: RunStatus,
        proof: Option<&ProofPacket>,
    ) -> Result<(), Self::Error>;
    /// Validate the lease and proof, record every turn and its findings, then complete the run,
    /// all in one transaction: a rejected completion leaves turns, findings and totals untouched.
    fn complete_run_with_turns(
        &self,
        lease: &Lease,
        status: RunStatus,
        proof: Option<&ProofPacket>,
        turns: &[(Turn, Vec<StructuredFinding>)],
    ) -> Result<(), Self::Error>;

    fn put_artifact(&self, media_type: &str, bytes: &[u8]) -> Result<String, Self::Error>;
    fn get_artifact(&self, sha256: &str) -> Result<Option<Artifact>, Self::Error>;
    /// Keys must include repository, commit, scanner version and policy digest.
    fn cache_clean_check(&self, key: &str) -> Result<(), Self::Error>;
    fn has_clean_check(&self, key: &str) -> Result<bool, Self::Error>;
    fn register_worker(&self, worker: &WorkerRegistration) -> Result<(), Self::Error>;
    /// Register a worker that acquires only locally requested runs.
    fn register_local_worker(&self, worker: &WorkerRegistration) -> Result<(), Self::Error> {
        self.register_worker(worker)
    }
    fn heartbeat(
        &self,
        worker_id: &str,
        resources: Option<&WorkerResources>,
    ) -> Result<(), Self::Error>;
    fn workers(
        &self,
        stale_after_sec: u32,
        offline_after_sec: u32,
    ) -> Result<Vec<WorkerInfo>, Self::Error>;
    fn claim_next_run(
        &self,
        worker_id: &str,
        worker_tags: &[String],
        lease_ttl_sec: u32,
    ) -> Result<Option<ClaimedRun>, Self::Error>;
    /// Claim a specific queued run under the same capacity, tag and worktree checks.
    fn acquire_lease(
        &self,
        run_id: Uuid,
        worker_id: &str,
        lease_ttl_sec: u32,
    ) -> Result<Option<Lease>, Self::Error>;
    /// Record or resume a local request and claim it without exposing it to competing pull workers.
    fn start_local_attempt(
        &self,
        run: &NewRun,
        worker: &str,
        ttl: u32,
        resume: bool,
    ) -> Result<Lease, Self::Error>;
    fn renew_lease(&self, lease: &Lease, ttl_sec: u32) -> Result<Lease, Self::Error>;
    /// Abandon an owned attempt and apply the same retry policy as expiration.
    fn release_lease(&self, lease: &Lease) -> Result<(), Self::Error>;
    fn reap_expired_leases(&self) -> Result<u64, Self::Error>;

    /// Deduplicate and optionally enqueue in a single transaction.
    fn record_intake(
        &self,
        event: &IntakeEvent,
        candidate: Option<&NewRun>,
    ) -> Result<IntakeDecision, Self::Error>;
    fn get_stats(&self, repo: Option<&str>, days: u32) -> Result<StoreStats, Self::Error>;
    fn top_recurring_block_findings(
        &self,
        repo: Option<&str>,
        days: u32,
        limit: u32,
    ) -> Result<Vec<RecurringFinding>, Self::Error>;
}

pub const DELIVERY_CAPABILITY: &str = "delivery-v1";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryAction {
    Inspect,
    Prepare(Box<ProofPacket>),
    Request { commit: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DeliveryIntent {
    pub proof: ProofPacket,
    pub requested: bool,
}
