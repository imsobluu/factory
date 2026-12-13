export type BlueprintKind = 'bugfix' | 'feature' | 'security' | 'gc' | 'compact';
export type RiskTier = 't0' | 't1' | 't2';
export type AgentCli = 'codex' | 'claude' | 'antigravity';
export type GitHost = 'github' | 'gitlab';
export type BuildClass = 'light' | 'heavy-rust';
export type RunStatus =
  | 'queued' | 'running' | 'pass' | 'block' | 'fail_verify' | 'fail_repro'
  | 'fail_tree_mutated' | 'fail_branch_drift' | 'no_changes' | 'infra_error'
  | 'interrupted' | 'error' | 'budget_exceeded';
export type RunPhase =
  | 'queued' | 'worktree_ready' | 'hydrating' | 'reproducing' | 'building'
  | 'verifying' | 'repairing' | 'holdout' | 'reviewing' | 'review_fixing'
  | 'sealing' | 'committed' | 'pr_opened' | 'done' | 'failed';
export type ReviewRole = 'change' | 'security' | 'qa' | 'design';
export type ReviewVerdict = 'PASS' | 'BLOCK';
export type FindingSeverity = 'BLOCK' | 'NIT';
export type WorkerStatus = 'online' | 'stale' | 'offline';

export interface Health {
  ok: boolean;
  version: string;
  mode: string;
  uptime_sec: number;
  db_backend: string;
  build_id: string;
  drain_supported: boolean;
  update_trigger_supported?: boolean;
  draining: boolean;
  drained: boolean;
}

export interface ConfigCatalog {
  toml: string;
  etag: string | null;
}

export type ActiveView = 'runs' | 'new-run' | 'issues' | 'fleet' | 'compaction' | 'usage' | 'config' | 'settings';

export interface EditableConfig extends ConfigCatalog {
  writable: boolean;
}

export interface ConfigDiagnostic {
  message: string;
  field?: string;
  line?: number;
  column?: number;
}

export interface ConfigValidation {
  valid: boolean;
  errors: ConfigDiagnostic[];
}

export interface Status {
  coordinator_build_id?: string;
  target_version?: string | null;
  repos: RepoStatus[];
  active_runs: number;
  queued_runs: number;
  workers_online: number;
}

export interface RepoStatus {
  name: string;
  checkout: {
    branch: string | null;
    dirty: boolean | null;
    checks: 'verify.sh' | 'auto' | null;
    holdout_ready: boolean;
    worktrees: number | null;
  } | null;
  host: GitHost;
  public: boolean;
  default_branch: string;
  build_class: BuildClass;
  risk_tier: RiskTier;
  required_tags: string[];
  latest_run_id: string | null;
  latest_status: RunStatus | null;
  latest_phase: RunPhase | null;
  latest_updated_at: number | null;
}

export interface WorkerResources {
  cpu_cores: number;
  cpu_usage_pct?: number | null;
  mem_used_bytes: number;
  mem_total_bytes: number;
  disk_free_bytes: number;
  disk_total_bytes: number;
}

export interface Worker {
  worker_id: string;
  build_id?: string | null;
  label: string;
  os: string;
  arch: string;
  tags: string[];
  max_concurrency: number;
  t3_environment_id: string | null;
  status: WorkerStatus;
  active_run_id: string | null;
  last_heartbeat_at: number | null;
  resources?: WorkerResources | null;
  host_group?: string | null;
  resource_pressure?: { worker_id: string; resource: 'memory' | 'disk' } | null;
  device_id: string | null;
  role: string | null;
  configured: boolean;
  registered: boolean;
}

export interface RecurringFinding {
  file: string;
  title: string;
  occurrences: number;
}

export interface RecurringFindingView extends RecurringFinding {
  repo: string | null;
  message: string;
  count: number;
  locations: string[];
  sample_file: string;
  role?: ReviewRole;
  rule?: string;
}

