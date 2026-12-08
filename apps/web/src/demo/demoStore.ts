import { ApiError } from '../api/client';
import type {
  CancelResponse, ConfigCatalog, EnqueuePayload, Event, Finding, FindingsQuery, FindingsResponse,
  Health, PlanResponse, ProofPacket, RepoStatus, ReviewRole, ReviewerSummary,
  RunDetail, RunSummary, Stats, StatsQuery, Status, StructuredFinding, Turn, Usage, Worker,
  LimitsReport, UsageGroup, UsageProvider, UsageReport, UsageTotals, UsageWindow,
} from '../types/factory';

const repositories = {
  factory: { risk_tier: 't2', required_tags: ['rust'], host: 'github' },
  'example-desktop': { risk_tier: 't1', required_tags: ['os:macos', 'rust'], host: 'github' },
  'example-web': { risk_tier: 't2', required_tags: ['node'], host: 'github' },
  'example-service': { risk_tier: 't2', required_tags: ['rust'], host: 'gitlab' },
} satisfies Record<string, Pick<RepoStatus, 'risk_tier' | 'required_tags' | 'host'>>;

type DemoWorker = Pick<Worker,
  'worker_id' | 'label' | 'os' | 'arch' | 'tags' | 'status' | 'active_run_id' |
  'last_heartbeat_at' | 't3_environment_id' | 'build_id'>;
type DemoRun = Pick<RunSummary,
  'run_id' | 'repo' | 'blueprint' | 'risk_tier' | 'status' | 'phase' | 'branch' |
  'task' | 'issue' | 'worker_id' | 'cost_usd' | 'created_at' | 'updated_at'>;
type DemoEvent = Pick<Event, 'phase' | 'kind' | 'message'> & { timestamp: number };
type DemoTurn = Pick<Turn, 'role' | 'cli' | 'model' | 'duration_ms' | 'status'> &
  Usage & { turn_index: number };
type DemoFinding = Omit<StructuredFinding, 'title' | 'detail'> & {
  rule: string; message: string; suggestion: string;
};
type DemoDetail = DemoRun & { events: DemoEvent[]; turns: DemoTurn[]; findings: DemoFinding[] };
type DemoProof = Omit<ProofPacket, 'finalized' | 'verify' | 'holdout' | 'review'> & {
  verify: Omit<ProofPacket['verify'], 'steps'> & {
    steps: Omit<ProofPacket['verify']['steps'][number], 'exit_code'>[];
  };
  holdout: Omit<ProofPacket['holdout'], 'evidence'> & {
    evidence: (Omit<ProofPacket['holdout']['evidence'][number], 'media_type' | 'sha256'> & { mime_type: string })[];
  };
  review: { ok: boolean; results: (Omit<ReviewerSummary, 'review' | 'error' | 'findings'> & {
    findings: DemoFinding[];
  })[] };
};
type DemoStats = Pick<Stats,
  'total_runs' | 'pass_rate' | 'pass_at_1' | 'avg_repairs' | 'total_usd' | 'reviewer_block_rates'> & {
  top_recurring_findings: { repo: string; role: ReviewRole; rule: string; message: string; count: number; locations: string[] }[];
};

function buildDemoSvgDataUrl(title: string, subtitle: string, accentHex: string) {
  const svg = [
    '<svg xmlns="http://www.w3.org/2000/svg" width="760" height="420" viewBox="0 0 760 420">',
    '<rect width="760" height="420" fill="#0b0e14"/>',
    '<rect x="18" y="18" width="724" height="384" rx="8" fill="#10151e" stroke="#293242" stroke-width="1.5"/>',
    '<rect x="18" y="18" width="724" height="40" rx="8" fill="#161c27"/>',
    `<circle cx="40" cy="38" r="5" fill="${accentHex}"/>`,
    `<text x="58" y="42" fill="#edf2f7" font-family="monospace" font-size="13" font-weight="bold">${title}</text>`,
    `<text x="40" y="92" fill="#9aa5b4" font-family="monospace" font-size="12">${subtitle}</text>`,
    '<rect x="40" y="114" width="680" height="106" rx="6" fill="#090c11" stroke="#242c3a"/>',
    '<text x="58" y="144" fill="#4ade80" font-family="monospace" font-size="12">[PASS] sandbox policy denies ~/.ssh, ~/.aws, and sibling .env reads</text>',
    '<text x="58" y="170" fill="#4ade80" font-family="monospace" font-size="12">[PASS] sealed git tree SHA unchanged across verify + holdout + commit</text>',
    '<text x="58" y="196" fill="#7dd3fc" font-family="monospace" font-size="12">[INFO] evidence captured inside isolated holdout harness (port 19140)</text>',
    '<rect x="40" y="242" width="330" height="136" rx="6" fill="#0d1118" stroke="#242c3a"/>',
    '<text x="58" y="270" fill="#a1adbd" font-family="monospace" font-size="11">LATENCY P95</text>',
    '<text x="58" y="308" fill="#edf2f7" font-family="monospace" font-size="28" font-weight="bold">42.8 ms</text>',
    '<text x="58" y="340" fill="#4ade80" font-family="monospace" font-size="11">0 regressions vs baseline</text>',
    '<rect x="390" y="242" width="330" height="136" rx="6" fill="#0d1118" stroke="#242c3a"/>',
    '<text x="408" y="270" fill="#a1adbd" font-family="monospace" font-size="11">VERIFY INVARIANTS</text>',
    '<text x="408" y="308" fill="#4ade80" font-family="monospace" font-size="28" font-weight="bold">6 / 6 OK</text>',
    '<text x="408" y="340" fill="#9aa5b4" font-family="monospace" font-size="11">tamper: clean · gitleaks: 0 hits</text>',
    '</svg>',
  ].join('');
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
}

