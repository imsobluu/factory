// Adapted from T3 Code (MIT) usageLimits. Group comparable windows across connections.
import type { AgentCli, PlanUsageWindow, ProviderPlanLimits } from '../types/factory';
import type { AccountLimits } from './usageAccounts';

type QuotaAccount = AccountLimits & { plan: ProviderPlanLimits };
type Kind = PlanUsageWindow['kind'];
const order = { session: 0, weekly: 1, monthly: 2, other: 3 };

export interface QuotaSegment {
  account: QuotaAccount;
  win: PlanUsageWindow;
  refill: number;
}

function modelFamily(win: PlanUsageWindow) {
  const name = win.label.split(' · ')[0].toLowerCase();
  if (/^gemini/.test(name) || win.id.startsWith('gemini-')) return '0' + name;
  if (/claude|gpt/.test(name) || win.id.startsWith('3p-')) return '1' + name;
  return '2' + name;
}

function capacity(provider: AgentCli, kind: Kind, plan?: string | null) {
  const name = plan?.trim().toLowerCase();
  if (provider === 'codex' && (kind === 'weekly' || kind === 'session')) {
    switch (name) {
      case 'plus': case 'chatgpt plus subscription': return 1;
      case 'prolite': case 'chatgpt pro 100 subscription': return 5;
      case 'pro': case 'chatgpt pro 200 subscription': return 20;
    }
  }
  if (provider === 'claude' && kind === 'session') {
    switch (name) {
      case 'pro': return 1;
      case 'max': return 5;
      case 'ultra': return 20;
    }
  }
}

export function windowTimeLeft(win: PlanUsageWindow, now: number) {
  if (win.resets_at == null || !win.window_duration_mins || win.window_duration_mins <= 0) return null;
  return Math.max(0, Math.min(100, (win.resets_at - now) * 100 / (win.window_duration_mins * 60)));
}

function segmentFor(account: QuotaAccount, win: PlanUsageWindow): QuotaSegment {
  // A full weekly quota blocks the session, even if its own limit has room.
  const plan = account.plan;
  const blocked = win.kind === 'session' && plan.windows.find((w) =>
    w.used_percent >= 100 && (plan.provider === 'codex' ? w.kind === 'weekly'
      : plan.provider === 'claude' && w.id === 'seven_day'));
  if (!blocked) return { account, win, refill: win.used_percent };
  let resets_at = null;
  let refill = 0;
  if (blocked.resets_at != null && win.resets_at != null) {
    const full = win.resets_at <= blocked.resets_at || win.used_percent >= 100;
    resets_at = full ? Math.max(win.resets_at, blocked.resets_at) : blocked.resets_at;
    refill = full ? 100 : 100 - win.used_percent;
  }
  return { account, win: { ...win, used_percent: 100, window_duration_mins: null, resets_at }, refill };
}

function summarize(members: QuotaSegment[], now: number) {
  const weights = members.map(({ account, win }) => capacity(account.plan.provider, win.kind, account.plan.plan_type));
  // Use equal shares for the entire row when any plan's relative capacity is unknown.
  const known = weights.every((weight) => weight !== undefined);
  let total = 0, used = 0, timed = 0, paceDelta = 0;
  let next: { at: number; refill: number } | undefined;
  members.forEach(({ win, refill }, i) => {
    const weight = known ? weights[i] : 1;
    total += weight;
    used += weight * win.used_percent;
    const timeLeft = windowTimeLeft(win, now);
    if (timeLeft !== null) {
      timed += weight;
      paceDelta += weight * (win.used_percent + timeLeft - 100);
    }
    if (win.resets_at != null && refill > 0 && (!next || win.resets_at < next.at)) {
      next = { at: win.resets_at, refill: weight * refill };
    }
  });
  const pace = !timed ? null : paceDelta > 5 * timed ? 'ahead' : paceDelta < -5 * timed ? 'under' : 'on';
  return {
    remaining: Math.round(100 - used / total),
    pace,
    reset: next && { at: next.at, percent: Math.round(next.refill / total) },
  } as const;
}

export function quotaPools(provider: AgentCli, entries: AccountLimits[], now: number) {
  const pools = new Map<string, Map<string, QuotaSegment>>();
  const accounts: AccountLimits[] = [];
  for (const entry of entries) {
    if (!entry.plan || entry.plan.error) continue;
    const windows = entry.plan.windows.filter((w) => w.resets_at == null || w.resets_at > now);
    if (!windows.length) continue;
    const account = { ...entry, plan: { ...entry.plan, windows } };
    accounts.push(account);
    for (const win of windows) {
      // Codex can report the same weekly window as primary or secondary.
      // Its individual monthly credit limit is separate from a monthly plan.
      const key = provider === 'codex' && win.id !== 'individual' && !pools.get(win.kind)?.has(account.key)
        ? win.kind : `${win.kind}:${win.id}`;
      const members = pools.get(key) ?? new Map<string, QuotaSegment>();
      members.set(account.key, segmentFor(account, win));
      pools.set(key, members);
    }
  }
  const rows = [...pools].map(([key, members]) => {
    const segments = [...members.values()];
    return { key, members, win: segments[0].win, ...summarize(segments, now) };
  }).sort(({ win: a }, { win: b }) =>
    (provider === 'antigravity' ? modelFamily(a).localeCompare(modelFamily(b)) : 0)
      || order[a.kind] - order[b.kind] || a.id.localeCompare(b.id));
  // Match Nightly: use the first window's reset order for every row. Leave a
  // gap when one account does not report that window, never a zero balance.
  const firstReset = (a: AccountLimits) => rows[0].members.get(a.key)?.win.resets_at ?? Infinity;
  accounts.sort((a, b) => firstReset(a) - firstReset(b)
    || a.name.localeCompare(b.name) || a.key.localeCompare(b.key));
  return rows.map(({ key, win, members, ...summary }) => ({
    key, label: win.label, columns: accounts.map((a) => members.get(a.key)), ...summary,
  }));
}
