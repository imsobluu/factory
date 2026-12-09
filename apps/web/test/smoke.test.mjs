import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';

const vite = await createServer({
  configFile: false,
  root: fileURLToPath(new URL('..', import.meta.url)),
  optimizeDeps: { noDiscovery: true },
  server: { middlewareMode: true, ws: false, watch: null },
});
after(() => vite.close());

test('Proof Packet shows model and effort on collapsed agent turn rows', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { AgentTurnRows } = await vite.ssrLoadModule('/src/components/RunThreadView.tsx');
  const html = renderToStaticMarkup(createElement(AgentTurnRows, {
    turns: [
      { turn_id: 'builder', role: 'builder', cli: 'codex', model: 'gpt-fixture', effort: 'high' },
      { turn_id: 'reviewer', role: 'security', cli: 'claude', model: 'claude-fixture', effort: 'medium', verdict: 'PASS' },
      { turn_id: 'legacy', role: 'builder', cli: 'codex', model: '' },
    ],
  }));
  const rows = [...html.matchAll(/<summary[^>]*>(.*?)<\/summary>/g)].map((row) => row[1]);
  assert.equal(rows.length, 3);
  assert.match(rows[0], /builder.*Model <code[^>]*>gpt-fixture<\/code>.*Effort <code[^>]*>high<\/code>/);
  assert.match(rows[1], /security.*Model <code[^>]*>claude-fixture<\/code>.*Effort <code[^>]*>medium<\/code>/);
  assert.match(rows[2], /Model <code[^>]*>unknown<\/code>.*Effort <code[^>]*>unknown<\/code>/);
});

test('pane widths use independent defaults, limits and saved values', async () => {
  const { clampPaneWidth, loadPaneWidth, savePaneWidth } = await vite.ssrLoadModule('/src/lib/paneWidth.ts');
  const values = new Map();
  globalThis.window = {
    localStorage: {
      getItem: (key) => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    },
  };
  try {
    assert.equal(loadPaneWidth('sidebar'), 260);
    assert.equal(loadPaneWidth('inspector'), 360);

    assert.equal(clampPaneWidth('sidebar', 100), 200);
    assert.equal(clampPaneWidth('sidebar', 500), 420);
    assert.equal(clampPaneWidth('inspector', 100), 280);
    assert.equal(clampPaneWidth('inspector', 600), 560);

    savePaneWidth('sidebar', 315);
    savePaneWidth('inspector', 475);
    assert.equal(loadPaneWidth('sidebar'), 315);
    assert.equal(loadPaneWidth('inspector'), 475);

    values.set('factory_sidebar_width', '999');
    values.set('factory_inspector_width', 'invalid');
    assert.equal(loadPaneWidth('sidebar'), 420);
    assert.equal(loadPaneWidth('inspector'), 360);
  } finally {
    delete globalThis.window;
  }
  assert.equal(loadPaneWidth('sidebar'), 260);
  assert.doesNotThrow(() => savePaneWidth('inspector', 400));
});

test('URL sanitizer restricts active and network-path schemes', async () => {
  const { safeUrl } = await vite.ssrLoadModule('/src/lib/safeUrl.ts');
  assert.equal(safeUrl('/assets/image.png'), '/assets/image.png');
  assert.equal(safeUrl('https://example.test'), 'https://example.test/');
  assert.equal(safeUrl('javascript:alert(1)'), null);
  assert.equal(safeUrl('//example.test/a'), null);
  assert.equal(safeUrl('/\\example.test/a'), null);
  assert.equal(safeUrl('data:image/png;base64,AA=='), null);
  assert.equal(safeUrl('data:image/png;base64,AA==', true), 'data:image/png;base64,AA==');
});