export interface ExecutionOptions {
  base?: string | null;
  branch?: string | null;
  reviewer_cli?: AgentCli | null;
  model?: string | null;
  effort?: string | null;
  max_repairs?: number | null;
  max_review_fixes?: number | null;
  timeout_sec?: number | null;
  skip_holdout?: boolean;
  no_gate?: boolean;
  no_commit?: boolean;
  no_hydrate?: boolean;
  no_proxy?: boolean;
  full?: boolean;
  ui?: boolean;
  no_ui?: boolean;
  compact_findings?: RecurringFinding[];
}

export interface EnqueuePayload {
  repo: string;
  task?: string;
  issue?: string | number | null;
  blueprint?: BlueprintKind;
  risk_tier?: RiskTier;
  builder?: AgentCli;
  draft_pr?: boolean;
  required_tags?: string[];
  max_attempts?: number;
  max_budget_usd?: number | null;
  execution?: ExecutionOptions;
}

export interface PlanResponse {
  run_id: string;
  repo: string;
  task: string;
  blueprint: BlueprintKind;
  risk_tier: RiskTier;
  builder: AgentCli;
  required_tags: string[];
  worktree_key: string;
  max_attempts: number;
  options: {
    draft_pr: boolean;
    allow_config_edit: boolean;
    unsafe_no_sandbox: boolean;
    budget: { max_budget_usd: number | null };
    execution: ExecutionOptions;
    builder_route?: { name: string | null };
  };
  issue: string | number | null;
}

export interface Usage {
  cost_usd: number;
  input_tokens: number;
  cached_input_tokens?: number;
  output_tokens: number;
}

export type UsageWindow = '24h' | '7d' | '30d' | '90d';
export type UsageMetric = 'cost' | 'tokens';
export type UsageTab = UsageMetric | 'limits';
export type UsageProvider = AgentCli | '';
export type UsageProviderFilter = UsageProvider | readonly AgentCli[];

export interface UsageTotals {
  total_usd: number;
  input_usd?: number;
  cache_read_usd?: number;
  cache_write_usd?: number;
  output_usd?: number;
  speed_premium_usd?: number;
  unpriced_records?: number;
  unpriced_tokens?: number;
  t3_records?: number;
  reasoning_tokens?: number;
  input_tokens: number;
  cached_input_tokens: number;
  cache_write_tokens?: number;
  output_tokens: number;
  cache_hit_rate_pct: number;
  cache_savings_usd?: number;
  fast_usd?: number;
  ultrafast_usd?: number;
  run_count: number;
  turn_count: number;
}

export type UsageBucket = UsageTotals & {
  start_at: number;
  cost_by_provider?: Partial<Record<AgentCli, number>>;
  tokens_by_provider?: Partial<Record<AgentCli, number>>;
};
export type UsageGroup = UsageTotals & {
  name: string | null;
  provider?: AgentCli;
  account_id?: string;
  accent_color?: string;
  buckets?: UsageBucket[];
};
export interface UsageAccount {
  account_id: string;
  name: string | null;
  provider: AgentCli;
  accent_color?: string;
}

export interface UsagePriceOverride {
  input_cost_per_million_tokens: number;
  output_cost_per_million_tokens: number;
  cache_read_cost_per_million_tokens?: number;
  cache_write_cost_per_million_tokens?: number;
}

export interface UsagePricingSettings {
  usage_price_overrides: Record<string, UsagePriceOverride>;
  usage_model_aliases: Record<string, string>;
}

export interface UsagePricing {
  status: 'fresh' | 'stale' | 'unavailable';
  fetched_at: number | null;
  known_models: number;
  source: string;
  settings: UsagePricingSettings;
}

