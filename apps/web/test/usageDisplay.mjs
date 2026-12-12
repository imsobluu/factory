import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';

const vite = await createServer({
  configFile: false,
  root: fileURLToPath(new URL('..', import.meta.url)),
  optimizeDeps: { noDiscovery: true },
  server: { middlewareMode: true, ws: false, watch: null },
});
after(() => vite.close());
const { quotaBar, quotaPercent, quotaPools } = await vite.ssrLoadModule('/src/lib/usagePools.ts');

test('Display defaults to remaining, persists consumed and offers a reset only when changed', async () => {
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { SettingsView } = await vite.ssrLoadModule('/src/components/SettingsView.tsx');
  const { setUsageLimitsShowUsed } = await vite.ssrLoadModule('/src/lib/usageDisplay.ts');
  const render = () => renderToStaticMarkup(createElement(FactoryProvider, null,
    createElement(SettingsView, { isDesktop: false, coordinatorUrl: '', theme: 'dark' })));
  const resetLabel = /Reset usage limit bar direction to default/;
  const enabled = /role="switch" aria-checked="true"/;
  const values = new Map();
  globalThis.window = new EventTarget();
  const storage = {
    getItem: (key) => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
    removeItem: (key) => values.delete(key),
  };
  try {
    window.localStorage = storage;
    const defaults = render();
    assert.match(defaults, />Display</);
    assert.match(defaults, />Show usage consumed</);
    assert.match(defaults, /role="switch" aria-checked="false"/);
    assert.doesNotMatch(defaults, resetLabel);
    setUsageLimitsShowUsed(true);
    assert.equal(values.get('factory:usage-limits-show-used'), 'true');
    assert.match(render(), enabled);
    assert.match(render(), resetLabel);
    setUsageLimitsShowUsed(false);
    assert.equal(values.has('factory:usage-limits-show-used'), false);
    assert.doesNotMatch(render(), resetLabel);
    values.set('factory:usage-limits-show-used', 'invalid');
    assert.doesNotMatch(render(), enabled);

    window.localStorage = undefined;
    setUsageLimitsShowUsed(true);
    assert.match(render(), enabled);
    window.localStorage = storage;
    setUsageLimitsShowUsed(false);
    assert.doesNotMatch(render(), enabled);
  } finally {
    delete globalThis.window;
  }
});

const now = 1000;
const session = { id: 'primary', label: 'Session', kind: 'session', used_percent: 40,
  window_duration_mins: 100, resets_at: now + 75 * 60 };

test('Limits uses the saved direction for both the pool and each account', async () => {
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const account = (id, used_percent) => ({
    id, label: id, provider: 'codex', status: 'connected', enabled: true, auth_kind: 'oauth',
    plan_limits: { instance_id: id, provider: 'codex', checked_at: now, windows: [{ ...session, used_percent }] },
  });
  const report = { sampled_at: now, provider_instances: [account('Work', 40), account('Personal', 20)] };
  const render = () => renderToStaticMarkup(createElement(LimitsDashboard, { report }));
  const remaining = render();
  assert.match(remaining, />70%<.*>left</);
  assert.match(remaining, /Work · Session: 60% left.*75% of window left/);
  globalThis.window = { localStorage: { getItem: (key) => key === 'factory:usage-limits-show-used' ? 'true' : null } };
  try {
    const consumed = render();
    assert.match(consumed, />30%<.*>used</);
    assert.match(consumed, /Work · Session: 40% used.*25% of window elapsed/);
    assert.match(consumed, /Personal · Session: 20% used/);
    assert.doesNotMatch(consumed, /% left/);
  } finally {
    delete globalThis.window;
  }
});

test('consumed bars mirror the percentage and pace, sizing stripes inside the fill', () => {
  const segment = { win: session, refill: 10 };
  assert.deepEqual(quotaBar(segment, now, false), { percent: 60, marker: 75, stripeWidth: 10 });
  assert.deepEqual(quotaBar(segment, now, true), { percent: 40, marker: 25, stripeWidth: 25 });
  assert.equal(quotaBar({ ...segment, refill: 40 }, now, true).stripeWidth, 100);
  const unused = { win: { ...session, used_percent: 0 }, refill: 0 };
  assert.deepEqual(quotaBar(unused, now, true), { percent: 0, marker: 25, stripeWidth: 0 });
  const untimed = { win: { ...session, resets_at: null }, refill: 40 };
  assert.deepEqual(quotaBar(untimed, now, false), { percent: 60, marker: null, stripeWidth: 0 });
  assert.equal(quotaPercent(12.5, false), 13);
  assert.equal(quotaPercent(12.5, true), 87);
  assert.equal(quotaPercent(-1, true), 100);
  assert.equal(quotaPercent(101, true), 0);
});

test('reset contributions use the same capacity weights as the pool and fall back together', () => {
  const account = (key, plan_type, used_percent) => ({
    key, name: key, plan: { provider: 'codex', plan_type, windows: [{ ...session, used_percent }] },
  });
  const pools = (otherPlan) => quotaPools('codex', [
    account('A', 'plus', 60), account('B', otherPlan, 30),
  ], now)[0];
  const weighted = pools('prolite');
  assert.equal(quotaPercent(weighted.remaining, true), 35);
  assert.deepEqual(weighted.columns.map((c) => c.poolRefill), [10, 25]);
  assert.equal(weighted.reset.percent, weighted.columns[0].poolRefill);
  const equal = pools('unknown');
  assert.equal(quotaPercent(equal.remaining, true), 45);
  assert.deepEqual(equal.columns.map((c) => c.poolRefill), [30, 15]);
});

test('weekly-blocked Antigravity sessions have no fill, pace or refill in either mode', () => {
  const weekly = { ...session, id: 'gemini-weekly', label: 'Weekly · Gemini', kind: 'weekly', used_percent: 100 };
  const account = (key, win) => ({ key, name: key, plan: { provider: 'antigravity', windows: [win] } });
  const [row] = quotaPools('antigravity', [
    account('A', weekly), account('B', { ...session, id: 'gemini-5h', label: 'Session · Gemini' }),
  ], now);
  const [blocked, available] = row.columns;
  assert.equal(blocked.poolRefill, 0);
  assert.equal(available.poolRefill, 40);
  for (const showUsed of [false, true]) {
    assert.deepEqual(quotaBar(blocked, now, showUsed), { percent: 0, marker: null, stripeWidth: 0 });
    assert.equal(quotaPercent(row.remaining, showUsed), quotaBar(available, now, showUsed).percent);
  }
});