test('native desktop bridge uses scoped IPC and degrades in the browser', async () => {
  const {
    clearSavedToken, getSavedToken, notifyRunComplete, setSavedToken, updateTrayStatus,
  } = await vite.ssrLoadModule('/src/lib/desktop.ts');
  const token = 'fixture-token';
  const run = { runId: 'run-1', repo: 'fixture', status: 'pass', summary: 'Finished "sample"' };
  assert.equal(await getSavedToken(), null);
  assert.equal(await setSavedToken(token), false);
  assert.equal(await clearSavedToken(), false);
  await updateTrayStatus(1, 2, 3);
  await notifyRunComplete(run);

  const calls = [];
  let saved = null;
  let available = true;
  globalThis.__TAURI_INTERNALS__ = {
    async invoke(command, args) {
      calls.push([command, args]);
      if (!available) throw 'Keychain is locked';
      if (command === 'get_saved_token') return saved;
      if (command === 'set_saved_token') saved = args.token;
      if (command === 'clear_saved_token') saved = null;
      return true;
    },
  };
  try {
    await updateTrayStatus(1, 2, 3);
    await notifyRunComplete(run);
    assert.equal(await setSavedToken(token), true);
    assert.equal(await getSavedToken(), token);
    assert.equal(await clearSavedToken(), true);
    assert.equal(await getSavedToken(), null);
    assert.deepEqual(calls, [
      ['update_tray_status', { active: 1, queued: 2, onlineWorkers: 3 }],
      ['notify_run_complete', run],
      ['set_saved_token', { token }],
      ['get_saved_token', {}],
      ['clear_saved_token', {}],
      ['get_saved_token', {}],
    ]);
    available = false;
    await assert.rejects(setSavedToken(token), { message: 'Keychain is locked' });
  } finally {
    delete globalThis.__TAURI_INTERNALS__;
  }
});

test('run completion tracker skips history and deduplicates stream and snapshot transitions', async () => {
  const { createRunCompletionTracker } = await vite.ssrLoadModule('/src/lib/desktop.ts');
  const notified = [];
  const tracker = createRunCompletionTracker(async (run) => notified.push(run));
  const run = (id, status) => ({ run_id: id, repo: 'fixture', task: `Task ${id}`, status });
  const stream = (id, status) => tracker.event({
    type: 'run_completed', data: { run_id: id, repo: 'fixture', status },
  });
  tracker.observe([run('old', 'pass'), run('regular', 'queued'), run('reaped', 'running'), run('cancel', 'queued')]);
  tracker.observe([run('regular', 'running'), run('reaped', 'running'), run('cancel', 'queued')]);
  assert.equal(notified.length, 0);

  stream('regular', 'pass');
  stream('regular', 'pass');
  stream('quick', 'no_changes');
  tracker.event({ type: 'run_updated', data: { type: 'run_cancelled', run_id: 'cancel', status: 'interrupted' } });
  const after = [run('regular', 'pass'), run('quick', 'no_changes'), run('reaped', 'infra_error'), run('cancel', 'interrupted')];
  tracker.observe(after);
  tracker.observe(after);
  stream('reaped', 'infra_error');
  assert.deepEqual(notified, [
    { runId: 'regular', repo: 'fixture', status: 'pass', summary: 'Task regular' },
    { runId: 'quick', repo: 'fixture', status: 'no_changes', summary: '' },
    { runId: 'cancel', repo: 'fixture', status: 'interrupted', summary: 'Task cancel' },
    { runId: 'reaped', repo: 'fixture', status: 'infra_error', summary: 'Task reaped' },
  ]);
});

test('authenticated SSE handles split CRLF and UTF-8 and aborts cleanly', { timeout: 5000 }, async (t) => {
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const { connectEvents } = await vite.ssrLoadModule('/src/api/sse.ts');
  let stream;
  const requests = t.mock.method(globalThis, 'fetch', async (_url, { signal }) => new Response(new ReadableStream({
    start(controller) {
      stream = controller;
      signal.addEventListener('abort', () => controller.error(signal.reason), { once: true });
    },
  }), { headers: { 'content-type': 'text/event-stream' } }));

  const { promise: event, resolve } = Promise.withResolvers();
  let stop;
  try {
    stop = connectEvents(createFactoryClient({ baseUrl: 'http://127.0.0.1:8787/', token: 'test-token' }), resolve, (status) => {
      if (status !== 'live') return;
      const encoder = new TextEncoder();
      const utf8 = encoder.encode('é');
      for (const chunk of [
        encoder.encode(': keepalive\r\nevent: run_updated\r'),
        encoder.encode('\ndata: {"run_id":"abc",\ndata: "message":"'),
        utf8.slice(0, 1),
        utf8.slice(1),
        encoder.encode('"}\r\n\r'),
        encoder.encode('\n'),
      ]) stream.enqueue(chunk);
    });
    assert.deepEqual(await event, {
      type: 'run_updated', data: { run_id: 'abc', message: 'é' },
    });
    const [path, init] = requests.mock.calls[0].arguments;
    assert.equal(path, 'http://127.0.0.1:8787/api/v1/events/stream');
    assert.equal(init.headers.get('authorization'), 'Bearer test-token');
    assert.equal(init.headers.get('accept'), 'text/event-stream');
    stop();
    assert.equal(init.signal.aborted, true);
    await new Promise(setImmediate);
    assert.equal(requests.mock.calls.length, 1);
  } finally {
    stop?.();
  }
});