export interface UsageReport {
  managed_only?: boolean;
  pricing?: UsagePricing;
  t3_synced_at?: number | null;
  window: UsageWindow | 'all';
  start_at: number | null;
  end_at: number;
  bucket_seconds: number;
  totals: UsageTotals;
  buckets: UsageBucket[];
  accounts?: UsageAccount[];
  breakdowns: Record<'provider' | 'model' | 'repo' | 'worker', UsageGroup[]> & { account?: (UsageAccount & UsageTotals)[] };
}

export interface RateLimit {
  remaining: number;
  limit: number | null;
  reset_at: number | null;
}

export type PlanWindowKind = 'session' | 'weekly' | 'monthly' | 'other';

export interface PlanUsageWindow {
  id: string;
  kind: PlanWindowKind;
  label: string;
  used_percent: number;
  window_duration_mins: number | null;
  resets_at: number | null;
}

export interface ResetCredits {
  available_count: number;
  next_credit_id?: string;
  next_expires_at?: number;
  options?: {
    credit_id: string;
    label: string;
    description: string;
    available_count: number;
    expires_at?: number;
  }[];
}

export type ResetResult = 'reset' | 'nothing_to_reset' | 'no_credit' | 'already_redeemed' | 'cooldown' | 'unavailable';

export interface ProviderPlanLimits {
  reset_credits?: ResetCredits | null;
  monthly_zero_cap?: boolean;
  provider: AgentCli;
  instance_id: string;
  plan_type: string | null;
  checked_at: number;
  windows: PlanUsageWindow[];
  error: string | null;
}

export interface ManagedLimits extends ProviderInstanceSummary {
  plan_limits?: ProviderPlanLimits | null;
  rate_limits?: { observed_at: number; requests: RateLimit | null; tokens: RateLimit | null } | null;
}

export interface LimitsReport {
  managed_only?: boolean;
  sampled_at: number;
  provider_instances: ManagedLimits[];
  active_runs: { run_id: string; repo: string; worker_id: string; spent_usd: number; cap_usd: number | null }[];
  burn: { cost_24h_usd: number; cost_7d_usd: number };
}

export type IssueListState = 'open' | 'closed' | 'all';
export type IssueListSort = 'updated' | 'created';
export type IssueTrackerKind = 'github' | 'gitlab';

export interface IssueActor {
  login: string;
  avatar_url: string | null;
}

export interface IssueLabel {
  name: string;
  color: string | null;
}

export interface IssueItem {
  repo: string;
  tracker: IssueTrackerKind;
  host: string;
  scope: string;
  number: number;
  display_key: string;
  title: string;
  state: 'open' | 'closed';
  url: string;
  body?: string;
  author: IssueActor | null;
  assignees: IssueActor[];
  labels: IssueLabel[];
  comment_count: number;
  created_at: string;
  updated_at: string;
}

export interface IssueTrackerSummary {
  tracker: IssueTrackerKind;
  host: string;
  repo_count: number;
  configured: boolean;
}

export interface IssueRepoError {
  repo: string;
  tracker: IssueTrackerKind;
  host: string;
  message: string;
}

export interface IssuesResponse {
  fetched_at: number;
  trackers: IssueTrackerSummary[];
  issues: IssueItem[];
  errors: IssueRepoError[];
}

export interface IssueComment {
  id: string;
  author: IssueActor | null;
  body: string;
  created_at: string;
  url: string | null;
}

export interface IssueTimelineEvent {
  id: string;
  kind: string;
  actor: IssueActor | null;
  text: string;
  link_label?: string | null;
  link_url?: string | null;
  created_at: string;
}

export interface IssueDetail extends IssueItem {
  body: string;
  comments: IssueComment[];
  events?: IssueTimelineEvent[];
}

export interface RunSummary extends PlanResponse, Usage {
  status: RunStatus;
  phase: RunPhase;
  attempts: number;
  repairs: number;
  assigned_worker_id: string | null;
  created_at: number;
  updated_at: number;
  verified_tree_sha: string | null;
  proof_packet: ProofPacketBody | null;
  usage: Usage;
  worker_id: string | null;
  draft_pr: boolean;
  branch: string | null;
  retry_after?: number | null;
}

