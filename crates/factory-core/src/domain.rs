use crate::BuilderRouting;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlueprintKind {
    Bugfix,
    Feature,
    Security,
    Gc,
    Compact,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlueprintStep {
    Hydrate,
    Repro,
    Implement,
    SecurityRegression,
    Patch,
    DriftScan,
    MinimalFix,
    AnalyzeRecurringFindings,
    GenerateLinterRule,
    Verify,
    Holdout,
    Seal,
    Review,
    CommitDraftPr,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Pass,
    Block,
    FailVerify,
    FailRepro,
    FailTreeMutated,
    FailBranchDrift,
    NoChanges,
    InfraError,
    Interrupted,
    Error,
    BudgetExceeded,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunPhase {
    Queued,
    WorktreeReady,
    Hydrating,
    Reproducing,
    Building,
    Verifying,
    Repairing,
    Holdout,
    Reviewing,
    ReviewFixing,
    Sealing,
    Committed,
    PrOpened,
    Done,
    Failed,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewRole {
    Change,
    Security,
    Qa,
    Design,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ReviewVerdict {
    Pass,
    Block,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum FindingSeverity {
    Block,
    Nit,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskTier {
    T0,
    T1,
    T2,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMode {
    Strict,
    Disabled,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitHost {
    Github,
    Gitlab,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildClass {
    Light,
    HeavyRust,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentCli {
    Codex,
    Claude,
    #[serde(alias = "agy")]
    Antigravity,
}

impl AgentCli {
    pub const ALL: [Self; 3] = [Self::Codex, Self::Claude, Self::Antigravity];

    pub const fn binary(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Antigravity => "agy",
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkerStatus {
    Online,
    Stale,
    Offline,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntakeSourceKind {
    Sentry,
    Coolify,
    Github,
    Gitlab,
    Generic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlueprintPlan {
    pub kind: BlueprintKind,
    /// Linear DAG in topological order. Each step depends on its predecessor.
    pub steps: &'static [BlueprintStep],
}

impl BlueprintPlan {
    pub fn new(kind: BlueprintKind) -> Self {
        use BlueprintStep::*;
        let steps: &[_] = match kind {
            BlueprintKind::Bugfix => &[
                Hydrate,
                Repro,
                Implement,
                Verify,
                Holdout,
                Seal,
                Review,
                CommitDraftPr,
            ],
            BlueprintKind::Feature => &[
                Hydrate,
                Implement,
                Verify,
                Holdout,
                Seal,
                Review,
                CommitDraftPr,
            ],
            BlueprintKind::Security => &[
                Hydrate,
                SecurityRegression,
                Patch,
                Verify,
                Holdout,
                Seal,
                Review,
                CommitDraftPr,
            ],
            BlueprintKind::Gc => &[
                Hydrate,
                DriftScan,
                MinimalFix,
                Verify,
                Seal,
                Review,
                CommitDraftPr,
            ],
            BlueprintKind::Compact => &[
                AnalyzeRecurringFindings,
                GenerateLinterRule,
                Verify,
                Seal,
                Review,
                CommitDraftPr,
            ],
        };
        Self { kind, steps }
    }
}

impl RunStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}
pub const ACCOUNT_EVENT_PREFIX: &str = "provider account ";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProofPacket {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_attempts: Vec<crate::VerificationAttempt>,
    pub run_id: Uuid,
    pub repo: String,
    pub blueprint: BlueprintKind,
    pub risk_tier: RiskTier,
    pub status: RunStatus,
    pub branch: Option<String>,
    pub base_sha: Option<String>,
    pub verified_tree_sha: Option<String>,
    pub commit_sha: Option<String>,
    pub pr_url: Option<String>,
    pub repro: ReproProof,
    pub verify: VerifySummary,
    pub holdout: HoldoutSummary,
    pub review: ReviewSummary,
    pub cost: CostSummary,
    pub diff_stat: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_events: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builder_routing: Option<BuilderRouting>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReproProof {
    pub required: bool,
    pub base_failed: Option<bool>,
    pub patched_passed: Option<bool>,
    pub test_command: Option<String>,
    pub excerpt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifySummary {
    pub ok: bool,
    pub mode: String,
    pub tamper_ok: bool,
    pub secrets_ok: bool,
    pub steps: Vec<StepSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepSummary {
    pub name: String,
    pub ok: bool,
    pub duration_ms: u64,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HoldoutSummary {
    pub ok: bool,
    pub skipped: bool,
    pub infra_error: bool,
    pub status: String,
    pub duration_ms: u64,
    pub symptom_summary: Option<String>,
    pub evidence: Vec<EvidenceItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceItem {
    pub filename: String,
    pub media_type: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewSummary {
    pub ok: bool,
    pub results: Vec<ReviewerSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewerSummary {
    pub role: ReviewRole,
    pub cli: AgentCli,
    pub review: Option<crate::StructuredReview>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostSummary {
    pub total_usd: f64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub budget_usd: Option<f64>,
}