test('issues client carries state, sort and repo filters and renders IssuesView', async (t) => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { IssuesView } = await vite.ssrLoadModule('/src/components/IssuesView.tsx');
  const fixture = {
    fetched_at: 1_796_700_000,
    trackers: [{ tracker: 'github', host: 'github.com', repo_count: 1, configured: true }],
    issues: [],
    errors: [],
  };
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json(fixture));
  const controller = new AbortController();
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787/', token: 'fixture-token' });
  assert.deepEqual(
    await client.issues({ state: 'open', sort: 'updated', repo: 'factory' }, controller.signal),
    fixture,
  );
  assert.match(String(fetch.mock.calls[0].arguments[0]), /\/api\/v1\/issues\?state=open&sort=updated&repo=factory$/);

  const html = renderToStaticMarkup(createElement(
    FactoryProvider,
    { baseUrl: 'http://127.0.0.1:8787/', token: 'fixture-token' },
    createElement(IssuesView, { onRunIssue: () => {}, onSelectRun: () => {} }),
  ));
  assert.match(html, />Issues</);
  assert.match(html, /Search issues/);
  assert.match(html, />Sort</);
  assert.match(html, />Filters</);
});

test('usage and limits requests carry filtering, authentication and cancellation', async (t) => {
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const fixture = { window: '24h', totals: { total_usd: 0.25, cached_input_tokens: 80 } };
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json(fixture));
  const controller = new AbortController();
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787/', token: 'fixture-token' });
  assert.deepEqual(await client.usage('24h', controller.signal, 'claude'), fixture);
  await client.usage('7d', controller.signal);
  await client.limits(controller.signal);
  const requests = fetch.mock.calls.map((call) => call.arguments);
  assert.deepEqual(requests.map(([url]) => new URL(url).pathname + new URL(url).search), [
    '/api/v1/usage?window=24h&provider=claude', '/api/v1/usage?window=7d', '/api/v1/limits',
  ]);
  for (const [, init] of requests) {
    assert.equal(init.headers.get('authorization'), 'Bearer fixture-token');
    assert.equal(init.signal, controller.signal);
  }
});