export interface RunDetail extends RunSummary {
  events: Event[];
  turns: Turn[];
  findings: Finding[];
}

export interface Event {
  sequence: number;
  run_id: string;
  phase: RunPhase;
  message: string;
  created_at: number;
  kind?: string;
}

export interface StreamEvent {
  type: string;
  data: Record<string, unknown>;
}

export interface Turn extends Usage {
  turn_id: string;
  account_id?: string | null;
  role: string;
  cli: AgentCli;
  model: string;
  effort: string | null;
  verdict: ReviewVerdict | null;
  usage: Usage;
  duration_ms?: number;
  status?: string;
}

export interface StructuredFinding {
  severity: FindingSeverity;
  file: string;
  line: number;
  title: string;
  detail: string;
}

export interface Finding extends StructuredFinding {
  run_id: string;
  turn_id: string;
  repo: string | null;
  role: string | null;
  message: string;
  description: string;
  rule?: string;
  suggestion?: string;
}

export interface StructuredReview {
  verdict: ReviewVerdict;
  summary: string;
  findings: StructuredFinding[];
}

export interface ReviewerSummary extends Partial<StructuredReview> {
  role: ReviewRole;
  cli: AgentCli;
  review: StructuredReview | null;
  error: string | null;
  label?: string;
  model?: string;
  duration_ms?: number;
}

export interface EvidenceItem {
  filename: string;
  media_type: string;
  sha256: string;
  mime_type?: string;
  size_bytes?: number;
  caption?: string;
}

export interface ProofPacketBody {
  verification_attempts?: { id: string; plan: { tree: string }; blockers: string[] }[];
  run_id: string;
  repo: string;
  blueprint: BlueprintKind;
  risk_tier: RiskTier;
  status: RunStatus;
  branch: string | null;
  base_sha: string | null;
  verified_tree_sha: string | null;
  commit_sha: string | null;
  pr_url: string | null;
  repro: {
    required: boolean;
    base_failed: boolean | null;
    patched_passed: boolean | null;
    test_command: string | null;
    excerpt: string | null;
  };
  verify: {
    ok: boolean;
    mode: string;
    tamper_ok: boolean;
    secrets_ok: boolean;
    steps: { name: string; ok: boolean; duration_ms: number; exit_code: number | null }[];
  };
  holdout: {
    ok: boolean;
    skipped: boolean;
    infra_error: boolean;
    status: string;
    duration_ms: number;
    symptom_summary: string | null;
    evidence: EvidenceItem[];
  };
  review: { ok: boolean; results: ReviewerSummary[] };
  cost: { total_usd: number; input_tokens: number; output_tokens: number; budget_usd: number | null };
  diff_stat: string;
  builder_routing?: {
    rule: string | null;
    cli: AgentCli;
    model: string | null;
    effort: string | null;
    repair_effort: string | null;
    fallback_from: AgentCli | null;
  };
}

export interface ProofPacket extends ProofPacketBody {
  finalized: boolean;
}

export interface Stats {
  repo: string | null;
  days: number;
  completed: number;
  passed: number;
  total_runs: number;
  pass_rate: number;
  pass_at_one: number;
  pass_at_1: number;
  avg_repairs: number;
  avg_review_fixes: number;
  total_usage: Usage;
  total_usd: number;
  total_cost_usd: number;
  builder_cost_usd: number;
  reviewer_cost_usd: number;
  cost_breakdown: Omit<Usage, 'cost_usd'> & { total_usd: number; builder_usd: number; reviewer_usd: number };
  reviewers: Partial<Record<ReviewRole, { turns: number; blocks: number; block_rate: number }>>;
  reviewer_block_rates: Partial<Record<ReviewRole, number>>;
  top_recurring_findings: RecurringFindingView[];
}