const demoBuildId = '83e7a42bd214f04926389ea145eb23c65881a500';

function createDemoFixtures() {
  const now = Date.now();
  const ago = (sec: number) => Math.floor(now / 1000) - sec;

  const workers: DemoWorker[] = [
    {
      worker_id: 'macbook-pro',
      build_id: demoBuildId,
      label: 'Workstation-macOS',
      os: 'macos',
      arch: 'arm64',
      tags: ['os:macos', 'arch:arm64', 'rust', 'node', 'python', 'playwright'],
      status: 'online',
      active_run_id: 'run_01jfd9desktop01',
      last_heartbeat_at: ago(8),
      t3_environment_id: '00000000-0000-4000-8000-000000000001',
    },
    {
      worker_id: 'linux-workstation',
      build_id: '5a31c70db421043f8a26fe133145482d92c1b600',
      label: 'Workstation-Linux',
      os: 'linux',
      arch: 'x86_64',
      tags: ['os:linux', 'rust', 'heavy-rust', 'intermittent'],
      status: 'stale',
      active_run_id: null,
      last_heartbeat_at: ago(215),
      t3_environment_id: '00000000-0000-4000-8000-000000000002',
    },
    {
      worker_id: 'windows-laptop',
      build_id: null,
      label: 'Laptop-Windows',
      os: 'windows',
      arch: 'x86_64',
      tags: ['os:windows', 'node', 'intermittent'],
      status: 'offline',
      active_run_id: null,
      last_heartbeat_at: ago(7400),
      t3_environment_id: '00000000-0000-4000-8000-000000000003',
    },
  ];

  const runs: DemoRun[] = [
    {
      run_id: 'run_01jfd8factory01',
      repo: 'factory',
      blueprint: 'bugfix',
      risk_tier: 't2',
      status: 'pass',
      phase: 'done',
      branch: 'factory/bugfix/lease-reaper-race',
      task: 'Prevent TTL lease reaper from re-queuing active runs when heartbeat arrives within grace window',
      issue: 18,
      worker_id: 'macbook-pro',
      cost_usd: 0.41,
      created_at: ago(2400),
      updated_at: ago(1900),
    },
    {
      run_id: 'run_01jfd9desktop01',
      repo: 'example-desktop',
      blueprint: 'feature',
      risk_tier: 't1',
      status: 'running',
      phase: 'verifying',
      branch: 'factory/feature/menu-health-poll',
      task: 'Add exponential backoff to background container health probe without blocking macOS tao event loop',
      issue: 42,
      worker_id: 'macbook-pro',
      cost_usd: 0.19,
      created_at: ago(180),
      updated_at: ago(6),
    },
    {
      run_id: 'run_01jfd7websec01',
      repo: 'example-web',
      blueprint: 'security',
      risk_tier: 't2',
      status: 'block',
      phase: 'done',
      branch: 'factory/security/idempotency-minor-units',
      task: 'Enforce strict integer minor-unit rounding and tenant-scoped idempotency key lookup in settlement API',
      issue: 114,
      worker_id: 'linux-workstation',
      cost_usd: 0.67,
      created_at: ago(5400),
      updated_at: ago(4600),
    },
    {
      run_id: 'run_01jfd6service01',
      repo: 'example-service',
      blueprint: 'gc',
      risk_tier: 't2',
      status: 'queued',
      phase: 'queued',
      branch: 'factory/gc/symlink-guard-audit',
      task: 'Audit upload extractor for symlink traversal and remove dead OpenCV 4 fallback flags',
      issue: null,
      worker_id: null,
      cost_usd: 0,
      created_at: ago(95),
      updated_at: ago(95),
    },
  ];

  const proofs = {
    run_01jfd8factory01: {
      run_id: 'run_01jfd8factory01',
      repo: 'factory',
      blueprint: 'bugfix',
      risk_tier: 't2',
      status: 'pass',
      branch: 'factory/bugfix/lease-reaper-race',
      base_sha: 'e81dd3c4f1907a2c88b2',
      verified_tree_sha: '9a4b71e20c5d883f1a90',
      commit_sha: '4d20f91a66c1b308e447',
      pr_url: 'https://github.com/imsobluu/factory/pull/19',
      repro: {
        required: true,
        base_failed: true,
        patched_passed: true,
        test_command: 'cargo test -p factory-store lease_reaper_respects_grace_window -- --nocapture',
        excerpt:
          'BASE_SHA (e81dd3c4): FAILED — assertion `left == right` failed: run was requeued while heartbeat lease had 4s remaining\nPATCHED  (4d20f91a): ok. 1 passed; 0 failed; finished in 0.14s',
      },
      verify: {
        ok: true,
        mode: 'scripts/verify.sh',
        tamper_ok: true,
        secrets_ok: true,
        steps: [
          { name: 'cargo fmt --check', ok: true, duration_ms: 480 },
          { name: 'cargo clippy -D warnings', ok: true, duration_ms: 8920 },
          { name: 'cargo test --workspace', ok: true, duration_ms: 14350 },
          { name: 'gitleaks --redact', ok: true, duration_ms: 610 },
        ],
      },
      holdout: {
        ok: true,
        skipped: false,
        infra_error: false,
        status: 'pass',
        duration_ms: 6240,
        symptom_summary: null,
        evidence: [
          {
            filename: 'holdout-seatbelt-summary.svg',
            mime_type: 'image/svg+xml',
            size_bytes: 2840,
            caption: 'Seatbelt + Tree Seal Holdout Matrix',
            demo_data_url: buildDemoSvgDataUrl(
              'HOLDOUT HARNESS · factory',
              'run_01jfd8factory01 · Lease Reaper Concurrency &amp; Seatbelt Check',
              '#4ade80'
            ),
          },
          {
            filename: 'holdout-lease-race.log',
            mime_type: 'text/plain',
            size_bytes: 1120,
            caption: 'Sanitized holdout runner trace',
            demo_text: [
              'FACTORY_REPO_NAME=factory',
              'FACTORY_PORT_BASE=19140',
              '[00:00.12] spawned coordinator on 127.0.0.1:19140 (sqlite WAL)',
              '[00:01.04] worker-a claimed run_sim_01 (lease_ttl_sec=2)',
              '[00:02.60] worker-a renewed heartbeat inside 2s lease + grace window',
              '[00:03.20] lease reaper tick -> 0 false evictions (PASS)',
              '[00:06.24] holdout exit code: 0 (PASS)',
            ].join('\n'),
          },
        ],
      },
      review: {
        ok: true,
        results: [
          {
            role: 'change',
            label: 'Change Reviewer',
            cli: 'claude',
            model: 'claude-sonnet-4',
            verdict: 'PASS',
            duration_ms: 14200,
            summary: 'Atomic SQLite lease renewal predicate cleanly closes the TOCTOU gap without altering claim throughput.',
            findings: [
              {
                severity: 'NIT',
                file: 'crates/factory-store/src/leases.rs',
                line: 142,
                rule: 'clarity',
                message: 'Consider documenting why lease_expires_at comparison uses strictly `<` rather than `<=` in the SQL comment.',
                suggestion: 'Add a 1-line SQL comment referencing boundary inclusivity.',
              },
            ],
          },
          {
            role: 'security',
            label: 'Security Reviewer',
            cli: 'codex',
            model: 'gpt-5',
            verdict: 'PASS',
            duration_ms: 16800,
            summary: 'No credential exposure, parameterized SQLite bindings preserved, and no unsafe blocks introduced.',
            findings: [],
          },
          {
            role: 'qa',
            label: 'QA Reviewer',
            cli: 'claude',
            model: 'claude-sonnet-4',
            verdict: 'PASS',
            duration_ms: 11400,
            summary: 'Repro test deterministically fails on base_sha and passes after patch with zero flaky sleeps.',
            findings: [],
          },
        ],
      },
      cost: {
        total_usd: 0.41,
        input_tokens: 48200,
        output_tokens: 7940,
        budget_usd: 2.5,
      },
      diff_stat: [
        ' crates/factory-store/src/leases.rs        | 24 ++++++++++++++++--------',
        ' crates/factory-store/tests/lease_race.rs  | 58 ++++++++++++++++++++++++++++++++++++++++++++++++++++++++++',
        ' 2 files changed, 74 insertions(+), 8 deletions(-)',
      ].join('\n'),
    },

    run_01jfd9desktop01: {
      run_id: 'run_01jfd9desktop01',
      repo: 'example-desktop',
      blueprint: 'feature',
      risk_tier: 't1',
      status: 'running',
      branch: 'factory/feature/menu-health-poll',
      base_sha: 'b192c40e881a',
      verified_tree_sha: null,
      commit_sha: null,
      pr_url: null,
      repro: { required: false, base_failed: null, patched_passed: null, test_command: null, excerpt: null },
      verify: {
        ok: false,
        mode: 'scripts/verify.sh',
        tamper_ok: true,
        secrets_ok: true,
        steps: [
          { name: 'cargo fmt --check', ok: true, duration_ms: 390 },
          { name: 'cargo clippy -D warnings', ok: true, duration_ms: 6100 },
        ],
      },
      holdout: { ok: false, skipped: false, infra_error: false, status: 'pending', duration_ms: 0, symptom_summary: null, evidence: [] },
      review: { ok: false, results: [] },
      cost: { total_usd: 0.19, input_tokens: 21400, output_tokens: 3820, budget_usd: 1.5 },
      diff_stat: ' src/control.rs | 34 +++++++++++++++++++++++++++++-----\n 1 file changed, 29 insertions(+), 5 deletions(-)',
    },

    run_01jfd7websec01: {
      run_id: 'run_01jfd7websec01',
      repo: 'example-web',
      blueprint: 'security',
      risk_tier: 't2',
      status: 'block',
      branch: 'factory/security/idempotency-minor-units',
      base_sha: '7c4e1209ab82',
      verified_tree_sha: '1f90e84d55c2',
      commit_sha: null,
      pr_url: null,
      repro: {
        required: true,
        base_failed: true,
        patched_passed: true,
        test_command: 'pnpm test src/lib/__tests__/idempotency-tenant.test.ts',
        excerpt: 'BASE_SHA: FAILED — cross-tenant idempotency key returned cached ledger payload\nPATCHED : PASS (3/3 assertions)',
      },
      verify: {
        ok: true,
        mode: 'scripts/verify.sh',
        tamper_ok: true,
        secrets_ok: true,
        steps: [
          { name: 'pnpm typecheck', ok: true, duration_ms: 3120 },
          { name: 'pnpm lint', ok: true, duration_ms: 1490 },
          { name: 'pnpm test', ok: true, duration_ms: 5210 },
          { name: 'gitleaks --redact', ok: true, duration_ms: 420 },
        ],
      },
      holdout: {
        ok: false,
        skipped: false,
        infra_error: false,
        status: 'fail',
        duration_ms: 4890,
        symptom_summary:
          'Settlement endpoint returned HTTP 200 with floating-point drift (100.00000000000001) on JPY -> USD multi-currency conversion edge case. Expected integer minor units.',
        evidence: [
          {
            filename: 'holdout-settlement-symptom.txt',
            mime_type: 'text/plain',
            size_bytes: 540,
            caption: 'Sanitized symptom excerpt',
            demo_text:
              'Case: multi-currency-zero-decimal-jpy\nExpected minor_units: 1000 (integer)\nObserved payload field: amountMinor=1000.0000001\nStatus: FAIL (exit 1)',
          },
        ],
      },
      review: {
        ok: false,
        results: [
          {
            role: 'security',
            label: 'Security Reviewer',
            cli: 'claude',
            model: 'claude-sonnet-4',
            verdict: 'BLOCK',
            duration_ms: 18400,
            summary: 'Found floating-point intermediate multiplication on currency amount before Math.round in settlement route.',
            findings: [
              {
                severity: 'BLOCK',
                file: 'src/app/api/settlements/route.ts',
                line: 88,
                rule: 'finance/no-float-minor-units',
                message: 'Multi-currency conversion uses JS Number division/multiplication instead of integer minor-unit BigInt scaling.',
                suggestion: 'Use integer scaleMoneyMinorUnits() helper from src/lib/money.ts.',
              },
              {
                severity: 'BLOCK',
                file: 'src/lib/idempotency.ts',
                line: 54,
                rule: 'auth/tenant-key-prefix',
                message: 'Fallback cache lookup omits workspaceId in composite unique index query.',
                suggestion: 'Require composite (workspaceId, idempotencyKey) WHERE clause.',
              },
            ],
          },
          {
            role: 'change',
            label: 'Change Reviewer',
            cli: 'codex',
            model: 'gpt-5',
            verdict: 'PASS',
            duration_ms: 12100,
            summary: 'Scope is minimal and preserves existing API error envelope shape.',
            findings: [],
          },
          {
            role: 'design',
            label: 'Design Reviewer',
            cli: 'codex',
            model: 'gpt-5',
            verdict: 'PASS',
            duration_ms: 9300,
            summary: 'No UI surface modifications in diff.',
            findings: [],
          },
        ],
      },
      cost: { total_usd: 0.67, input_tokens: 79100, output_tokens: 14200, budget_usd: 0.8 },
      diff_stat: [
        ' src/app/api/settlements/route.ts | 31 +++++++++++++++++++++----------',
        ' src/lib/idempotency.ts           | 19 ++++++++++++-------',
        ' 2 files changed, 33 insertions(+), 17 deletions(-)',
      ].join('\n'),
    },

    run_01jfd6service01: {
      run_id: 'run_01jfd6service01',
      repo: 'example-service',
      blueprint: 'gc',
      risk_tier: 't2',
      status: 'queued',
      branch: 'factory/gc/symlink-guard-audit',
      base_sha: '3a9f0021de44',
      verified_tree_sha: null,
      commit_sha: null,
      pr_url: null,
      repro: { required: false, base_failed: null, patched_passed: null, test_command: null, excerpt: null },
      verify: { ok: false, mode: 'pending', tamper_ok: true, secrets_ok: true, steps: [] },
      holdout: { ok: false, skipped: false, infra_error: false, status: 'pending', duration_ms: 0, symptom_summary: null, evidence: [] },
      review: { ok: false, results: [] },
      cost: { total_usd: 0, input_tokens: 0, output_tokens: 0, budget_usd: 2.0 },
      diff_stat: '',
    },
  } satisfies Record<string, DemoProof>;

  const runDetails = {
    run_01jfd8factory01: {
      ...runs[0],
      events: [
        { timestamp: ago(2400), phase: 'queued', kind: 'enqueued', message: 'Run queued for repo factory (tags: rust)' },
        { timestamp: ago(2385), phase: 'hydrating', kind: 'claimed', message: 'Claimed by worker macbook-pro (APFS CoW worktree hydrated)' },
        { timestamp: ago(2310), phase: 'reproducing', kind: 'repro_gate', message: 'Repro test deterministically FAILED on base_sha e81dd3c4' },
        { timestamp: ago(2180), phase: 'building', kind: 'builder_done', message: 'Builder turn completed inside deny-default-write Seatbelt sandbox' },
        { timestamp: ago(2120), phase: 'verifying', kind: 'verify_pass', message: 'Anti-tamper intact, gitleaks clean, 4/4 verify steps passed' },
        { timestamp: ago(2060), phase: 'holdout', kind: 'holdout_pass', message: 'External holdout exited 0 with 2 evidence artifacts' },
        { timestamp: ago(2040), phase: 'sealing', kind: 'tree_sealed', message: 'Verified tree SHA 9a4b71e20c5d sealed prior to review' },
        { timestamp: ago(1920), phase: 'reviewing', kind: 'review_pass', message: 'Cross-model review swarm approved (3/3 PASS)' },
        { timestamp: ago(1900), phase: 'done', kind: 'committed', message: 'Committed 4d20f91a66c1 and opened draft PR #19' },
      ],
      turns: [
        { turn_index: 1, role: 'repro', cli: 'codex', model: 'gpt-5', input_tokens: 11200, output_tokens: 1840, cost_usd: 0.09, duration_ms: 19400, status: 'pass' },
        { turn_index: 2, role: 'builder', cli: 'codex', model: 'gpt-5', input_tokens: 16400, cached_input_tokens: 12100, output_tokens: 3120, cost_usd: 0.14, duration_ms: 28100, status: 'pass' },
        { turn_index: 3, role: 'review:change', cli: 'claude', model: 'claude-sonnet-4', input_tokens: 7800, output_tokens: 1100, cost_usd: 0.06, duration_ms: 14200, status: 'pass' },
        { turn_index: 4, role: 'review:security', cli: 'codex', model: 'gpt-5', input_tokens: 6900, output_tokens: 980, cost_usd: 0.07, duration_ms: 16800, status: 'pass' },
        { turn_index: 5, role: 'review:qa', cli: 'claude', model: 'claude-sonnet-4', input_tokens: 5900, output_tokens: 900, cost_usd: 0.05, duration_ms: 11400, status: 'pass' },
      ],
      findings: proofs.run_01jfd8factory01.review.results[0].findings,
    },
    run_01jfd9desktop01: {
      ...runs[1],
      events: [
        { timestamp: ago(180), phase: 'queued', kind: 'enqueued', message: 'Run queued for repo example-desktop (tags: os:macos, rust)' },
        { timestamp: ago(165), phase: 'hydrating', kind: 'claimed', message: 'Claimed by worker macbook-pro' },
        { timestamp: ago(65), phase: 'building', kind: 'builder_done', message: 'Builder applied patch to src/control.rs' },
        { timestamp: ago(6), phase: 'verifying', kind: 'verify_step', message: 'Running cargo test --workspace inside Seatbelt sandbox…' },
      ],
      turns: [
        { turn_index: 1, role: 'builder', cli: 'codex', model: 'gpt-5', input_tokens: 21400, cached_input_tokens: 14900, output_tokens: 3820, cost_usd: 0.19, duration_ms: 41200, status: 'pass' },
      ],
      findings: [],
    },
    run_01jfd7websec01: {
      ...runs[2],
      events: [
        { timestamp: ago(5400), phase: 'queued', kind: 'enqueued', message: 'Security Blueprint queued for example-web (T2)' },
        { timestamp: ago(5320), phase: 'reproducing', kind: 'repro_gate', message: 'Exploit PoC failed on base_sha as expected' },
        { timestamp: ago(4900), phase: 'holdout', kind: 'holdout_fail', message: 'External holdout exited 1; sanitized symptom captured' },
        { timestamp: ago(4600), phase: 'done', kind: 'review_block', message: 'Security reviewer issued 2 BLOCK findings' },
      ],
      turns: [
        { turn_index: 1, role: 'exploit_poc', cli: 'codex', model: 'gpt-5', input_tokens: 18900, output_tokens: 3100, cost_usd: 0.16, duration_ms: 24000, status: 'pass' },
        { turn_index: 2, role: 'patch', cli: 'codex', model: 'gpt-5', input_tokens: 31200, output_tokens: 6800, cost_usd: 0.28, duration_ms: 52000, status: 'pass' },
        { turn_index: 3, role: 'review:security', cli: 'claude', model: 'claude-sonnet-4', input_tokens: 16400, output_tokens: 2700, cost_usd: 0.14, duration_ms: 18400, status: 'block' },
        { turn_index: 4, role: 'review:change', cli: 'codex', model: 'gpt-5', input_tokens: 12600, output_tokens: 1600, cost_usd: 0.09, duration_ms: 12100, status: 'pass' },
      ],
      findings: proofs.run_01jfd7websec01.review.results[0].findings,
    },
    run_01jfd6service01: {
      ...runs[3],
      events: [
        { timestamp: ago(95), phase: 'queued', kind: 'enqueued', message: 'Awaiting worker with capability tag rust' },
      ],
      turns: [],
      findings: [],
    },
  } satisfies Record<string, DemoDetail>;

  const stats = {
    total_runs: 34,
    pass_rate: 0.853,
    pass_at_1: 0.706,
    avg_repairs: 0.38,
    total_usd: 14.82,
    reviewer_block_rates: {
      security: 0.176,
      change: 0.088,
      qa: 0.059,
      design: 0.029,
    },
    top_recurring_findings: [
      {
        repo: 'example-web',
        role: 'security',
        rule: 'finance/no-float-minor-units',
        message: 'Floating-point arithmetic used on minor-unit currency values instead of integer BigInt helpers',
        count: 6,
        locations: ['src/app/api/settlements/route.ts:88', 'src/lib/ingest/fx.ts:41'],
      },
      {
        repo: 'factory',
        role: 'change',
        rule: 'rust/no-prod-unwrap',
        message: 'Direct .unwrap() called on fallible I/O or lock result in non-test production crate',
        count: 5,
        locations: ['crates/factory-worker/src/runner.rs:211', 'crates/factory-proxy/src/meter.rs:74'],
      },
      {
        repo: 'example-service',
        role: 'security',
        rule: 'fs/reject-symlink-traversal',
        message: 'Archive/upload extraction path lacks canonicalize + symlink rejection check before open',
        count: 4,
        locations: ['server/src/upload.rs:119', 'src/extract.rs:63'],
      },
    ],
  } satisfies DemoStats;

  return { workers, runs, runDetails, proofs, stats };
}