test('Coordinator Config appears in navigation and edits fields without rewriting surrounding TOML', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { Sidebar } = await vite.ssrLoadModule('/src/components/Sidebar.tsx');
  const { StructuredEditor } = await vite.ssrLoadModule('/src/components/ConfigView.tsx');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { structuredConfig, setConfigField, configDiff } = await vite.ssrLoadModule('/src/lib/configEditor.ts');
  const noop = () => {};
  const sidebar = renderToStaticMarkup(createElement(FactoryProvider, null, createElement(Sidebar, {
    activeView: 'config', onChangeView: noop, onOpenNewRun: noop, onOpenCommandPalette: noop,
    onOpenSettings: noop, isDesktop: false, collapsed: false, onToggleCollapse: noop,
  })));
  assert.match(sidebar, /aria-current="page"[^>]*>.*?Coordinator Config/);
  const draft = [
    '# fixture', '[[builder.routes]]', 'model = "initial" # keep this',
    '[review.roles.qa]', 'label = "QA"',
    '[fleet.devices."fixture.node"] # keep this too', 'max_concurrency = 2',
    '[factory.scheduling]', 'min_free_disk_pct = 10', '[repos.sample]', 'path = "."',
  ].join('\r\n');
  const parsed = structuredConfig(draft);
  const markup = renderToStaticMarkup(createElement(StructuredEditor, { draft, onChange: noop }));
  for (const label of ['Builders &amp; Routing', 'Reviewers', 'Fleet Devices', 'Scheduling &amp; Worktree GC', 'Repositories',
    'host_group', 'weight', 'max_concurrency', 'Add route']) assert.ok(markup.includes(label), label);

  const group = parsed.sections[2].groups[0];
  const updated = setConfigField(draft, group, group.fields.find((field) => field.key === 'max_concurrency'), 3);
  assert.equal(updated, draft.replace('max_concurrency = 2', 'max_concurrency = 3'));
  const withHost = setConfigField(updated, group, group.fields.find((field) => field.key === 'host_group'), 'fixture-host');
  assert.match(withHost, /# keep this too\r\nhost_group = "fixture-host"\r\nmax_concurrency = 3/);
  assert.equal(structuredConfig(withHost).sections[2].groups[0].fields.find((field) => field.key === 'host_group').value, 'fixture-host');
  assert.deepEqual(configDiff(draft, updated).map(({ marker, line }) => marker + line.trim()), [
    '-max_concurrency = 2', '+max_concurrency = 3',
  ]);
  assert.equal(structuredConfig('broken = ]'), null);
  const inline = structuredConfig('builder = { codex = { model = "fixture" } }');
  assert.equal(inline.addRoute, false);
  assert.equal(inline.sections[0].groups.length, 1);
});

test('config editor client uses the raw ETag, carries validation errors, and surfaces stale writes', async (t) => {
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const diagnostic = { message: 'Invalid configuration', line: 1, column: 2 };
  const responses = [
    Response.json({ toml: 'fixture = true', writable: true }, { headers: { etag: '"raw-1"' } }),
    Response.json({ valid: false, errors: [diagnostic] }),
    Response.json({ error: 'Reload before saving' }, { status: 412 }),
    Response.json({ error: diagnostic.message, errors: [diagnostic] }, { status: 422 }),
    Response.json({ toml: 'fixture = false', writable: true }, { headers: { etag: '"raw-2"' } }),
  ];
  const fetch = t.mock.method(globalThis, 'fetch', async () => responses.shift());
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787', token: 'fixture-token' });
  const { etag, writable } = await client.editableConfig();
  assert.equal(etag, '"raw-1"');
  assert.equal(writable, true);
  const draft = 'fixture = false';
  assert.deepEqual(await client.validateConfig(draft), { valid: false, errors: [diagnostic] });
  await assert.rejects(client.saveConfig(draft, etag), { status: 412, message: 'Reload before saving' });
  await assert.rejects(client.saveConfig(draft, etag), { status: 422, errors: [diagnostic] });
  assert.equal((await client.saveConfig(draft, etag)).etag, '"raw-2"');
  const [raw, validation, ...saves] = fetch.mock.calls.map((call) => call.arguments);
  assert.equal(new URL(raw[0]).pathname, '/api/v1/config/raw');
  assert.equal(new URL(validation[0]).pathname, '/api/v1/config/validate');
  assert.equal(validation[1].method, 'POST');
  for (const [url, request] of saves) {
    assert.equal(new URL(url).pathname, '/api/v1/config');
    assert.equal(request.method, 'PUT');
    assert.equal(request.headers.get('if-match'), etag);
    assert.deepEqual(JSON.parse(request.body), { toml: draft });
  }
  for (const [, request] of [raw, validation, ...saves]) {
    assert.equal(request.headers.get('authorization'), 'Bearer fixture-token');
  }
});

test('usage tabs switch between cost, tokens and limits with active shortcuts', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { UsageTabs, UsageView } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  let tab = 'cost';
  const onTab = (next) => { tab = next; };
  const buttons = UsageTabs({ tab, onTab }).props.children;

  for (const [index, name, shortcut] of [[0, 'cost', 'C'], [1, 'tokens', 'T'], [2, 'limits', 'L'], [0, 'cost', 'C']]) {
    buttons[index].props.onClick();
    assert.equal(tab, name);
    const controls = renderToStaticMarkup(createElement(FactoryProvider, null, createElement(UsageView, { tab, onTab })));
    assert.match(controls, /Usage.*All environments.*All providers/);
    assert.match(controls, new RegExp(`aria-keyshortcuts="${shortcut}" aria-pressed="true"`));
    assert.doesNotMatch(controls, /disabled/);
    if (tab === 'limits') {
      assert.match(controls, /Loading limits/);
      assert.doesNotMatch(controls, /aria-label="Time window"/);
    } else {
      assert.match(controls, /aria-pressed="true">7d/);
      assert.match(controls, /24h.*30d.*90d/);
      assert.match(controls, /aria-label="Filter by provider" aria-haspopup="menu"[^>]*>.*All providers/);
    }
  }
});

