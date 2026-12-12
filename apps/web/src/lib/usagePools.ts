// Adapted from T3 Code (MIT) usageLimits. Group comparable windows across connections.
import type { AgentCli, PlanUsageWindow, ProviderPlanLimits } from '../types/factory';
import type { AccountLimits } from './usageAccounts';

type QuotaAccount = AccountLimits & { plan: ProviderPlanLimits };
type Kind = PlanUsageWindow['kind'];
const order = { session: 0, weekly: 1, monthly: 2, other: 3 };

interface AccountWindow {
  account: QuotaAccount;
  win: PlanUsageWindow;
  refill: number;
  weeklyBlocked?: boolean;
}

export interface QuotaSegment extends AccountWindow {
  /** Percentage of the entire pool restored by this account's next reset. */
  poolRefill: number;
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

export function quotaPercent(remaining: number, showUsed: boolean) {
  const left = Math.round(Math.max(0, Math.min(100, remaining)));
  return showUsed ? 100 - left : left;
}

export function quotaBar(segment: QuotaSegment, now: number, showUsed: boolean) {
  const { win, refill, weeklyBlocked } = segment;
  if (weeklyBlocked) return { percent: 0, marker: null, stripeWidth: 0 };
  const percent = quotaPercent(100 - win.used_percent, showUsed);
  const timeLeft = windowTimeLeft(win, now);
  const marker = timeLeft === null ? null : quotaPercent(timeLeft, showUsed);
  const used = showUsed ? percent : 100 - percent;
  const restores = win.resets_at == null ? 0 : Math.min(used, Math.max(0, refill));
  // In consumed mode stripes sit inside the fill, so size them relative to it.
  const stripeWidth = showUsed && percent > 0 ? restores / percent * 100 : restores;
  return { percent, marker, stripeWidth };
}

function segmentFor(account: QuotaAccount, win: PlanUsageWindow): AccountWindow {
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

function accountSegments(account: QuotaAccount): AccountWindow[] {
  const { provider, windows } = account.plan;
  const segments = windows.map((win) => segmentFor(account, win));
  if (provider !== 'antigravity') return segments;

  // Antigravity disables the five-hour bucket when its model family's weekly
  // allowance runs out. Only the weekly reset is known for that account.
  for (const [family, name] of [['gemini', 'Gemini'], ['3p', 'Claude & GPT']]) {
    const weekly = windows.find((w) => w.id === `${family}-weekly` && w.kind === 'weekly');
    const id = `${family}-5h`;
    if (!weekly || weekly.used_percent < 100 || windows.some((w) => w.id === id)) continue;
    segments.push({
      account, weeklyBlocked: true, refill: 0,
      win: { ...weekly, id, kind: 'session', label: `Session · ${name}`, window_duration_mins: null },
    });
  }
  return segments;
}

function summarize(segments: AccountWindow[], now: number) {
  const capacities = segments.map(({ account, win, weeklyBlocked }) =>
    weeklyBlocked ? 0 : capacity(account.plan.provider, win.kind, account.plan.plan_type));
  // All active accounts get equal shares if any plan's capacity is unknown.
  const weights: number[] = capacities.every((weight) => weight !== undefined)
    ? capacities : segments.map(({ weeklyBlocked }) => weeklyBlocked ? 0 : 1);
  const total = weights.reduce((sum, weight) => sum + weight, 0);
  const members = new Map<string, QuotaSegment>();
  let used = 0, timed = 0, paceDelta = 0;
  let reset: { at: number; percent: number } | undefined;
  segments.forEach((segment, i) => {
    const { account, win, refill } = segment;
    const weight = weights[i];
    const poolRefill = total && win.resets_at != null ? Math.round(weight * refill / total) : 0;
    members.set(account.key, { ...segment, poolRefill });
    used += weight * win.used_percent;
    const timeLeft = windowTimeLeft(win, now);
    if (timeLeft !== null) {
      timed += weight;
      paceDelta += weight * (win.used_percent + timeLeft - 100);
    }
    if (win.resets_at != null && poolRefill > 0 && (!reset || win.resets_at < reset.at)) {
      reset = { at: win.resets_at, percent: poolRefill };
    }
  });
  const pace = !timed ? null : paceDelta > 5 * timed ? 'ahead' : paceDelta < -5 * timed ? 'under' : 'on';
  return {
    remaining: total ? Math.round(100 - used / total) : null,
    pace,
    reset,
    members,
  } as const;
}

export function quotaPools(provider: AgentCli, entries: AccountLimits[], now: number) {
  const pools = new Map<string, Map<string, AccountWindow>>();
  const accounts: AccountLimits[] = [];
  for (const entry of entries) {
    if (!entry.plan || entry.plan.error) continue;
    const windows = entry.plan.windows.filter((w) => w.resets_at == null || w.resets_at > now);
    if (!windows.length) continue;
    const account = { ...entry, plan: { ...entry.plan, windows } };
    accounts.push(account);
    for (const segment of accountSegments(account)) {
      const { win } = segment;
      // Codex can report the same weekly window as primary or secondary.
      // Its individual monthly credit limit is separate from a monthly plan.
      const key = provider === 'codex' && win.id !== 'individual' && !pools.get(win.kind)?.has(account.key)
        ? win.kind : `${win.kind}:${win.id}`;
      const members = pools.get(key) ?? new Map<string, AccountWindow>();
      members.set(account.key, segment);
      pools.set(key, members);
    }
  }
  const rows = [...pools].map(([key, members]) => {
    const segments = [...members.values()];
    return { key, win: segments[0].win, ...summarize(segments, now) };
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
    // Only fill an existing spend row. A zero-dollar cap has no percentage
    // and cannot contribute to the pool or create its own row.
    zeroCaps: provider === 'claude' && win.id === 'monthly_spend'
      ? accounts.map((a) => a.plan?.monthly_zero_cap && !members.has(a.key) ? a : undefined)
      : undefined,
  }));
}