export interface FindingsResponse {
  findings: Finding[];
  recurring: RecurringFindingView[];
}

export interface CancelResponse {
  ok: true;
  run_id: string;
  cancelled: true;
}

export interface RunsQuery {
  repo?: string;
  status?: RunStatus;
  limit?: number;
  offset?: number;
}

export interface StatsQuery {
  repo?: string;
  days?: number;
}

export interface FindingsQuery extends StatsQuery {
  severity?: FindingSeverity;
  run_id?: string;
  limit?: number;
}

export type ProviderInstanceStatus = 'connected' | 'cooldown' | 'expired' | 'error' | 'disabled';

export interface ProviderInstanceSummary {
  id: string;
  provider: AgentCli;
  label: string;
  display_name?: string | null;
  accent_color?: string | null;
  auth_kind: 'oauth' | 'api_key';
  account_fingerprint?: string | null;
  display_identity?: string | null;
  priority: number;
  enabled: boolean;
  status: ProviderInstanceStatus;
  expires_at?: number | null;
  cooldown_until?: number | null;
  cooldown_remaining_sec?: number | null;
  last_error?: string | null;
  last_refreshed_at?: number | null;
  created_at: number;
  updated_at: number;
}

export interface UsageProfile {
  source: string;
  profile_id: string;
  provider: AgentCli;
  name: string;
  mode: 'auto' | 'manual' | 'unmapped';
  instance_id: string | null;
  suggested_instance_id: string | null;
  reason: 'identity' | 'name' | 'ambiguous' | 'unmatched' | 'shared' | 'conflict' | 'manual' | 'unmapped' | 'unavailable';
  last_seen_at: number;
  active: boolean;
  configured: boolean;
  shared: boolean;
  session_matching: boolean;
}

export type UsageProfileUpdate = Pick<UsageProfile, 'source' | 'profile_id'> & (
  | { mode: 'manual'; instance_id: string }
  | { mode: 'auto' | 'unmapped'; instance_id: null }
);

export interface ConnectApiKeyPayload {
  provider: AgentCli;
  label: string;
  api_key: string;
  base_url?: string;
  priority?: number;
  validate?: boolean;
}

export interface UpdateProviderPayload {
  label?: string;
  display_name?: string;
  accent_color?: string;
  priority?: number;
  enabled?: boolean;
}

export interface ProviderTestResponse {
  ok: boolean;
  message: string;
  provider: ProviderInstanceSummary;
}

export type ProviderAuthMethod = 'oauth_pkce' | 'oauth_device_code' | 'oauth_code_paste';

export type ProviderAuthFlowStatus =
  | 'pending_browser'
  | 'pending_device_code'
  | 'pending_code_paste'
  | 'completed'
  | 'failed'
  | 'expired';

export interface StartProviderAuthRequest {
  provider: AgentCli;
  method?: ProviderAuthMethod;
  label?: string;
  priority?: number;
  reconnect_instance_id?: string;
  callback_base_url?: string;
}

export interface CompleteProviderAuthRequest {
  code_or_url: string;
}

export interface ProviderAuthFlowSnapshot {
  flow_id: string;
  provider: AgentCli;
  method: ProviderAuthMethod;
  status: ProviderAuthFlowStatus;
  auth_url?: string | null;
  verification_uri?: string | null;
  user_code?: string | null;
  poll_interval_sec?: number | null;
  instructions?: string | null;
  expires_at: number;
  instance?: ProviderInstanceSummary | null;
  error?: string | null;
}

export interface ProviderModelInfo {
  id: string;
  display_name?: string | null;
  is_default?: boolean;
  supported_efforts?: string[];
  default_effort?: string | null;
}

export interface ProviderModelCatalog {
  provider: AgentCli;
  models: ProviderModelInfo[];
  updated_at: number;
}

export interface ProviderModelsResponse {
  providers: ProviderModelCatalog[];
}