test('usage renders ranked breakdowns and provider-filtered charts, including empty selections', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { UsageDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const baseTs = 1_796_700_000;
  const report = {
    window: '24h',
    bucket_seconds: 3600,
    totals: {
      total_usd: 1.27,
      cache_savings_usd: 0.14,
      fast_usd: 0,
      ultrafast_usd: 0,
      input_tokens: 40000,
      cached_input_tokens: 27000,
      cache_write_tokens: 1000,
      output_tokens: 6000,
      cache_hit_rate_pct: 67.5,
      run_count: 3,
      turn_count: 5,
    },
    buckets: [
      {
        start_at: baseTs - 3600,
        total_usd: 0.52,
        input_tokens: 18000,
        cached_input_tokens: 12000,
        output_tokens: 2500,
        turn_count: 2,
        cost_by_provider: { codex: 0.52 },
        tokens_by_provider: { codex: 20500 },
      },
      {
        start_at: baseTs,
        total_usd: 0.75,
        input_tokens: 22000,
        cached_input_tokens: 15000,
        output_tokens: 3500,
        turn_count: 3,
        cost_by_provider: { claude: 0.75 },
        tokens_by_provider: { claude: 25500 },
      },
    ],
    breakdowns: {
      provider: [
        { name: 'claude', total_usd: 0.75, cache_savings_usd: 0.09, input_tokens: 22000, cached_input_tokens: 15000, cache_write_tokens: 1000, output_tokens: 3500, turn_count: 3, run_count: 2 },
        { name: 'codex', total_usd: 0.52, cache_savings_usd: 0.05, input_tokens: 18000, cached_input_tokens: 12000, cache_write_tokens: 0, output_tokens: 2500, turn_count: 2, run_count: 1 },
      ],
      model: [
        { name: 'claude-sonnet-4-6', provider: 'claude', total_usd: 0.75, cache_savings_usd: 0.09, input_tokens: 22000, cached_input_tokens: 15000, cache_write_tokens: 1000, output_tokens: 3500, turn_count: 3, run_count: 2 },
        { name: 'gpt-5.4', provider: 'codex', total_usd: 0.52, cache_savings_usd: 0.05, input_tokens: 18000, cached_input_tokens: 12000, cache_write_tokens: 0, output_tokens: 2500, turn_count: 2, run_count: 1 },
      ],
      repo: [{ name: 'factory', total_usd: 1.27, input_tokens: 40000, cached_input_tokens: 27000, output_tokens: 6000, turn_count: 5, run_count: 3 }],
      worker: [{ name: 'macbook-pro', total_usd: 1.27, input_tokens: 40000, cached_input_tokens: 27000, output_tokens: 6000, turn_count: 5, run_count: 3 }],
    },
  };
  const claudeOnly = {
    ...report,
    totals: { ...report.totals, total_usd: 0.75, turn_count: 3, run_count: 2 },
    buckets: report.buckets.map((b) => ({
      ...b,
      total_usd: b.cost_by_provider.claude ?? 0,
      cost_by_provider: b.cost_by_provider.claude ? { claude: b.cost_by_provider.claude } : {},
      tokens_by_provider: b.tokens_by_provider.claude ? { claude: b.tokens_by_provider.claude } : {},
    })),
    breakdowns: { ...report.breakdowns, provider: [report.breakdowns.provider[0]], model: [report.breakdowns.model[0]] },
  };
  const emptyReport = {
    ...report,
    totals: { ...report.totals, total_usd: 0, input_tokens: 0, cached_input_tokens: 0, cache_write_tokens: 0, output_tokens: 0, turn_count: 0, run_count: 0 },
    buckets: [],
    breakdowns: { provider: [], model: [], repo: [], worker: [] },
  };
  const render = (r, metric, provider = '') => renderToStaticMarkup(createElement(UsageDashboard, {
    report: r, metric, provider,
  }));
  const cost = render(report, 'cost');
  assert.match(cost, /API estimate/);
  assert.match(cost, /\$1\.27/);
  assert.match(cost, /Hourly cost/);
  assert.match(cost, /<svg.*<line.*<path/);
  assert.doesNotMatch(render(claudeOnly, 'cost', 'claude'), />Codex<|>Antigravity</);

  const tokens = render(report, 'tokens');
  assert.match(tokens, /Hourly processed tokens/);
  assert.match(tokens, /Tokens by type/);
  assert.match(tokens, /Cache read/);
  assert.match(tokens, /Cache write/);
  assert.match(tokens, /Cache savings/);
  assert.match(tokens, /aria-label="Usage breakdown"/);
  assert.match(tokens, /<th[^>]*>Model<\/th>/);
  assert.match(tokens, /aria-label="[^"]+ GMT, [^"]+ tokens"/);
  assert.match(render(emptyReport, 'tokens', 'antigravity'), /No turns were recorded for this selection/);
});