function makePlan(payload: EnqueuePayload, id: string): PlanResponse {
  const entry = Object.entries(repositories).find(([name]) => name === payload.repo.trim());
  if (!entry) throw new ApiError(422, 'Unknown repository');
  const [repo, config] = entry;
  const issue = typeof payload.issue === 'string' ? payload.issue.trim() || null : payload.issue ?? null;
  const task = payload.task?.trim() || (issue === null ? '' :
    `Resolve issue ${typeof issue === 'number' ? '#' : ''}${issue}`);
  if (!task) throw new ApiError(400, 'Task or issue is required');
  const risk = payload.risk_tier ?? config.risk_tier;

  return {
    run_id: id, repo, task, issue,
    blueprint: payload.blueprint ?? 'bugfix',
    risk_tier: risk > config.risk_tier ? risk : config.risk_tier,
    builder: payload.builder ?? 'codex',
    required_tags: [...new Set([...config.required_tags, ...(payload.required_tags ?? [])])].sort(),
    worktree_key: id,
    max_attempts: payload.max_attempts ?? 3,
    options: {
      draft_pr: payload.draft_pr ?? false,
      allow_config_edit: false,
      unsafe_no_sandbox: false,
      budget: { max_budget_usd: payload.max_budget_usd ?? null },
      execution: payload.execution ?? {},
    },
  };
}

