const RISK_DESCRIPTIONS = {
  t0: 'T0 — Low-risk maintenance / GC / docs (never auto-merges by default)',
  t1: 'T1 — Standard feature or bugfix (Proof-Packet review + explicit factory land)',
  t2: 'T2 — Security-critical, auth, finance, migrations, or factory policy (mandatory deep review + factory land)',
};

export function normalizeKey(val: unknown) {
  if (val === undefined || val === null) return '';
  return String(val)
    .trim()
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/[\s-]+/g, '_')
    .toLowerCase();
}

export function statusMeta(rawStatus: unknown) {
  const key = normalizeKey(rawStatus);
  switch (key) {
    case 'pass':
    case 'passed':
    case 'ok':
      return { key: 'pass', label: 'PASS', cls: 'badge-pass', isActive: false, group: 'pass' };
    case 'block':
    case 'blocked':
      return { key: 'block', label: 'BLOCK', cls: 'badge-block', isActive: false, group: 'block' };
    case 'running':
    case 'in_progress':
      return { key: 'running', label: 'RUNNING', cls: 'badge-running', isActive: true, group: 'active' };
    case 'queued':
    case 'pending':
      return { key: 'queued', label: 'QUEUED', cls: 'badge-queued', isActive: true, group: 'active' };
    case 'no_changes':
      return { key: 'no_changes', label: 'NO CHANGES', cls: 'badge-neutral', isActive: false, group: 'fail' };
    case 'interrupted':
    case 'cancelled':
    case 'canceled':
      return { key: 'interrupted', label: 'INTERRUPTED', cls: 'badge-neutral', isActive: false, group: 'fail' };
    case 'fail_verify':
      return { key: 'fail_verify', label: 'FAIL VERIFY', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'fail_repro':
      return { key: 'fail_repro', label: 'FAIL REPRO', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'fail_tree_mutated':
      return { key: 'fail_tree_mutated', label: 'TREE MUTATED', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'fail_branch_drift':
      return { key: 'fail_branch_drift', label: 'BRANCH DRIFT', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'budget_exceeded':
      return { key: 'budget_exceeded', label: 'BUDGET CAP', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'infra_error':
      return { key: 'infra_error', label: 'INFRA ERROR', cls: 'badge-fail', isActive: false, group: 'fail' };
    case 'error':
    case 'fail':
    case 'failed':
      return { key: 'error', label: 'FAIL', cls: 'badge-fail', isActive: false, group: 'fail' };
    default:
      return {
        key: key || 'unknown',
        label: rawStatus ? String(rawStatus).toUpperCase().replace(/_/g, ' ') : 'UNKNOWN',
        cls: 'badge-neutral',
        isActive: false,
        group: 'fail',
      };
  }
}

export function workerStatusMeta(raw: unknown) {
  const key = normalizeKey(raw);
  if (key === 'online') return { label: 'ONLINE', badgeCls: 'badge-pass', cardCls: 'is-online', dotCls: 'dot-pass' };
  if (key === 'stale') return { label: 'STALE', badgeCls: 'badge-stale', cardCls: 'is-stale', dotCls: 'dot-queued' };
  return { label: 'OFFLINE', badgeCls: 'badge-offline', cardCls: 'is-offline', dotCls: 'dot-muted' };
}

export function riskMeta(raw: unknown) {
  const key = normalizeKey(raw);
  if (key === 't2') return { key: 't2', label: 'T2', cls: 'badge-t2', title: RISK_DESCRIPTIONS.t2 };
  if (key === 't0') return { key: 't0', label: 'T0', cls: 'badge-t0', title: RISK_DESCRIPTIONS.t0 };
  return { key: 't1', label: 'T1', cls: 'badge-t1', title: RISK_DESCRIPTIONS.t1 };
}

const usdFormatter = new Intl.NumberFormat('en-US', {
  style: 'currency',
  currency: 'USD',
  currencyDisplay: 'narrowSymbol',
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});

const compactTokensFormatter = new Intl.NumberFormat('en-US', {
  notation: 'compact',
  maximumFractionDigits: 1,
});

export function formatUsd(val: unknown) {
  const n = Number(val);
  if (!Number.isFinite(n)) return '$0.00';
  if (n > 0 && n < 0.01) return `$${n.toFixed(4)}`;
  return usdFormatter.format(n);
}

export function formatPercent(val: unknown) {
  const n = Number(val);
  if (!Number.isFinite(n)) return '—';
  // Support both 0..1 ratios and 0..100 percentages
  const pct = n <= 1 && n >= 0 ? n * 100 : n;
  return `${pct.toFixed(1)}%`;
}

export function formatTokens(n: unknown) {
  const num = Number(n);
  if (!Number.isFinite(num) || num <= 0) return '0';
  if (num < 1_000) return String(Math.round(num));
  return compactTokensFormatter.format(num);
}

export function formatDurationMs(ms: unknown) {
  const n = Number(ms);
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 1000) return `${Math.round(n)}ms`;
  if (n < 60_000) return `${(n / 1000).toFixed(1)}s`;
  const mins = Math.floor(n / 60_000);
  const secs = Math.round((n % 60_000) / 1000);
  return `${mins}m ${secs}s`;
}

export function formatUptimeSec(sec: unknown) {
  const n = Number(sec);
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 60) return `${Math.floor(n)}s`;
  if (n < 3600) return `${Math.floor(n / 60)}m`;
  const h = Math.floor(n / 3600);
  const m = Math.floor((n % 3600) / 60);
  if (h < 24) return `${h}h ${m}m`;
  const d = Math.floor(h / 24);
  return `${d}d ${h % 24}h`;
}

export function parseTimestampMs(raw: unknown) {
  if (!raw) return null;
  if (typeof raw === 'number') {
    return raw < 1e12 ? raw * 1000 : raw;
  }
  const parsed = Date.parse(String(raw));
  return Number.isNaN(parsed) ? null : parsed;
}

export function formatRelativeTime(raw: unknown) {
  const ts = parseTimestampMs(raw);
  if (!ts) return 'never';
  const diffSec = Math.round((Date.now() - ts) / 1000);
  if (diffSec < 0) return 'just now';
  if (diffSec < 5) return 'just now';
  if (diffSec < 60) return `${diffSec}s ago`;
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86_400) return `${Math.floor(diffSec / 3600)}h ago`;
  return `${Math.floor(diffSec / 86_400)}d ago`;
}

export function formatClockTime(raw: unknown) {
  const ts = parseTimestampMs(raw);
  if (!ts) return '—';
  return new Date(ts).toLocaleTimeString([], { hour12: false, hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

export function shortSha(sha: unknown) {
  if (!sha) return '—';
  const s = String(sha);
  return s.length > 12 ? s.slice(0, 12) : s;
}

export function shortId(id: unknown) {
  if (!id) return '—';
  const s = String(id);
  return s.length > 14 ? s.slice(0, 14) : s;
}

export function workerRollout(buildId: string | null | undefined, targetVersion: string | null | undefined) {
  if (!buildId) return { label: 'Build unknown', badge: 'badge-neutral' };
  if (!targetVersion) return { label: 'No rollout target', badge: 'badge-neutral' };
  return buildId === targetVersion
    ? { label: 'Up to date', badge: 'badge-pass' }
    : { label: 'Pending self-update', badge: 'badge-queued' };
}

export function formatBytes(bytes: unknown) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return '';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
}

export function formatCompactQuotaWait(
  retryAfter: number | null | undefined,
  nowSec = Math.floor(Date.now() / 1000),
): string | null {
  if (typeof retryAfter !== 'number' || !Number.isFinite(retryAfter)) return null;
  const remainingSec = Math.ceil(retryAfter - nowSec);
  if (remainingSec <= 0) return null;
  if (remainingSec < 60) return `${remainingSec}s`;
  if (remainingSec < 3600) return `${Math.ceil(remainingSec / 60)}m`;
  if (remainingSec < 86_400) {
    const hours = Math.floor(remainingSec / 3600);
    const mins = Math.ceil((remainingSec % 3600) / 60);
    if (mins === 60) return `${hours + 1}h`;
    return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  }
  const days = Math.floor(remainingSec / 86_400);
  const hours = Math.floor((remainingSec % 86_400) / 3600);
  return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
}

export function formatQuotaWait(
  retryAfter: number | null | undefined,
  nowSec = Math.floor(Date.now() / 1000),
): string | null {
  const compact = formatCompactQuotaWait(retryAfter, nowSec);
  if (!compact) return null;
  return `Quota reset in ${compact}`;
}

export function runQuotaWaitLabel(
  run: { readonly status?: unknown; readonly retry_after?: number | null } | null | undefined,
  nowSec = Math.floor(Date.now() / 1000),
): string | null {
  if (!run || normalizeKey(run.status) !== 'queued') return null;
  return formatQuotaWait(run.retry_after, nowSec);
}