test('limits dashboard renders live-account and budget states and handles an empty fleet', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const sampledAt = 1_796_700_000;
  const agyPlan = {
    provider: 'antigravity',
    account_id: 'acct_0123456789abcdef',
    plan_type: null,
    checked_at: sampledAt - 10,
    windows: [
      { id: 'gemini-5h', kind: 'session', label: 'Gemini Models · 5-hour', used_percent: 0, window_duration_mins: 300, resets_at: null },
      { id: 'gemini-weekly', kind: 'weekly', label: 'Gemini Models · Weekly', used_percent: 12.5, window_duration_mins: 10080, resets_at: sampledAt + 300000 },
    ],
    error: null,
  };
  const report = {
    sampled_at: sampledAt,
    providers: { codex: { active: 1, standby: 0, cooldown: 0 }, claude: { active: 1, standby: 0, cooldown: 0 }, antigravity: { active: 1, standby: 0, cooldown: 0 } },
    workers: [
      {
        worker_id: 'worker-1',
        label: 'macbook-pro',
        accounts: [],
        plan_limits: [
          {
            provider: 'codex',
            account_id: 'acct_codex_1',
            plan_type: 'prolite',
            checked_at: sampledAt - 10,
            windows: [{ id: 'primary', kind: 'weekly', label: 'Weekly', used_percent: 26, window_duration_mins: 10080, resets_at: sampledAt + 200000 }],
            error: null,
          },
          {
            provider: 'claude',
            account_id: 'acct_claude_1',
            plan_type: 'enterprise',
            checked_at: sampledAt - 10,
            windows: [{ id: 'five_hour', kind: 'session', label: 'Session', used_percent: 42, window_duration_mins: 300, resets_at: sampledAt + 9000 }],
            error: null,
          },
          agyPlan,
        ],
      },
    ],
    active_runs: [{ run_id: 'run_1', repo: 'factory', worker_id: 'worker-1', spent_usd: 0.4, cap_usd: 2 }],
    burn: { cost_24h_usd: 1.2, cost_7d_usd: 4.5 },
  };
  const render = (props) => renderToStaticMarkup(createElement(LimitsDashboard, props));
  const limits = render({ report });
  assert.match(limits, /aria-label="Connected plan limits"/);
  assert.match(limits, /prolite/);
  assert.match(limits, /enterprise/);
  assert.match(limits, /74% left/);
  assert.match(limits, /Gemini Models · Weekly/);
  // Duplicate Antigravity account on a second worker with matching account_id deduplicates into one row.
  const dupReport = {
    ...report,
    workers: [
      ...report.workers,
      {
        worker_id: 'worker-dup',
        label: 'oracle-arm64',
        accounts: [],
        plan_limits: [{
          ...agyPlan,
          checked_at: agyPlan.checked_at + 15,
          windows: agyPlan.windows.map((w) =>
            w.id === 'gemini-5h' ? { ...w, resets_at: agyPlan.checked_at + 18015 } : { ...w, resets_at: w.resets_at + 30 },
          ),
        }],
      },
    ],
  };
  const deduped = render({ report: dupReport });
  assert.equal(deduped.match(/>Gemini Models · Weekly</g)?.length, 1);
  assert.match(deduped, /\+ 1 more/);
  assert.doesNotMatch(limits, /Estimated spend · Last 24 hours/);
  assert.doesNotMatch(limits, /Codex accounts/);
  assert.doesNotMatch(limits, /Active run budgets/);
  const empty = render({ report: { ...report, workers: [], active_runs: [] } });
  assert.match(empty, /No connected plans reported by online workers/);
});