function toFinding(finding: DemoFinding) {
  return { ...finding, title: finding.message, detail: finding.suggestion };
}

function toProof(seed: DemoProof): ProofPacket {
  return {
    ...seed,
    finalized: seed.status !== 'running' && seed.status !== 'queued',
    verify: {
      ...seed.verify,
      steps: seed.verify.steps.map((step) => ({ ...step, exit_code: step.ok ? 0 : 1 })),
    },
    holdout: {
      ...seed.holdout,
      evidence: seed.holdout.evidence.map((item) => ({ ...item, media_type: item.mime_type, sha256: '' })),
    },
    review: {
      ...seed.review,
      results: seed.review.results.map((result) => {
        const findings = result.findings.map(toFinding);
        const review = result.verdict && result.summary ? { verdict: result.verdict, summary: result.summary, findings } : null;
        return { ...result, findings, review, error: null };
      }),
    },
  };
}

export function createDemoStore() {
  const fixtures = createDemoFixtures();
  let nextId = 0;
  const newRunId = () => `run_demo_${Date.now().toString(36)}_${++nextId}`;
  const records = new Map<string, { run: RunDetail; proof: ProofPacket }>();
  let workers: Worker[] = fixtures.workers.map((worker) => ({
    ...worker, device_id: worker.worker_id, role: null, configured: true,
    max_concurrency: 1, registered: worker.last_heartbeat_at !== null,
  }));
  const health: Health = {
    ok: true, version: '2.0.0-demo', mode: 'demo', uptime_sec: 51720, db_backend: 'sqlite-wal',
    build_id: demoBuildId, drain_supported: false, draining: false, drained: false,
  };
  const config: ConfigCatalog = {
    toml: Object.entries(repositories).map(([name, repo]) => [
      `[repos.${name}]`, `host = "${repo.host}"`, `risk_tier = "${repo.risk_tier}"`,
      `required_tags = ${JSON.stringify(repo.required_tags)}`,
    ].join('\n')).join('\n\n'),
    etag: null,
  };

  for (const seed of Object.values(fixtures.runDetails).reverse()) {
    const { run_id: id, events, turns, findings, ...summary } = seed;
    const proof = toProof(fixtures.proofs[id as keyof typeof fixtures.proofs]);
    const usage = { cost_usd: summary.cost_usd, input_tokens: proof.cost.input_tokens, output_tokens: proof.cost.output_tokens };
    const plan = makePlan(summary, id);
    const run: RunDetail = {
      ...plan, ...summary, ...usage, usage, draft_pr: plan.options.draft_pr,
      attempts: summary.status === 'queued' ? 0 : 1, repairs: 0, assigned_worker_id: summary.worker_id,
      verified_tree_sha: proof.verified_tree_sha, proof_packet: proof.finalized ? proof : null,
      events: events.map(({ timestamp, ...event }, index) => ({
        ...event, sequence: index + 1, run_id: id, created_at: timestamp,
      })),
      turns: turns.map(({ turn_index, ...turn }: DemoTurn) => ({
        ...turn, turn_id: `${id}-turn-${turn_index}`, effort: null,
        verdict: turn.role.startsWith('review:') ? (turn.status === 'block' ? 'BLOCK' : 'PASS') : null,
        usage: { cost_usd: turn.cost_usd, input_tokens: turn.input_tokens, cached_input_tokens: turn.cached_input_tokens, output_tokens: turn.output_tokens },
      })),
      findings: findings.map((finding) => {
        const role = proof.review.results.find((result) =>
          result.findings?.some((item) => item.title === finding.message))?.role ?? null;
        const turn = turns.find((item) => item.role === `review:${role}`);
        return {
          ...toFinding(finding), run_id: id, turn_id: `${id}-turn-${turn?.turn_index ?? 1}`,
          repo: summary.repo, role, description: finding.suggestion,
        };
      }),
    };
    records.set(id, { run, proof });
  }

  function runs(): RunSummary[] {
    return Array.from(records.values(), ({ run: { events, turns, findings, ...summary } }) => summary)
      .reverse();
  }

  function status(): Status {
    const allRuns = runs();
    return {
      coordinator_build_id: demoBuildId,
      target_version: demoBuildId,
      active_runs: allRuns.filter((run) => run.status === 'running').length,
      queued_runs: allRuns.filter((run) => run.status === 'queued').length,
      workers_online: workers.filter((worker) => worker.status === 'online').length,
      repos: Object.entries(repositories).map(([name, repo]) => {
        const latest = allRuns.find((run) => run.repo === name);
        return {
          ...repo, name, checkout: null, public: false, default_branch: 'main', build_class: 'light',
          latest_run_id: latest?.run_id ?? null, latest_status: latest?.status ?? null,
          latest_phase: latest?.phase ?? null, latest_updated_at: latest?.updated_at ?? null,
        };
      }),
    };
  }

  function stats({ repo, days = 30 }: StatsQuery = {}): Stats {
    const seed = fixtures.stats;
    const { total_usd: cost_usd } = seed;
    return {
      ...seed, repo: repo || null, days,
      completed: seed.total_runs, passed: Math.round(seed.total_runs * seed.pass_rate),
      pass_at_one: seed.pass_at_1, avg_review_fixes: 0,
      total_usage: { cost_usd, input_tokens: 0, output_tokens: 0 },
      total_cost_usd: cost_usd, builder_cost_usd: 0, reviewer_cost_usd: 0, reviewers: {},
      cost_breakdown: { total_usd: cost_usd, builder_usd: 0, reviewer_usd: 0, input_tokens: 0, output_tokens: 0 },
      top_recurring_findings: seed.top_recurring_findings.filter((item) => !repo || item.repo === repo)
        .map((item) => ({
          ...item, file: item.locations[0], title: item.message, occurrences: item.count, sample_file: item.locations[0],
        })),
    };
  }

  function findings({ repo, severity, run_id, limit = 50, days }: FindingsQuery = {}): FindingsResponse {
    const all = Array.from(records.values()).flatMap(({ run }) => run.findings);
    return {
      findings: all.filter((item) => (!repo || item.repo === repo) &&
        (!severity || item.severity === severity) && (!run_id || item.run_id === run_id)).slice(0, limit),
      recurring: stats({ repo, days }).top_recurring_findings,
    };
  }

  function get(id: string) {
    const record = records.get(id);
    if (!record) throw new ApiError(404, 'Run not found');
    return record;
  }

  function usage(window: UsageWindow, provider: UsageProvider = ''): UsageReport {
    const end_at = Math.floor(Date.now() / 1000);
    const bucket_seconds = window === '24h' ? 3600 : 86400;
    const start_at = end_at - ({ '24h': 1, '7d': 7, '30d': 30, '90d': 90 })[window] * 86400;
    const bucketStart = (timestamp: number) => Math.floor(timestamp / bucket_seconds) * bucket_seconds;
    const entries = [...records.values()].flatMap(({ run }) => run.turns.map((turn) => ({ run, turn })))
      .filter(({ run, turn }) => run.updated_at >= start_at && run.updated_at <= end_at && (!provider || turn.cli === provider));

    function summarize(rows: typeof entries): UsageTotals {
      const totals = { total_usd: 0, input_tokens: 0, cached_input_tokens: 0, output_tokens: 0,
        cache_hit_rate_pct: 0, run_count: new Set(rows.map(({ run }) => run.run_id)).size, turn_count: rows.length };
      for (const { turn } of rows) {
        totals.total_usd += turn.usage.cost_usd;
        totals.input_tokens += turn.usage.input_tokens;
        totals.cached_input_tokens += turn.usage.cached_input_tokens ?? 0;
        totals.output_tokens += turn.usage.output_tokens;
      }
      if (totals.input_tokens) totals.cache_hit_rate_pct = 100 * totals.cached_input_tokens / totals.input_tokens;
      return totals;
    }

    function breakdown(key: (entry: typeof entries[number]) => [UsageGroup['name'], UsageGroup['provider']?]) {
      const groups = new Map<string, typeof entries>();
      for (const entry of entries) {
        const id = JSON.stringify(key(entry));
        const group = groups.get(id) ?? [];
        group.push(entry);
        groups.set(id, group);
      }
      return [...groups.values()].map((rows) => {
        const [name, provider] = key(rows[0]);
        return { name, provider, ...summarize(rows) };
      });
    }

    const buckets: UsageReport['buckets'] = [];
    for (let start = bucketStart(start_at); start <= end_at; start += bucket_seconds) {
      const rows = entries.filter(({ run }) => bucketStart(run.updated_at) === start);
      const cost_by_provider: NonNullable<UsageReport['buckets'][number]['cost_by_provider']> = {};
      const tokens_by_provider: NonNullable<UsageReport['buckets'][number]['tokens_by_provider']> = {};
      for (const { turn } of rows) {
        cost_by_provider[turn.cli] = (cost_by_provider[turn.cli] ?? 0) + turn.usage.cost_usd;
        tokens_by_provider[turn.cli] = (tokens_by_provider[turn.cli] ?? 0) + turn.usage.input_tokens + turn.usage.output_tokens;
      }
      buckets.push({ start_at: start, cost_by_provider, tokens_by_provider, ...summarize(rows) });
    }
    return {
      window, start_at, end_at, bucket_seconds, totals: summarize(entries), buckets,
      breakdowns: {
        provider: breakdown(({ turn }) => [turn.cli]),
        model: breakdown(({ turn }) => [turn.model, turn.cli]),
        repo: breakdown(({ run }) => [run.repo]),
        worker: breakdown(({ run }) => [run.worker_id]),
      },
    };
  }

  const demoStartedAt = Math.floor(Date.now() / 1000);
  function limits(): LimitsReport {
    const sampled_at = Math.floor(Date.now() / 1000);
    const cooldown_remaining_sec = Math.max(0, demoStartedAt + 270 - sampled_at);
    const active_runs = [...records.values()].map(({ run }) => run)
      .filter((run) => run.status === 'running' && run.worker_id)
      .map((run) => ({
        run_id: run.run_id, repo: run.repo, worker_id: run.worker_id ?? '',
        spent_usd: run.cost_usd, cap_usd: run.options.budget.max_budget_usd,
      }));
    const report: LimitsReport = {
      sampled_at,
      providers: {
        codex: { active: 0, standby: 0, cooldown: 0 },
        claude: { active: 0, standby: 0, cooldown: 0 },
        antigravity: { active: 0, standby: 0, cooldown: 0 },
      },
      workers: workers.filter((worker) => worker.status === 'online').map((worker) => ({
        worker_id: worker.worker_id, label: worker.label, accounts: [], plan_limits: [],
      })),
      active_runs,
      burn: { cost_24h_usd: usage('24h').totals.total_usd, cost_7d_usd: usage('7d').totals.total_usd },
    };
    const first = report.workers[0];
    if (first) {
      const shared = { priority: 1, strategy: 'priority', last_quota_limit_at: null,
        cooldown_remaining_sec: 0, rate_limits: null } as const;
      first.accounts.push(
        { ...shared, provider: 'codex', account_id: 'primary', kind: 'api_key',
          status: active_runs.length ? 'active' : 'standby',
          rate_limits: { observed_at: demoStartedAt, requests: { remaining: 72, limit: 100, reset_at: demoStartedAt + 3600 }, tokens: null } },
        { ...shared, provider: 'claude', account_id: 'review', kind: 'oauth',
          status: cooldown_remaining_sec ? 'cooldown' : 'standby', cooldown_remaining_sec,
          last_quota_limit_at: demoStartedAt - 30 },
        { ...shared, provider: 'antigravity', account_id: 'default', kind: 'oauth', status: 'standby' },
      );
      first.plan_limits = [
        {
          provider: 'codex',
          plan_type: 'prolite',
          checked_at: sampled_at,
          error: null,
          windows: [
            { id: 'primary', kind: 'session', label: 'Session', used_percent: 18, window_duration_mins: 300, resets_at: sampled_at + 10800 },
            { id: 'secondary', kind: 'weekly', label: 'Weekly', used_percent: 26, window_duration_mins: 10080, resets_at: sampled_at + 3 * 86400 },
          ],
        },
        {
          provider: 'claude',
          plan_type: 'enterprise',
          checked_at: sampled_at,
          error: null,
          windows: [
            { id: 'five_hour', kind: 'session', label: 'Session', used_percent: 34, window_duration_mins: 300, resets_at: sampled_at + 9000 },
            { id: 'seven_day', kind: 'weekly', label: 'Weekly', used_percent: 58, window_duration_mins: 10080, resets_at: sampled_at + 4 * 86400 },
          ],
        },
        {
          provider: 'antigravity',
          plan_type: null,
          checked_at: sampled_at,
          error: null,
          windows: [
            { id: 'gemini-5h', kind: 'session', label: 'Gemini Models · 5-hour', used_percent: 0, window_duration_mins: 300, resets_at: null },
            { id: 'gemini-weekly', kind: 'weekly', label: 'Gemini Models · Weekly', used_percent: 12.4, window_duration_mins: 10080, resets_at: sampled_at + 5 * 86400 },
            { id: '3p-weekly', kind: 'weekly', label: 'Claude and GPT models · Weekly', used_percent: 32.8, window_duration_mins: 10080, resets_at: sampled_at + 6 * 86400 },
          ],
        },
      ];
      for (const account of first.accounts) report.providers[account.provider][account.status] += 1;
    }
    return report;
  }

  return {
    health, config, status, runs, stats, findings, usage, limits,
    workers: () => workers,
    run: (id: string) => get(id).run,
    proof: (id: string) => get(id).proof,
    plan: (payload: EnqueuePayload) => makePlan(payload, newRunId()),
    enqueue(payload: EnqueuePayload): RunSummary {
      const plan = makePlan(payload, newRunId());
      const id = plan.run_id;
      const status = 'queued';
      const created_at = Math.floor(Date.now() / 1000);
      const branch = plan.options.execution.branch ?? `factory/${plan.blueprint}/${id.slice(-6)}`;
      const usage = { cost_usd: 0, input_tokens: 0, output_tokens: 0 };
      const run: RunSummary = {
        ...plan, ...usage, usage, status, phase: status, branch, draft_pr: plan.options.draft_pr,
        created_at, updated_at: created_at, attempts: 0, repairs: 0, assigned_worker_id: null,
        verified_tree_sha: null, proof_packet: null, worker_id: null,
      };
      const proof = toProof({
        run_id: id, repo: plan.repo, blueprint: plan.blueprint, risk_tier: plan.risk_tier, status, branch,
        base_sha: 'e81dd3c4f190', verified_tree_sha: null, commit_sha: null, pr_url: null,
        repro: {
          required: plan.blueprint === 'bugfix' || plan.blueprint === 'security',
          base_failed: null, patched_passed: null, test_command: null, excerpt: null,
        },
        verify: { ok: false, mode: 'pending', tamper_ok: true, secrets_ok: true, steps: [] },
        holdout: { ok: false, skipped: false, infra_error: false, status: 'pending', duration_ms: 0, symptom_summary: null, evidence: [] },
        review: { ok: false, results: [] },
        cost: { total_usd: 0, input_tokens: 0, output_tokens: 0, budget_usd: payload.max_budget_usd ?? 2.5 },
        diff_stat: '',
      });
      records.set(id, {
        run: {
          ...run, turns: [], findings: [],
          events: [{
            sequence: 1, run_id: id, created_at, phase: status, kind: 'enqueued',
            message: `Enqueued ${plan.blueprint} run for ${plan.repo}`,
          }],
        },
        proof,
      });
      return run;
    },
    cancel(id: string): CancelResponse {
      const { run, proof } = get(id);
      if (run.status !== 'queued' && run.status !== 'running') throw new ApiError(409, 'Run already finished');
      const created_at = Math.floor(Date.now() / 1000);
      records.set(id, {
        run: {
          ...run, status: 'interrupted', phase: 'failed', updated_at: created_at,
          worker_id: null, assigned_worker_id: null,
          events: [...run.events, {
            sequence: run.events.length + 1, run_id: id, created_at, phase: 'failed', kind: 'cancelled',
            message: 'Cancellation requested by operator via Proof-Packet UI',
          }],
        },
        proof: { ...proof, status: 'interrupted' },
      });
      workers = workers.map((worker) => worker.active_run_id === id ? { ...worker, active_run_id: null } : worker);
      return { ok: true, run_id: id, cancelled: true };
    },
    async evidence(id: string, filename: string): Promise<Blob> {
      const item = get(id).proof.holdout.evidence.find((evidence) => evidence.filename === filename);
      if (!item) throw new ApiError(404, 'Evidence not found');
      const svg = item.demo_data_url?.split(',', 2)[1];
      return new Blob([svg ? decodeURIComponent(svg) : item.demo_text ?? ''], { type: item.media_type });
    },
  };
}