test('worker rollout compares full build IDs and handles missing versions', async () => {
  const { workerRollout } = await vite.ssrLoadModule('/src/lib/format.ts');
  const target = '1234567abc';
  assert.equal(workerRollout(target, target).label, 'Up to date');
  assert.equal(workerRollout('1234567def', target).label, 'Pending self-update');
  assert.equal(workerRollout(null, target).label, 'Build unknown');
  assert.equal(workerRollout(undefined, target).label, 'Build unknown');
  assert.equal(workerRollout(target, null).label, 'No rollout target');
  assert.equal(workerRollout(target, undefined).label, 'No rollout target');
});

test('worker resource meters show pressure and handle absent samples or CPU usage', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { WorkerResourceUsage } = await vite.ssrLoadModule('/src/components/FleetView.tsx');
  const render = (resources, status = 'online') => renderToStaticMarkup(createElement(WorkerResourceUsage, { resources, status }));
  const resources = {
    cpu_cores: 8, cpu_usage_pct: 0.5,
    mem_used_bytes: 90 * 1024 ** 3, mem_total_bytes: 100 * 1024 ** 3,
    disk_free_bytes: 5 * 1024 ** 3, disk_total_bytes: 100 * 1024 ** 3,
  };
  const pressure = render(resources);
  assert.match(pressure, /0\.5% · 8 cores/);
  assert.match(pressure, /90\.0% · 90\.0 \/ 100\.0 GiB · High usage/);
  assert.match(pressure, /95\.0% · 95\.0 \/ 100\.0 GiB · Low space/);
  assert.match(pressure, /<meter aria-label="Disk used" min="0" max="100" value="95"/);
  assert.equal(pressure.match(/<meter/g)?.length, 3);
  const normal = render({ ...resources, cpu_usage_pct: null, mem_used_bytes: 85 * 1024 ** 3, disk_free_bytes: 10 * 1024 ** 3 });
  assert.match(normal, /8 cores/);
  assert.match(normal, /90\.0% · 90\.0 \/ 100\.0 GiB/);
  assert.doesNotMatch(normal, /aria-label="CPU"|High usage|Low space/);
  const excessFree = render({ ...resources, disk_free_bytes: resources.disk_total_bytes + 1 });
  assert.match(excessFree, /0\.0% · 0\.0 \/ 100\.0 GiB/);
  assert.match(excessFree, /<meter aria-label="Disk used" min="0" max="100" value="0"/);
  assert.equal(render(undefined), '');
  assert.equal(render(resources, 'stale'), '');
  assert.equal(render(resources, 'offline'), '');
});

test('theme preference persists and resolves dark, light, and system modes', async () => {
  const { loadThemePreference, saveThemePreference, resolveTheme } = await vite.ssrLoadModule('/src/lib/theme.ts');
  const values = new Map();
  globalThis.window = {
    localStorage: {
      getItem: (key) => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    },
  };
  try {
    assert.equal(loadThemePreference(), 'dark');
    saveThemePreference('light');
    assert.equal(loadThemePreference(), 'light');
    saveThemePreference('system');
    assert.equal(loadThemePreference(), 'system');
    values.set('factory_theme', 'invalid');
    assert.equal(loadThemePreference(), 'dark');
    assert.equal(resolveTheme('light', false), 'light');
    assert.equal(resolveTheme('dark', true), 'dark');
    assert.equal(resolveTheme('system', true), 'light');
    assert.equal(resolveTheme('system', false), 'dark');
  } finally {
    delete globalThis.window;
  }
});
