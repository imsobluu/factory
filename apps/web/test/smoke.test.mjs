import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import './usageDisplay.mjs';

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

test('usage sync debounces day imports, skips unopened views and cancels a pending refresh after a local save', async (t) => {
  const { createUsageUpdates } = await vite.ssrLoadModule('/src/api/sse.ts');
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let count = 0;
  const updates = createUsageUpdates();
  assert.equal(updates.handle('usage_synced'), true);
  const unsubscribe = updates.subscribe(() => count++);
  t.mock.timers.tick(3000);
  assert.equal(count, 0);
  assert.equal(updates.handle('run_updated'), false);
  for (let n = 0; n < 20; n++) {
    assert.equal(updates.handle('usage_synced'), true);
    t.mock.timers.tick(500);
  }
  assert.equal(count, 0);
  t.mock.timers.tick(1500);
  assert.equal(count, 1);
  updates.handle('usage_rates');
  updates.refresh();
  t.mock.timers.tick(3000);
  assert.equal(count, 2);
  updates.handle('usage_rates');
  unsubscribe();
  t.mock.timers.tick(3000);
  assert.equal(count, 2);
});

test('usage and limits requests carry filtering, authentication and cancellation', async (t) => {
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const fixture = { window: '24h', totals: { total_usd: 0.25, cached_input_tokens: 80 } };
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json(fixture));
  const controller = new AbortController();
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787/', token: 'fixture-token' });
  assert.deepEqual(await client.usage('24h', controller.signal, 'claude'), fixture);
  await client.usage('7d', controller.signal);
  await client.usage('30d', controller.signal, 'codex', 'codex:coord:team-1');
  await client.usage('7d', controller.signal, ['codex', 'claude'], 'codex:coord:team-2');
  await client.usage('24h', controller.signal, []);
  await client.usage('24h', controller.signal, '', undefined, ['w1', 'w2']);
  await client.usage('7d', controller.signal, 'codex', 'codex:coord:team', []);
  await client.usage('7d', controller.signal, 'claude', 'claude:t3', ['@t3']);
  const pricing = { usage_model_aliases: { custom: 'gpt-5' }, usage_price_overrides: {} };
  await client.saveUsagePricing(pricing, controller.signal);
  await client.refreshUsageRates(controller.signal);
  await client.limits(controller.signal);
  const requests = fetch.mock.calls.map((call) => call.arguments);
  assert.deepEqual(requests.map(([url]) => {
    const parsed = new URL(url);
    const window = parsed.searchParams.get('window');
    if (['7d', '30d', '90d'].includes(window)) {
      const days = parsed.searchParams.get('day_starts').split(',').map(Number);
      assert.equal(days.length, Number.parseInt(window, 10));
      assert.ok(days.every((day, i) => new Date(day * 1000).getHours() === 0 && (!i || day > days[i - 1])));
    } else assert.ok(!parsed.searchParams.has('day_starts'));
    parsed.searchParams.delete('day_starts');
    return parsed.pathname + parsed.search;
  }), [
    '/api/v1/usage?window=24h&provider=claude', '/api/v1/usage?window=7d',
    '/api/v1/usage?window=30d&provider=codex&account=codex%3Acoord%3Ateam-1',
    '/api/v1/usage?window=7d&providers=codex%2Cclaude&account=codex%3Acoord%3Ateam-2',
    '/api/v1/usage?window=24h&providers=none',
    '/api/v1/usage?window=24h&environments=w1%2Cw2',
    '/api/v1/usage?window=7d&provider=codex&account=codex%3Acoord%3Ateam&environments=%40none',
    '/api/v1/usage?window=7d&provider=claude&account=claude%3At3&environments=%40t3',
    '/api/v1/usage/pricing',
    '/api/v1/usage/rates/refresh',
    '/api/v1/limits',
  ]);
  assert.equal(requests.at(-3)[1].method, 'PUT');
  assert.deepEqual(JSON.parse(requests.at(-3)[1].body), pricing);
  assert.equal(requests.at(-2)[1].method, 'POST');
  assert.equal(requests.at(-2)[1].body, undefined);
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
  const sidebarRuns = renderToStaticMarkup(createElement(FactoryProvider, null, createElement(Sidebar, {
    activeView: 'runs', onChangeView: noop, onOpenNewRun: noop, onOpenCommandPalette: noop,
    onOpenSettings: noop, isDesktop: false, collapsed: false, onToggleCollapse: noop,
  })));
  assert.match(sidebarRuns, /aria-label="Coordinator Config"[^>]*>.*?Coordinator Config/);
  const sidebarUtility = renderToStaticMarkup(createElement(FactoryProvider, null, createElement(Sidebar, {
    activeView: 'config', onChangeView: noop, onOpenNewRun: noop, onOpenCommandPalette: noop,
    onOpenSettings: noop, isDesktop: false, collapsed: false, onToggleCollapse: noop,
  })));
  assert.match(sidebarUtility, />Back</);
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
    assert.match(controls, /Usage.*All providers/);
    assert.match(controls, /max-w-5xl/);
    assert.match(controls, /aria-label="Usage view"/);
    assert.match(controls, new RegExp(`aria-keyshortcuts="${shortcut}" aria-pressed="true"`));
    if (tab === 'limits') {
      assert.match(controls, /Filter by account.*All accounts/);
      assert.match(controls, /Loading limits/);
      assert.match(controls, /aria-label="Refresh limits"[^>]*disabled/);
      assert.doesNotMatch(controls, /aria-label="Time window"|Filter by environment|All environments/);
    } else {
      assert.doesNotMatch(controls, /disabled/);
      assert.match(controls, /Filter by environment.*All environments.*Filter by provider/);
      assert.match(controls, /aria-pressed="true">30 days/);
      assert.match(controls, /Past 24h.*7 days.*90 days/);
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
  assert.doesNotMatch(cost, /Cost by type/); // Do not guess category rates for legacy servers.
  const synced = render({
    ...report,
    t3_synced_at: baseTs,
    totals: { ...report.totals, input_usd: 0.24, cache_read_usd: 0.19, cache_write_usd: 0.13,
      output_usd: 0.71, fast_usd: 0.37, speed_premium_usd: 0.16, t3_records: 2, unpriced_records: 1 },
    breakdowns: {
      ...report.breakdowns,
      model: [...report.breakdowns.model, { ...report.breakdowns.model[0], total_usd: 0, unpriced_tokens: 234, name: 'new-model' }],
    },
  }, 'cost');
  assert.match(synced, /2 records from T3 Code/);
  assert.match(synced, /Unpriced usage/);
  assert.match(synced, /Cost by type.*Input.*\$0\.24.*Cache read.*\$0\.19.*Cache write.*\$0\.13.*Output.*\$0\.71/);
  assert.match(synced, /Cost by speed.*Premium.*\$0\.16/);
  assert.match(synced, /new-model.*Unpriced/);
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
  assert.match(render(emptyReport, 'tokens', 'antigravity'), /Daily processed tokens|Hourly processed tokens/);
  assert.match(render(emptyReport, 'cost'), /No activity in this window/);

  const account = [
    { ...report.breakdowns.provider[0], provider: 'codex', name: 'Team', account_id: 'codex:coord:primary' },
    { ...report.breakdowns.provider[1], provider: 'codex', name: 'Team', account_id: 'codex:coord:backup' },
  ];
  const multi = {
    ...report,
    accounts: account,
    breakdowns: { ...report.breakdowns, provider: [{ ...report.totals, name: 'codex' }], account },
  };
  for (const metric of ['cost', 'tokens']) {
    const html = render(multi, metric, 'codex');
    assert.match(html, /<th[^>]*>Model<\/th>/);
    assert.match(html, /More breakdowns.*Account/);
    assert.doesNotMatch(html, /codex:coord:/);
  }
});

test('usage prices round-trip mappings, reject cycles and distinguish blank cache rates from free', async () => {
  const { priceRows, parsePriceRows, newPriceRow } = await vite.ssrLoadModule('/src/lib/usagePricing.ts');
  const settings = {
    usage_price_overrides: { pro: { input_cost_per_million_tokens: 1, output_cost_per_million_tokens: 2, cache_read_cost_per_million_tokens: 0 } },
    usage_model_aliases: { custom: 'pro' },
  };
  const rows = priceRows(settings);
  assert.deepEqual(parsePriceRows(rows), { settings });
  const fresh = newPriceRow(2, 'new');
  assert.match(parsePriceRows([...rows, fresh]).error, /Input is required/);
  assert.match(parsePriceRows([...rows, { ...fresh, input: '0', output: '-1' }]).error, /non-negative/);
  assert.match(parsePriceRows([...rows, { ...fresh, model: ' pro ' }]).error, /already has a row/);
  assert.match(parsePriceRows(rows.map((row) => row.model === 'pro' ? { ...row, alias: 'custom' } : row)).error, /cycle/);
  const reset = rows.map((row) => ({ ...row, removed: true }));
  assert.deepEqual(parsePriceRows(reset).settings, { usage_price_overrides: {}, usage_model_aliases: {} });
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { UsagePricingDialog } = await vite.ssrLoadModule('/src/components/UsagePricingDialog.tsx');
  const html = renderToStaticMarkup(createElement(UsagePricingDialog, {
    pricing: { status: 'stale', source: 'LiteLLM', settings, known_models: 15, fetched_at: 123 },
    models: ['pro'], model: 'new', onClose() {}, onSave() {}, onRefresh() {},
  }));
  assert.match(html, /Custom model prices.*LiteLLM.*Stale.*Refresh model prices/);
  assert.match(html, /New model ID.*value="new"/);
  assert.match(html, /Counted as pro/);
  assert.match(html, /Reset price for pro to automatic/);
  assert.match(html, /USD \/ million tokens/);
});

test('usage account filter keeps an empty-window selection and switches by ID even when labels match', async () => {
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { UsageAccountFilter } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const first = { name: 'Team', provider: 'codex', account_id: 'codex:coord:primary' };
  const second = { ...first, account_id: 'codex:coord:secondary' };
  let selection = first;
  const picker = UsageAccountFilter({ accounts: [second], selected: first, onChange: (a) => { selection = a; } });
  const markup = renderToStaticMarkup(picker);
  assert.match(markup, /aria-checked="true".*Team · 1.*Team · 2/);
  assert.doesNotMatch(markup, /codex:coord:/);
  const [all, , other] = picker.props.children[1];
  other.props.onClick();
  assert.equal(selection, second);
  all.props.onClick();
  assert.equal(selection, undefined);
});

test('usage hides mixed totals from older coordinators while keeping connected account filters', async () => {
  const { managedUsage } = await vite.ssrLoadModule('/src/lib/usageAccounts.ts');
  const instances = [{ id: 'personal', provider: 'codex' }, { id: 'team', provider: 'codex' }];
  const rows = instances.map(({ id, provider }) => ({
    provider, account_id: 'codex:coord:' + id, name: 'Work', turn_count: 1,
  }));
  const report = {
    totals: { turn_count: 2 },
    accounts: rows,
    breakdowns: { account: rows },
  };
  assert.deepEqual(managedUsage(report, instances).report, report);
  assert.equal(managedUsage({ ...report, managed_only: true }, []).report.managed_only, true);
  for (const account_id of ['codex:pool:work:worker-a', 'codex:ambient:acct_a', 'codex:default:w1', 'codex:unattributed', 'codex:coord:removed', 'claude:coord:personal']) {
    const mixed = [...rows, { provider: 'codex', account_id, name: 'Work', turn_count: 1 }];
    const legacy = { accounts: mixed, breakdowns: { account: mixed }, totals: { turn_count: 3 } };
    const result = managedUsage(legacy, instances);
    assert.deepEqual(result.accounts, rows);
    assert.equal(result.report, undefined, account_id);
    // Selecting one managed account narrows the data, but old coordinators
    // still return every account in the menu.
    const selected = { ...legacy, totals: { turn_count: 1 }, breakdowns: { account: [rows[1]] } };
    assert.deepEqual(managedUsage(selected, instances).report, { ...selected, accounts: rows });
  }
  const absent = { ...report, breakdowns: {} };
  assert.equal(managedUsage(absent, instances).report, undefined);
  assert.equal(managedUsage({ ...report, totals: { turn_count: 3 } }, instances).report, undefined);
  const empty = { ...absent, accounts: [], totals: { turn_count: 0, input_tokens: 0, output_tokens: 0, total_usd: 0 } };
  assert.deepEqual(managedUsage(empty, []).report, empty);
  assert.equal(managedUsage({ ...empty, totals: { turn_count: 0, total_usd: 2 } }, []).report, undefined);
});

test('limits use only Settings connections, keep matching names separate and filter by stable IDs', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const now = 1_796_700_000;
  const connection = (provider, id, label, used_percent, plan_type) => ({
    provider, id, label, enabled: true, auth_kind: 'oauth', status: 'connected',
    account_fingerprint: 'acct_same',
    plan_limits: {
      provider, instance_id: id, checked_at: now, plan_type,
      windows: [{ id: 'week', label: 'Weekly', kind: 'weekly', used_percent, resets_at: now + 600 }],
    },
  });
  const provider_instances = [
    { ...connection('codex', 'm2', 'Team', 25, 'prolite'), display_identity: 'operator@example.test' },
    { ...connection('codex', 'm1', 'Team', 50, 'plus'), status: 'cooldown', cooldown_remaining_sec: 90 },
    connection('claude', 'm3', 'Work', 48, 'enterprise'),
    connection('antigravity', 'm4', 'Personal', 60, null),
  ];
  const workers = [{
    worker_id: 'old-worker', label: 'Legacy laptop',
    accounts: [{ provider: 'codex', account_id: 'old-profile', kind: 'oauth', status: 'standby' }],
    plan_limits: [
      { ...provider_instances[0].plan_limits, instance_id: null, pool_account_id: 'old-profile' },
      { ...provider_instances[1].plan_limits, instance_id: null, account_id: 'acct_same' },
      { ...provider_instances[2].plan_limits, instance_id: 'm3', plan_type: 'worker-report' },
    ],
  }];
  const report = { sampled_at: now, provider_instances, workers };
  const render = (props) => renderToStaticMarkup(createElement(LimitsDashboard, { report, ...props }));
  const all = render();
  const cards = all;
  assert.match(cards, /aria-label="Connected plan limits"/);
  assert.equal(cards.match(/>Weekly</g)?.length, 3);
  assert.match(cards, /repeat\(2, minmax\(0, 1fr\)\)/);
  assert.match(cards, /Team · 1 · Weekly: 50% left/);
  assert.match(cards, /Team · 2 · Weekly: 75% left/);
  assert.match(cards, /Work · Weekly: 52% left/);
  assert.match(cards, /Personal · Weekly: 40% left/);
  assert.doesNotMatch(cards, /operator@example|prolite|enterprise|Cooldown/);
  assert.doesNotMatch(all, /<details|Account details/);
  assert.doesNotMatch(all, /Legacy|old-worker|old-profile|worker-report|acct_same|standby/);
  assert.equal(render({ report: { sampled_at: now, provider_instances, managed_only: true } }), all);
  const one = render({ selectedAccounts: new Set(['m2']) });
  assert.match(one, /Team · 2 · Weekly: 75% left/);
  assert.doesNotMatch(one, /Team · 1|Work|Personal/);
  assert.doesNotMatch(render({ hiddenProviders: new Set(['codex']) }), /Team ·|Codex/);
  assert.match(render({ selectedAccounts: new Set() }), /No accounts match these filters/);
  const legacy = render({ report: { sampled_at: now, workers } });
  assert.match(legacy, /Connect a provider in Settings/);
  assert.doesNotMatch(legacy, /Legacy|old-profile|Weekly|<details/);
});

test('limits explain missing or failed quotas and exclude disabled, mismatched and API-key plan windows', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const now = 1_796_700_000;
  const oauth = { provider: 'codex', enabled: true, auth_kind: 'oauth', status: 'connected' };
  const plan = (instance_id) => ({
    provider: 'codex', instance_id, checked_at: now,
    windows: [{ id: 'week', label: 'Weekly', kind: 'weekly', used_percent: 33, resets_at: now + 600 }],
  });
  const rate_limits = {
    observed_at: now - 5,
    requests: { remaining: 22, limit: 50, reset_at: null },
    tokens: { remaining: 123, limit: null, reset_at: now - 1 },
  };
  const provider_instances = [
    { ...oauth, id: 'key', label: 'Service', auth_kind: 'api_key', rate_limits, plan_limits: plan('key') },
    { ...oauth, id: 'disabled', label: 'Off', enabled: false, plan_limits: plan('disabled') },
    { ...oauth, id: 'other', label: 'Other', plan_limits: plan('wrong-id') },
    { ...oauth, id: 'expired', label: 'Expired', status: 'expired' },
    { ...oauth, id: 'pending', label: 'Pending' },
    { ...oauth, id: 'failed', label: 'Failed', plan_limits: { ...plan('failed'), windows: [], error: 'Quota unavailable.' } },
  ];
  const render = (sampled_at, instances = provider_instances) => renderToStaticMarkup(createElement(LimitsDashboard, {
    report: { managed_only: true, sampled_at, provider_instances: instances },
  }));
  const all = render(now);
  assert.doesNotMatch(all, /<details|Account details|Service|Off|API key|requests left/);
  assert.match(all, /Reconnect in Settings/);
  assert.match(all, /No quota data yet/);
  assert.match(all, /Quota unavailable/);
  assert.doesNotMatch(all, /Weekly|% left|123<\/span> tokens left/);
  assert.doesNotMatch(render(now + 601), /requests left/);
  const expired = render(now + 601, [{ ...oauth, id: 'past', label: 'Past', plan_limits: plan('past') }]);
  assert.doesNotMatch(expired, /% left/);
  assert.match(expired, /No active quota window reported/);
});

test('Codex limits show one safe ChatGPT link and group affected accounts even with other active windows', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const guidance = 'ChatGPT token sharing does not include plan limits. Reconnect with a device code in Settings → Providers to see limits here.';
  const account = (id, provider = 'codex') => ({
    id, label: id, provider, enabled: true, auth_kind: 'oauth', status: 'connected',
    plan_limits: { instance_id: id, provider, checked_at: 1000, windows: [], error: guidance },
  });
  const claude = account('Work', 'claude');
  claude.plan_limits = { ...claude.plan_limits, error: null, windows: [
    { id: 'week', label: 'Weekly', kind: 'weekly', used_percent: 20, resets_at: 1600 },
  ] };
  const render = (provider_instances, props) => renderToStaticMarkup(createElement(LimitsDashboard, {
    report: { managed_only: true, sampled_at: 1000, provider_instances }, ...props,
  }));
  const accounts = [account('Team'), account('Personal'), claude];
  const html = render(accounts);
  const cards = html;
  assert.match(cards, /href="https:\/\/chatgpt\.com\/#settings\/Usage" target="_blank" rel="noopener noreferrer"[^>]*>Manage usage/);
  assert.equal(html.match(/Manage usage/g)?.length, 1);
  assert.ok(cards.includes('Team, Personal</span> · ' + guidance));
  assert.equal(html.split(guidance).length, 2);
  assert.match(cards, /Work · Weekly: 80% left/);
  assert.doesNotMatch(html, /Account details|<details/);
  assert.doesNotMatch(render(accounts, { hiddenProviders: new Set(['codex']) }), /ChatGPT|Team|Personal/);
  const selected = render(accounts, { selectedAccounts: new Set(['Team']) });
  assert.match(selected, /Manage usage/);
  assert.doesNotMatch(selected, /No active subscription limits|Personal|Work/);
  const mixed = render([...accounts, { ...account('Second'), plan_limits: {
    ...claude.plan_limits, provider: 'codex', instance_id: 'Second',
  } }]);
  assert.match(mixed, /aria-label="ChatGPT shared usage"/);
  assert.match(mixed, /Second · Weekly: 80% left/);
  const other = account('Other');
  other.plan_limits.error = 'Unavailable. https://example.test';
  assert.doesNotMatch(render([other]), /href="https:\/\/example\.test/);
  assert.doesNotMatch(render([
    { ...account('Off'), enabled: false },
    { ...account('Key'), auth_kind: 'api_key' },
    { ...account('Expired'), status: 'expired' },
    { ...account('Mismatch'), id: 'different' },
    account('Other', 'antigravity'),
  ]), /Manage usage/);
});

test('pooled limits weight known capacities, align segments and keep monthly credits separate', async () => {
  const { quotaPools } = await vite.ssrLoadModule('/src/lib/usagePools.ts');
  const { accountLimits } = await vite.ssrLoadModule('/src/lib/usageAccounts.ts');
  const now = 1000;
  const weekly = { kind: 'weekly', id: 'primary', label: 'Weekly', resets_at: 1800, used_percent: 60 };
  const session = { ...weekly, kind: 'session', label: 'Session', resets_at: 1400, used_percent: 10 };
  const connection = (id, plan_type, windows) => ({
    id, label: id, provider: 'codex', enabled: true, auth_kind: 'oauth', status: 'connected',
    plan_limits: { provider: 'codex', instance_id: id, checked_at: now, plan_type, windows },
  });
  const pools = (...provider_instances) => quotaPools('codex', accountLimits({ provider_instances }, 'codex'), now);
  const a = connection('Laptop', 'plus', [weekly]);
  const b = connection('Desktop', 'prolite', [session, { ...weekly, id: 'secondary', used_percent: 0 }]);
  const rows = pools(a, b);
  assert.equal(rows.length, 2);
  assert.equal(rows[0].columns[1], undefined);
  assert.equal(rows[1].remaining, 90);
  assert.deepEqual(rows[1].reset, { at: 1800, percent: 10 });
  assert.deepEqual(rows[1].columns.map((c) => c.account.name), ['Desktop', 'Laptop']);
  assert.equal(pools(a, connection('Runner', 'unknown', [{ ...weekly, used_percent: 0 }]))[0].remaining, 70);
  const monthly = { ...weekly, kind: 'monthly', label: 'Monthly' };
  const credit = { ...monthly, id: 'individual', label: 'Monthly credit limit' };
  assert.equal(pools(connection('Free', 'free', [monthly]), connection('Pro', 'pro', [credit])).length, 2);
  const full = pools(connection('Full', 'plus', [session, { ...weekly, id: 'secondary', used_percent: 100 }]));
  assert.equal(full[0].remaining, 0);
  assert.deepEqual(full[0].reset, { at: 1800, percent: 100 });
  assert.equal(pools(connection('Past', 'pro', [{ ...weekly, resets_at: now }])).length, 0);
});

test('account labels avoid raw email addresses and internal fingerprints', async () => {
  const { compactName } = await vite.ssrLoadModule('/src/lib/usageAccounts.ts');
  assert.equal(compactName('Codex (stella@example.test)'), 'Codex (SE)');
  assert.equal(compactName('acct_0123456789abcdef'), 'Account');
  assert.equal(compactName('Team'), 'Team');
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

test('T3 Code-style sidebar renders monograms, 3-line run cards, slim settled rows, and hover cards', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { deriveProjectMonogram, ProjectMonogram } = await vite.ssrLoadModule('/src/components/sidebar/ProjectMonogram.tsx');
  const {
    CollapsibleSectionHeader,
    RunHoverCard,
    SidebarRunRow,
  } = await vite.ssrLoadModule('/src/components/sidebar/SidebarRunRow.tsx');

  assert.equal(deriveProjectMonogram('factory'), 'FA');
  assert.equal(deriveProjectMonogram('automation-studio'), 'AS');
  assert.match(renderToStaticMarkup(createElement(ProjectMonogram, { name: 'factory' })), />FA</);

  const noop = () => {};
  const run = {
    run_id: 'run_abc123',
    repo: 'factory',
    task: 'Polish sidebar layout',
    issue: 42,
    blueprint: 'feature',
    risk_tier: 't1',
    builder: 'codex',
    status: 'running',
    phase: 'building',
    branch: 'feat/sidebar',
    assigned_worker_id: 'macbook-pro',
    worker_id: 'macbook-pro',
    created_at: 1_700_000_000,
    updated_at: 1_700_000_060,
    cost_usd: 0.42,
    usage: { cost_usd: 0.42, input_tokens: 1000, output_tokens: 200 },
    proof_packet: { pr_url: 'https://github.com/imsobluu/factory/pull/77' },
  };
  const worker = { worker_id: 'macbook-pro', label: 'Workstation-macOS', os: 'macos', arch: 'arm64' };

  const cardHtml = renderToStaticMarkup(createElement(SidebarRunRow, {
    run, worker, variant: 'card', isActive: true, isPinned: true, isSettled: false, isUnseen: false,
    nowMs: 1_700_000_090 * 1000, onSelect: noop, onTogglePin: noop, onSettle: noop, onUnsettle: noop,
    onHoverStart: noop, onHoverEnd: noop,
  }));
  assert.match(cardHtml, /data-testid="sidebar-row-card"/);
  assert.match(cardHtml, /Polish sidebar layout/);
  assert.match(cardHtml, /Workstation-macOS/);
  assert.match(cardHtml, /Working/);
  assert.match(cardHtml, /#42/);
  assert.match(cardHtml, /#77/);

  const slimHtml = renderToStaticMarkup(createElement(SidebarRunRow, {
    run: { ...run, status: 'pass', phase: 'done' }, worker, variant: 'slim', isActive: false,
    isPinned: false, isSettled: true, isUnseen: false, nowMs: 1_700_000_090 * 1000,
    onSelect: noop, onTogglePin: noop, onSettle: noop, onUnsettle: noop,
    onHoverStart: noop, onHoverEnd: noop,
  }));
  assert.match(slimHtml, /data-testid="sidebar-row-slim"/);
  assert.match(slimHtml, /aria-label="Un-settle run"/);

  const sectionHtml = renderToStaticMarkup(createElement(CollapsibleSectionHeader, {
    expanded: false, count: 12, onToggle: noop,
  }, 'Settled'));
  assert.match(sectionHtml, /Settled/);
  assert.match(sectionHtml, />12</);

  const hoverHtml = renderToStaticMarkup(createElement(RunHoverCard, {
    run, worker, top: 20, left: 270,
  }));
  assert.match(hoverHtml, /dropdown-glass/);
  assert.match(hoverHtml, /feat\/sidebar/);
  assert.match(hoverHtml, /PR #77/);
});

test('T3 Code-style New Run composer renders centered hero, floating composer card, context strip, and sidebar draft row', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { NewRunComposer, EMPTY_NEW_RUN_DRAFT } = await vite.ssrLoadModule('/src/components/NewRunComposer.tsx');
  const { Sidebar } = await vite.ssrLoadModule('/src/components/Sidebar.tsx');
  const noop = () => {};

  const draft = {
    ...EMPTY_NEW_RUN_DRAFT,
    repo: 'factory',
    task: 'Add health endpoint',
    issue: '99',
    blueprint: 'feature',
    builder: 'codex',
    draftPr: true,
  };
  const composerHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(NewRunComposer, { draft, onChangeDraft: noop, onEnqueued: noop }),
  ));
  assert.match(composerHtml, /data-new-run-canvas="true"/);
  assert.match(composerHtml, /What should we build in/);
  assert.match(composerHtml, /data-draft-project-trigger=""[^>]*>.*?factory/);
  assert.match(composerHtml, /Issue #99/);
  assert.match(composerHtml, /Add health endpoint/);
  assert.match(composerHtml, /Codex/);
  assert.match(composerHtml, /Feature/);
  assert.match(composerHtml, /Draft PR/);
  assert.match(composerHtml, /Preview plan/);

  const sidebarHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(Sidebar, {
      activeView: 'new-run',
      onChangeView: noop,
      onOpenNewRun: noop,
      onOpenCommandPalette: noop,
      onOpenSettings: noop,
      drafts: [{ id: 'draft_1', repo: 'factory', preview: 'Add health endpoint' }],
      activeDraftId: 'draft_1',
      onOpenDraft: noop,
      onDiscardDraft: noop,
      canGoBack: true,
      canGoForward: false,
      onGoBack: noop,
      onGoForward: noop,
      undoNotice: { summary: 'Settled,', actionLabel: 'Undo' },
      onUndo: noop,
      isDesktop: false,
      collapsed: true,
      mobileOpen: true,
      onCloseMobile: noop,
      onToggleCollapse: noop,
    }),
  ));
  assert.match(sidebarHtml, /data-testid="sidebar-draft-row"/);
  assert.match(sidebarHtml, /Add health endpoint/);
  assert.match(sidebarHtml, /aria-label="Discard draft"/);
  assert.match(sidebarHtml, /aria-label="Go back"/);
  assert.match(sidebarHtml, /aria-label="Go forward"/);
  assert.match(sidebarHtml, /data-testid="sidebar-undo-notice"/);
  assert.match(sidebarHtml, /data-slot="sidebar-restore-handle"/);
  assert.match(sidebarHtml, /data-testid="sidebar-mobile-sheet"/);

  const { SidebarControl } = await vite.ssrLoadModule('/src/components/sidebar/SidebarChrome.tsx');
  const controlHtml = renderToStaticMarkup(createElement(SidebarControl, { isOpen: true, onToggle: noop }));
  assert.match(controlHtml, /data-sidebar-control=""/);
  assert.match(controlHtml, /aria-label="Toggle sidebar"/);

  const { CommandPalette } = await vite.ssrLoadModule('/src/components/CommandPalette.tsx');
  const pickerHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(CommandPalette, {
      open: true,
      mode: 'new-run-in',
      currentRepo: 'factory',
      onClose: noop,
      onSelectRun: noop,
      onChangeView: noop,
      onOpenNewRun: noop,
      onOpenNewRunForRepo: noop,
      onOpenSettings: noop,
      theme: 'dark',
      onChangeTheme: noop,
    }),
  ));
  assert.match(pickerHtml, /data-testid="command-palette-new-run-in"/);
  assert.match(pickerHtml, /New run in…/);
  assert.match(pickerHtml, /Repositories/);
  assert.match(pickerHtml, /factory/);
  assert.match(pickerHtml, /Current/);
});

test('draft store matches T3 Code drafting lifecycle: reuse, multi-draft, retarget, sticky prefs, and frozen sidebar list', async () => {
  const storeMod = await vite.ssrLoadModule('/src/lib/draftStore.ts');
  const values = new Map();
  globalThis.window = {
    localStorage: {
      getItem: (key) => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    },
  };
  try {
    let state = storeMod.loadDraftStoreState();

    // 1. Opening a draft for a repo reuses an existing empty draft instead of duplicating it.
    const first = storeMod.openDraftForRepo(state, 'factory');
    state = first.state;
    const reused = storeMod.openDraftForRepo(state, 'factory');
    assert.equal(reused.draftId, first.draftId);
    state = reused.state;

    // 2. Empty open draft does not appear in the sidebar while empty or freshly typed into.
    assert.equal(storeMod.listSidebarDrafts(state, first.draftId, null).length, 0);

    // 3. Typing content and updating builder/blueprint persists sticky preferences.
    state = storeMod.updateDraft(state, first.draftId, (d) => ({
      ...d,
      task: 'Tighten sandbox rules',
      builder: 'claude',
      blueprint: 'security',
      draftPr: true,
    }));
    // Frozen arrival was null, so sidebar stays stable while editing the fresh draft.
    assert.equal(storeMod.listSidebarDrafts(state, first.draftId, null).length, 0);
    // Navigating away lists it in the sidebar.
    assert.equal(storeMod.listSidebarDrafts(state, null, null).length, 1);

    // 4. Opening a new draft in the SAME repo leaves the contentful draft intact and creates a fresh one inheriting sticky prefs.
    const second = storeMod.openDraftForRepo(state, 'factory');
    assert.notEqual(second.draftId, first.draftId);
    state = second.state;
    assert.equal(state.draftsById[second.draftId].builder, 'claude');
    assert.equal(state.draftsById[second.draftId].blueprint, 'security');
    assert.equal(state.draftsById[second.draftId].draftPr, true);

    // 5. Retargeting an EMPTY draft switches cleanly without stranding the old empty draft.
    const switchedEmpty = storeMod.retargetDraftRepo(state, second.draftId, 'deploydeck');
    state = switchedEmpty.state;
    assert.equal(state.draftsById[second.draftId], undefined);
    assert.equal(state.draftsById[switchedEmpty.draftId].repo, 'deploydeck');

    // 6. Retargeting a CONTENTFUL draft moves it in place to the new repo and preserves its task.
    const movedContentful = storeMod.retargetDraftRepo(state, first.draftId, 'deploydeck');
    state = movedContentful.state;
    assert.equal(movedContentful.draftId, first.draftId);
    assert.equal(state.draftsById[first.draftId].repo, 'deploydeck');
    assert.equal(state.draftsById[first.draftId].task, 'Tighten sandbox rules');

    // 7. Persisting saves only contentful drafts, sticky prefs, and last-used repo.
    storeMod.saveDraftStoreState(state);
    const reloaded = storeMod.loadDraftStoreState();
    assert.deepEqual(Object.keys(reloaded.draftsById), [first.draftId]);
    assert.equal(reloaded.sticky.builder, 'claude');
    assert.equal(reloaded.sticky.blueprint, 'security');
    assert.equal(reloaded.lastUsedRepo, 'deploydeck');
  } finally {
    delete globalThis.window;
  }
});

test('Sidebar Section 2 interactions render snoozed/woke states, inline rename, jump hints, DnD boundaries, context menus, and clickable safe PR links', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const {
    RunHoverCard,
    SidebarDragBoundary,
    SidebarRunRow,
    SidebarSectionPlaceholder,
    formatSnoozeWakeLabel,
  } = await vite.ssrLoadModule('/src/components/sidebar/SidebarRunRow.tsx');
  const { SidebarContextMenu } = await vite.ssrLoadModule('/src/components/sidebar/SidebarContextMenu.tsx');

  const noop = () => {};
  const nowMs = 1_700_000_000_000;
  const baseRun = {
    run_id: 'run_sec2',
    repo: 'factory',
    task: 'Original task title',
    issue: 12,
    blueprint: 'feature',
    risk_tier: 't1',
    builder: 'codex',
    status: 'pass',
    phase: 'done',
    branch: 'feat/sec2',
    created_at: 1_700_000_000,
    updated_at: 1_700_000_060,
    proof_packet: { pr_url: 'https://github.com/imsobluu/factory/pull/88' },
  };

  assert.equal(formatSnoozeWakeLabel(nowMs + 30_000, nowMs), '<1m');
  assert.equal(formatSnoozeWakeLabel(nowMs + 15 * 60_000, nowMs), '15m');

  const snoozedHtml = renderToStaticMarkup(createElement(SidebarRunRow, {
    run: baseRun,
    worker: null,
    variant: 'slim',
    isActive: false,
    isPinned: false,
    isSettled: false,
    isSnoozed: true,
    snoozeWakeLabel: formatSnoozeWakeLabel(nowMs + 25 * 60_000, nowMs),
    isUnseen: false,
    nowMs,
    onSelect: noop,
    onTogglePin: noop,
    onSettle: noop,
    onUnsettle: noop,
    onWake: noop,
    onHoverStart: noop,
    onHoverEnd: noop,
  }));
  assert.match(snoozedHtml, /data-testid="sidebar-row-snoozed"/);
  assert.match(snoozedHtml, />25m</);
  assert.match(snoozedHtml, /aria-label="Wake run now"/);

  const wokeHtml = renderToStaticMarkup(createElement(SidebarRunRow, {
    run: baseRun,
    worker: null,
    variant: 'card',
    customTitle: 'Custom renamed title',
    isActive: true,
    isPinned: false,
    isSettled: false,
    isWoke: true,
    isUnseen: false,
    nowMs,
    onSelect: noop,
    onTogglePin: noop,
    onSettle: noop,
    onUnsettle: noop,
    onDismissWoke: noop,
    onHoverStart: noop,
    onHoverEnd: noop,
  }));
  assert.match(wokeHtml, /Custom renamed title/);
  assert.match(wokeHtml, /aria-label="Dismiss Woke notification"/);
  assert.match(wokeHtml, /Woke/);

  const renameJumpHtml = renderToStaticMarkup(createElement(SidebarRunRow, {
    run: baseRun,
    worker: null,
    variant: 'card',
    isActive: true,
    isPinned: false,
    isSettled: false,
    isUnseen: false,
    jumpLabel: '3',
    isRenaming: true,
    renamingValue: 'Editing title',
    nowMs,
    onSelect: noop,
    onTogglePin: noop,
    onSettle: noop,
    onUnsettle: noop,
    onRenameChange: noop,
    onCommitRename: noop,
    onCancelRename: noop,
    onHoverStart: noop,
    onHoverEnd: noop,
  }));
  assert.match(renameJumpHtml, /data-testid="sidebar-rename-input"/);
  assert.match(renameJumpHtml, /value="Editing title"/);
  assert.match(renameJumpHtml, /data-testid="sidebar-jump-hint"[^>]*>3</);

  const boundaryHtml = renderToStaticMarkup(createElement(SidebarDragBoundary, {
    label: 'Pinned',
    visible: true,
    isDropTarget: true,
    onDragOver: noop,
    onDrop: noop,
  }));
  assert.match(boundaryHtml, /data-testid="sidebar-drag-boundary-pinned"/);

  const placeholderHtml = renderToStaticMarkup(createElement(SidebarSectionPlaceholder, {
    label: 'Pinned',
    isDropTarget: true,
    onDragOver: noop,
    onDrop: noop,
  }));
  assert.match(placeholderHtml, /data-testid="sidebar-drop-placeholder-pinned"/);
  assert.match(placeholderHtml, />Pinned</);

  const menuHtml = renderToStaticMarkup(createElement(SidebarContextMenu, {
    menu: {
      x: 40,
      y: 80,
      items: [
        { kind: 'item', id: 'rename', label: 'Rename', shortcut: 'F2', onSelect: noop },
        { kind: 'separator', id: 'sep-1' },
        { kind: 'item', id: 'cancel', label: 'Cancel run', tone: 'danger', onSelect: noop },
      ],
    },
    onClose: noop,
  }));
  assert.match(menuHtml, /data-testid="sidebar-context-menu"/);
  assert.match(menuHtml, /Rename/);
  assert.match(menuHtml, />F2</);
  assert.match(menuHtml, /role="separator"/);
  assert.match(menuHtml, /Cancel run/);

  const hoverSafeHtml = renderToStaticMarkup(createElement(RunHoverCard, {
    run: baseRun,
    worker: null,
    top: 20,
    left: 270,
  }));
  assert.match(hoverSafeHtml, /<a href="https:\/\/github\.com\/imsobluu\/factory\/pull\/88"[^>]*>.*?PR #88/);

  const hoverUnsafeHtml = renderToStaticMarkup(createElement(RunHoverCard, {
    run: { ...baseRun, proof_packet: { pr_url: 'javascript:alert(1)' } },
    worker: null,
    top: 20,
    left: 270,
  }));
  assert.doesNotMatch(hoverUnsafeHtml, /javascript:/);
});

test('Composer Section 3 supports model/effort picker, slash & mention menu, prompt history/stash, responsive hero, and editable base branch', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { NewRunComposer, EMPTY_NEW_RUN_DRAFT, buildExecutionOptions } = await vite.ssrLoadModule('/src/components/NewRunComposer.tsx');
  const {
    ModelEffortPicker,
    extractCatalogModels,
    formatModelTriggerLabel,
  } = await vite.ssrLoadModule('/src/components/composer/ModelEffortPicker.tsx');
  const {
    ComposerCommandMenu,
    buildMentionItems,
    buildSlashCommandItems,
    detectComposerTrigger,
  } = await vite.ssrLoadModule('/src/components/composer/ComposerCommandMenu.tsx');
  const { ComposerStashBadge, ComposerStashMenu } = await vite.ssrLoadModule('/src/components/composer/ComposerStash.tsx');
  const composerStore = await vite.ssrLoadModule('/src/lib/composerStore.ts');
  const draftStore = await vite.ssrLoadModule('/src/lib/draftStore.ts');

  const noop = () => {};

  // 1. ExecutionOptions builder omits default base branch and passes model/effort/custom base.
  assert.equal(buildExecutionOptions({ model: '', effort: '', baseBranch: 'main' }, 'main'), undefined);
  assert.deepEqual(
    buildExecutionOptions({ model: 'gpt-5.4', effort: 'high', baseBranch: 'release/v2' }, 'main'),
    { model: 'gpt-5.4', effort: 'high', base: 'release/v2' },
  );

  // 2. Catalog model extraction + trigger formatting.
  const catalog = extractCatalogModels([
    '[builder.codex]',
    'model = "gpt-5.4-custom"',
    '[[builder.routes]]',
    'cli = "claude"',
    'model = "claude-custom-4"',
  ].join('\n'));
  assert.deepEqual(catalog.codex, ['gpt-5.4-custom']);
  assert.deepEqual(catalog.claude, ['claude-custom-4']);
  assert.deepEqual(formatModelTriggerLabel('codex', 'gpt-5.4', 'high'), {
    primary: 'GPT-5.4',
    suffix: 'High',
  });

  // 3. Two-column ModelEffortPicker open state renders model list and docked effort column.
  const pickerHtml = renderToStaticMarkup(createElement(ModelEffortPicker, {
    open: true,
    builder: 'codex',
    model: 'gpt-5.4',
    effort: 'high',
    catalogToml: '[builder.codex]\nmodel = "gpt-5.4-custom"',
    onToggleOpen: noop,
    onClose: noop,
    onChangeSelection: noop,
  }));
  assert.match(pickerHtml, /data-testid="model-effort-picker"/);
  assert.match(pickerHtml, /data-model-picker-content=""/);
  assert.match(pickerHtml, /data-model-picker-effort=""/);
  assert.match(pickerHtml, /Reasoning Effort/);
  assert.match(pickerHtml, /gpt-5\.4-custom/);
  assert.match(pickerHtml, /Extra high/);

  // 4. Slash command & @ mention detection and menu rendering.
  assert.deepEqual(detectComposerTrigger('Fix /sec', 8), { kind: 'slash', query: 'sec', start: 4, end: 8 });
  assert.deepEqual(detectComposerTrigger('Check @mac', 10), { kind: 'mention', query: 'mac', start: 6, end: 10 });
  const slashItems = buildSlashCommandItems('sec');
  assert.equal(slashItems[0].label, '/security');
  const mentionItems = buildMentionItems({
    query: 'mac',
    repoNames: ['factory'],
    workers: [{ worker_id: 'w1', label: 'MacBook-Pro', os: 'macos', arch: 'arm64', tags: ['rust'], status: 'online' }],
    runs: [],
  });
  assert.equal(mentionItems[0].label, '@MacBook-Pro');
  const menuHtml = renderToStaticMarkup(createElement(ComposerCommandMenu, {
    triggerKind: 'slash',
    items: slashItems,
    selectedIndex: 0,
    onHoverIndex: noop,
    onSelect: noop,
  }));
  assert.match(menuHtml, /data-testid="composer-command-menu"/);
  assert.match(menuHtml, /\/security/);

  // 5. Prompt history & stash persistence + UI rendering.
  const values = new Map();
  globalThis.window = {
    localStorage: {
      getItem: (key) => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    },
  };
  try {
    let history = composerStore.pushPromptHistory('First task');
    history = composerStore.pushPromptHistory('Second task', history);
    history = composerStore.pushPromptHistory('First task', history);
    assert.deepEqual(history, ['First task', 'Second task']);
    assert.deepEqual(composerStore.loadPromptHistory(), ['First task', 'Second task']);

    const added = composerStore.addPromptStashEntry([], 'Refactor auth middleware', '42');
    assert.equal(added.entries.length, 1);
    assert.equal(composerStore.loadPromptStash().length, 1);
    const badgeHtml = renderToStaticMarkup(createElement(ComposerStashBadge, {
      count: added.entries.length,
      menuOpen: true,
      onToggleMenu: noop,
    }));
    assert.match(badgeHtml, /data-prompt-stash-badge="true"/);
    const stashMenuHtml = renderToStaticMarkup(createElement(ComposerStashMenu, {
      entries: added.entries,
      onRestore: noop,
      onDelete: noop,
      onClose: noop,
    }));
    assert.match(stashMenuHtml, /data-testid="composer-stash-menu"/);
    assert.match(stashMenuHtml, /Refactor auth middleware/);

    // Sticky model & effort persist into newly opened drafts; baseBranch resets on repo retarget.
    let dState = draftStore.loadDraftStoreState();
    const d1 = draftStore.openDraftForRepo(dState, 'factory');
    dState = draftStore.updateDraft(d1.state, d1.draftId, (d) => ({
      ...d,
      task: 'Implement caching',
      builder: 'codex',
      model: 'gpt-5.4',
      effort: 'high',
      baseBranch: 'release/v2',
    }));
    const d2 = draftStore.openDraftForRepo(dState, 'factory');
    assert.equal(d2.state.draftsById[d2.draftId].model, 'gpt-5.4');
    assert.equal(d2.state.draftsById[d2.draftId].effort, 'high');
    const moved = draftStore.retargetDraftRepo(d2.state, d1.draftId, 'deploydeck');
    assert.equal(moved.state.draftsById[d1.draftId].baseBranch, undefined);
  } finally {
    delete globalThis.window;
  }

  // 6. NewRunComposer renders responsive hero heading, model+effort trigger, and editable base branch trigger.
  const composerHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(NewRunComposer, {
      draft: {
        ...EMPTY_NEW_RUN_DRAFT,
        repo: 'factory',
        task: 'Verify composer Section 3',
        builder: 'codex',
        model: 'gpt-5.4',
        effort: 'high',
        baseBranch: 'release/v2',
      },
      onChangeDraft: noop,
      onEnqueued: noop,
    }),
  ));
  assert.match(composerHtml, /data-testid="draft-hero-heading"/);
  assert.match(composerHtml, /data-chat-provider-model-picker="true"/);
  assert.match(composerHtml, /GPT-5\.4/);
  assert.match(composerHtml, /· High/);
  assert.match(composerHtml, /data-testid="composer-base-branch-trigger"[^>]*>.*?release\/v2/);
});

test('CommandPalette Section 4 uses recessed panel without duplicate esc badge, groups Theme submenu, shows root repositories, and extracts match excerpts', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { CommandPalette, extractSearchMatchExcerpt } = await vite.ssrLoadModule('/src/components/CommandPalette.tsx');
  const noop = () => {};

  const rootHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(CommandPalette, {
      open: true,
      mode: 'search',
      currentRepo: 'factory',
      onClose: noop,
      onSelectRun: noop,
      onChangeView: noop,
      onOpenNewRun: noop,
      onOpenNewRunForRepo: noop,
      onOpenSettings: noop,
      theme: 'dark',
      onChangeTheme: noop,
    }),
  ));

  // Borderless input (no redundant `esc` badge inside command-input; Esc lives only in command-footer).
  const inputBlock = rootHtml.match(/data-slot="command-input"[\s\S]*?data-slot="command-panel"/)?.[0] ?? '';
  assert.ok(inputBlock.length > 0);
  assert.doesNotMatch(inputBlock, />esc</i);
  assert.match(rootHtml, /data-slot="command-panel"/);
  assert.match(rootHtml, /data-slot="command-footer"[\s\S]*?>Esc</);

  // Theme grouped under `Change theme` submenu rather than flat Theme: Light/Dark/System rows.
  assert.match(rootHtml, /Change theme/);
  assert.doesNotMatch(rootHtml, /Theme: Light/);

  // Repositories shown directly in root search results.
  assert.match(rootHtml, /data-slot="command-group-label"[^>]*>Repositories</);
  assert.match(rootHtml, /data-palette-id="repo:factory"/);

  // Search-match snippet excerpts for secondary task lines and metadata fields.
  const sampleRun = {
    run_id: 'run_excerpt99',
    repo: 'factory',
    task: 'Harden sandbox runner\nVerify Seatbelt denial for credential files under ~/.ssh',
    issue: 55,
    blueprint: 'security',
    risk_tier: 't2',
    builder: 'codex',
    status: 'pass',
    phase: 'done',
    branch: 'fix/seatbelt-audit',
    created_at: 1_700_000_000,
    updated_at: 1_700_000_060,
  };
  assert.equal(extractSearchMatchExcerpt(sampleRun, []), null);
  assert.equal(extractSearchMatchExcerpt(sampleRun, ['sandbox']), null);

  const bodyExcerpt = extractSearchMatchExcerpt(sampleRun, ['seatbelt']);
  assert.ok(bodyExcerpt);
  assert.equal(bodyExcerpt.label, undefined);
  assert.match(bodyExcerpt.text, /Seatbelt denial/);

  const branchExcerpt = extractSearchMatchExcerpt(sampleRun, ['audit']);
  assert.ok(branchExcerpt);
  assert.equal(branchExcerpt.label, 'Branch');
  assert.equal(branchExcerpt.text, 'fix/seatbelt-audit');
});

test('Section 5 renders full-page SettingsView with secondary sidebar, borderless WorkspacePageHeader views, and framed RunInspector card', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { SettingsView } = await vite.ssrLoadModule('/src/components/SettingsView.tsx');
  const { FleetView } = await vite.ssrLoadModule('/src/components/FleetView.tsx');
  const { CompactionView } = await vite.ssrLoadModule('/src/components/CompactionView.tsx');
  const { RunInspector } = await vite.ssrLoadModule('/src/components/RunInspector.tsx');
  const { TopBar } = await vite.ssrLoadModule('/src/components/TopBar.tsx');
  const { Sidebar } = await vite.ssrLoadModule('/src/components/Sidebar.tsx');
  const noop = () => {};

  const settingsHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(SettingsView, {
      isDesktop: false,
      coordinatorUrl: '',
      onSaveCoordinatorUrl: async () => {},
      theme: 'dark',
      onChangeTheme: noop,
      sidebarCollapsed: false,
      onOpenConfig: noop,
    }),
  ));
  assert.match(settingsHtml, /data-testid="settings-view"/);
  assert.match(settingsHtml, /data-slot="workspace-page-header"/);
  assert.match(settingsHtml, /data-testid="settings-sidebar"/);
  assert.match(settingsHtml, /aria-label="Settings sections"/);
  assert.match(settingsHtml, />General</);
  assert.match(settingsHtml, />Connection</);
  assert.match(settingsHtml, />Authentication</);
  assert.match(settingsHtml, />About</);
  assert.match(settingsHtml, /Keyboard shortcuts/);

  // Sidebar shows utility Back button when activeView === 'settings'.
  const sidebarSettingsHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(Sidebar, {
      activeView: 'settings',
      onChangeView: noop,
      onOpenNewRun: noop,
      onOpenCommandPalette: noop,
      onOpenSettings: noop,
      isDesktop: false,
      collapsed: false,
      onToggleCollapse: noop,
    }),
  ));
  assert.match(sidebarSettingsHtml, />Back</);

  const fleetHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(FleetView, { onOpenNewRun: noop, sidebarCollapsed: true }),
  ));
  assert.match(fleetHtml, /data-slot="workspace-page-header"/);
  assert.match(fleetHtml, />Fleet</);

  const compactionHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(CompactionView, { onEnqueueCompact: noop, sidebarCollapsed: false }),
  ));
  assert.match(compactionHtml, /data-slot="workspace-page-header"/);
  assert.match(compactionHtml, />Compaction</);

  const inspectorHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(RunInspector, { open: true, onClose: noop }),
  ));
  assert.match(inspectorHtml, /data-thread-details-card=""/);
  assert.match(inspectorHtml, /Run Details/);

  const topBarHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(TopBar, {
      activeView: 'runs',
      sidebarCollapsed: false,
      inspectorOpen: true,
      onToggleInspector: noop,
    }),
  ));
  assert.match(topBarHtml, /data-slot="chat-header"/);
  assert.doesNotMatch(topBarHtml, /border-b border-line-subtle/);
});

test('Audit parity fixes keep shared repo pins, single Settings sidebar, flush dialog-glass palette, non-form composer shell, and borderless Issues/Usage headers', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { CommandPalette } = await vite.ssrLoadModule('/src/components/CommandPalette.tsx');
  const { NewRunComposer, EMPTY_NEW_RUN_DRAFT } = await vite.ssrLoadModule('/src/components/NewRunComposer.tsx');
  const { buildSlashCommandItems } = await vite.ssrLoadModule('/src/components/composer/ComposerCommandMenu.tsx');
  const { SettingsView, SettingsSidebar } = await vite.ssrLoadModule('/src/components/SettingsView.tsx');
  const { RunInspector } = await vite.ssrLoadModule('/src/components/RunInspector.tsx');
  const { IssuesView } = await vite.ssrLoadModule('/src/components/IssuesView.tsx');
  const { UsageView } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const pinnedStore = await vite.ssrLoadModule('/src/lib/pinnedReposStore.ts');
  const draftStore = await vite.ssrLoadModule('/src/lib/draftStore.ts');
  const noop = () => {};

  // 1. Shared pinnedReposStore syncs and deduplicates across consumers.
  const values = new Map();
  globalThis.window = {
    localStorage: {
      getItem: (key) => values.get(key) ?? null,
      setItem: (key, value) => values.set(key, value),
    },
  };
  try {
    pinnedStore.setPinnedRepos(['factory', 'factory', 'deploydeck']);
    assert.deepEqual(pinnedStore.getPinnedReposSnapshot(), ['factory', 'deploydeck']);
    pinnedStore.togglePinnedRepo('factory');
    assert.deepEqual(pinnedStore.getPinnedReposSnapshot(), ['deploydeck']);

    // 2. Typing text in updateDraft does not clobber sticky preferences.
    let dState = draftStore.loadDraftStoreState();
    const d1 = draftStore.openDraftForRepo(dState, 'factory');
    dState = draftStore.updateDraft(d1.state, d1.draftId, (d) => ({ ...d, builder: 'claude', blueprint: 'security' }));
    const stickyBefore = dState.sticky;
    dState = draftStore.updateDraft(dState, d1.draftId, (d) => ({ ...d, task: 'Just typing' }));
    assert.equal(dState.sticky, stickyBefore);
  } finally {
    delete globalThis.window;
  }

  // 3. Slash command menu exposes all 17 commands without truncating to 8.
  assert.ok(buildSlashCommandItems('').length >= 17);

  // 4. NewRunComposer uses <div data-slot="composer-shell"> (not <form>) so Enter in popovers never submits.
  const composerHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(NewRunComposer, {
      draft: { ...EMPTY_NEW_RUN_DRAFT, repo: 'factory' },
      onChangeDraft: noop,
      onEnqueued: noop,
    }),
  ));
  assert.match(composerHtml, /<div[^>]*data-slot="composer-shell"/);
  assert.doesNotMatch(composerHtml, /<form[^>]*data-slot="composer-shell"/);

  // 5. CommandPalette uses dialog-glass + dialog-backdrop and flush transparent CommandPanel.
  const paletteHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(CommandPalette, {
      open: true,
      mode: 'search',
      currentRepo: 'factory',
      onClose: noop,
      onSelectRun: noop,
      onChangeView: noop,
      onOpenNewRun: noop,
      onOpenNewRunForRepo: noop,
      onOpenSettings: noop,
      theme: 'light',
      onChangeTheme: noop,
    }),
  ));
  assert.match(paletteHtml, /dialog-backdrop/);
  assert.match(paletteHtml, /dialog-glass/);
  assert.match(paletteHtml, /data-slot="command-panel"[^>]*bg-transparent/);

  // 6. SettingsView hides inline sidebar when hosted in App's single sidebar slot and omits reference product copy.
  const settingsNoInline = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(SettingsView, {
      isDesktop: false,
      coordinatorUrl: '',
      onSaveCoordinatorUrl: async () => {},
      theme: 'light',
      onChangeTheme: noop,
      showInlineSidebar: false,
    }),
  ));
  assert.doesNotMatch(settingsNoInline, /data-testid="settings-sidebar"/);
  assert.doesNotMatch(settingsNoInline, /T3 Code-aligned/);
  const settingsSidebarHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(SettingsSidebar, { activeSection: 'general', onSelectSection: noop, onBack: noop }),
  ));
  assert.match(settingsSidebarHtml, /data-testid="settings-sidebar"/);
  assert.match(settingsSidebarHtml, />Back</);

  // 7. RunInspector uses dropdown-glass without double vertical seam; Issues & Usage use borderless WorkspacePageHeader.
  const inspectorHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(RunInspector, { open: true, onClose: noop }),
  ));
  assert.match(inspectorHtml, /data-thread-details-card=""[^>]*dropdown-glass/);
  assert.match(inspectorHtml, /data-no-seam="true"/);

  const issuesHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(IssuesView, { onRunIssue: noop, onSelectRun: noop }),
  ));
  assert.match(issuesHtml, /data-slot="workspace-page-header"/);

  const usageHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(UsageView, { tab: 'cost', onTab: noop }),
  ));
  assert.match(usageHtml, /data-slot="workspace-page-header"/);
});

test('Settings Providers client API and SSR view render Codex, Claude, and Antigravity cards and account statuses', async (t) => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { ApiError, createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { SettingsView } = await vite.ssrLoadModule('/src/components/SettingsView.tsx');
  const {
    ProvidersSettingsSection,
    formatProviderStatus,
  } = await vite.ssrLoadModule('/src/components/settings/ProvidersSettingsSection.tsx');

  const sampleProvider = {
    id: 'codex/prod-1',
    provider: 'codex',
    label: 'OpenAI Production',
    auth_kind: 'api_key',
    account_fingerprint: 'acct_0123456789abcdef',
    display_identity: 'org-factory',
    priority: 100,
    enabled: true,
    status: 'connected',
    created_at: 1_796_700_000,
    updated_at: 1_796_700_000,
  };
  const disabledProvider = { ...sampleProvider, enabled: false, status: 'disabled' };
  const testResult = { ok: true, message: 'Valid OpenAI API key', provider: sampleProvider };

  const responses = [
    Response.json({ providers: [sampleProvider] }),
    Response.json({ provider: sampleProvider }, { status: 201 }),
    Response.json({ provider: disabledProvider }),
    Response.json(testResult),
    Response.json({ deleted: true }),
    Response.json({ error: 'Invalid API key' }, { status: 400 }),
  ];
  const fetchMock = t.mock.method(globalThis, 'fetch', async () => responses.shift());
  const controller = new AbortController();
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787', token: 'fixture-token' });

  assert.deepEqual(await client.providers(controller.signal), { providers: [sampleProvider] });
  const connectPayload = {
    provider: 'codex',
    label: 'OpenAI Production',
    api_key: 'fixture-provider-secret',
    base_url: 'https://api.openai.com/v1',
    priority: 10,
    validate: true,
  };
  assert.deepEqual(await client.connectProviderApiKey(connectPayload), { provider: sampleProvider });
  assert.deepEqual(await client.updateProvider(sampleProvider.id, { enabled: false }), { provider: disabledProvider });
  assert.deepEqual(await client.testProvider(sampleProvider.id), testResult);
  assert.deepEqual(await client.deleteProvider(sampleProvider.id), { deleted: true });
  await assert.rejects(client.connectProviderApiKey(connectPayload), (err) => (
    err instanceof ApiError && err.status === 400 && err.message === 'Invalid API key'
  ));
  assert.throws(() => client.deleteProvider('..'), TypeError);

  const calls = fetchMock.mock.calls.map((call) => call.arguments);
  assert.deepEqual(
    calls.slice(0, 5).map(([url, init]) => [new URL(url).pathname, init.method ?? 'GET']),
    [
      ['/api/v1/providers', 'GET'],
      ['/api/v1/providers', 'POST'],
      ['/api/v1/providers/codex%2Fprod-1', 'PATCH'],
      ['/api/v1/providers/codex%2Fprod-1/test', 'POST'],
      ['/api/v1/providers/codex%2Fprod-1', 'DELETE'],
    ],
  );
  assert.deepEqual(JSON.parse(calls[1][1].body), connectPayload);
  assert.deepEqual(JSON.parse(calls[2][1].body), { enabled: false });
  assert.equal(calls[0][1].signal, controller.signal);
  for (const [, init] of calls.slice(0, 5)) {
    assert.equal(init.headers.get('authorization'), 'Bearer fixture-token');
  }

  assert.equal(formatProviderStatus('cooldown', 245).label, 'Cooldown 5m');
  assert.equal(formatProviderStatus('connected').label, 'Connected');
  assert.equal(formatProviderStatus('expired').label, 'Expired');
  assert.equal(formatProviderStatus('error').label, 'Error');
  assert.equal(formatProviderStatus('disabled').label, 'Disabled');

  const noop = () => {};
  const settingsProvidersHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(SettingsView, {
      isDesktop: false,
      coordinatorUrl: '',
      onSaveCoordinatorUrl: async () => {},
      theme: 'dark',
      onChangeTheme: noop,
      initialSection: 'providers',
    }),
  ));
  assert.match(settingsProvidersHtml, /data-testid="settings-view"/);
  assert.match(settingsProvidersHtml, /data-testid="settings-providers-section"/);
  assert.match(settingsProvidersHtml, />General<[\s\S]*?>Providers<[\s\S]*?>Connection</);
  assert.match(settingsProvidersHtml, /data-testid="provider-card-codex"[\s\S]*?Codex[\s\S]*?OpenAI/);
  assert.match(settingsProvidersHtml, /data-testid="provider-card-claude"[\s\S]*?Claude[\s\S]*?Anthropic/);
  assert.match(settingsProvidersHtml, /data-testid="provider-card-antigravity"[\s\S]*?Antigravity[\s\S]*?Google Gemini/);
  assert.equal(settingsProvidersHtml.match(/Connect API Key/g)?.length, 3);
  assert.doesNotMatch(settingsProvidersHtml, /coming in Milestone 1B/);
  assert.match(settingsProvidersHtml, /Sign in with ChatGPT/);
  assert.match(settingsProvidersHtml, /Device code/);
  assert.match(settingsProvidersHtml, /Sign in with Claude/);
  assert.match(settingsProvidersHtml, /Sign in with Google/);

  const populatedHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(ProvidersSettingsSection, {
      initialProviders: [
        sampleProvider,
        {
          id: 'claude-cooldown',
          provider: 'claude',
          label: 'Anthropic Backup',
          auth_kind: 'oauth',
          account_fingerprint: 'acct_claude_fp',
          display_identity: null,
          priority: 20,
          enabled: true,
          status: 'cooldown',
          cooldown_remaining_sec: 180,
          last_error: '429 rate limited',
          created_at: 1_796_700_000,
          updated_at: 1_796_700_000,
        },
        {
          id: 'agy-disabled',
          provider: 'antigravity',
          label: 'Gemini Key',
          auth_kind: 'api_key',
          priority: 30,
          enabled: false,
          status: 'disabled',
          created_at: 1_796_700_000,
          updated_at: 1_796_700_000,
        },
      ],
    }),
  ));
  assert.match(populatedHtml, /OpenAI Production/);
  assert.match(populatedHtml, /org-factory/);
  assert.match(populatedHtml, />API Key</);
  assert.match(populatedHtml, />OAuth</);
  assert.match(populatedHtml, /acct_claude_fp/);
  assert.match(populatedHtml, /Cooldown 3m/);
  assert.match(populatedHtml, /429 rate limited/);
  assert.match(populatedHtml, />Reconnect</);
  assert.match(populatedHtml, />Test</);
  assert.match(populatedHtml, />Disable</);
  assert.match(populatedHtml, />Enable</);
  assert.match(populatedHtml, />Remove</);
});

test('Milestone 1B OAuth client API, safe URL validation, interactive flow panels, Reconnect, and sidebar provider health indicator', async (t) => {
  const { readFileSync } = await import('node:fs');
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { SettingsSidebar } = await vite.ssrLoadModule('/src/components/SettingsView.tsx');
  const { Sidebar } = await vite.ssrLoadModule('/src/components/Sidebar.tsx');
  const {
    ProvidersSettingsSection,
    safeOAuthUrl,
    providerHealthSeverity,
    formatAuthFlowStatus,
  } = await vite.ssrLoadModule('/src/components/settings/ProvidersSettingsSection.tsx');

  // 1. OAuth client methods use exact wire strings and unwrap `{ flow }`.
  const startedFlow = {
    flow_id: 'flow_codex_1',
    provider: 'codex',
    method: 'oauth_pkce',
    status: 'pending_browser',
    auth_url: 'https://auth.openai.com/oauth/authorize?client_id=test',
    poll_interval_sec: 2,
    instructions: 'Complete sign-in in your browser.',
    expires_at: 1_796_700_600,
  };
  const deviceFlow = {
    flow_id: 'flow_device_2',
    provider: 'codex',
    method: 'oauth_device_code',
    status: 'pending_device_code',
    verification_uri: 'https://auth.openai.com/codex/device',
    user_code: 'ABCD-1234',
    poll_interval_sec: 5,
    instructions: 'Enter the code on OpenAI to authorize.',
    expires_at: 1_796_700_900,
  };
  const completedInstance = {
    id: 'codex-oauth-1',
    provider: 'codex',
    label: 'ChatGPT Plus',
    auth_kind: 'oauth',
    display_identity: 'dev@example.com',
    priority: 10,
    enabled: true,
    status: 'connected',
    created_at: 1_796_700_000,
    updated_at: 1_796_700_050,
  };
  const completedFlow = {
    ...startedFlow,
    status: 'completed',
    instance: completedInstance,
  };
  const responses = [
    Response.json({ flow: startedFlow }, { status: 201 }),
    Response.json({ flow: deviceFlow }, { status: 201 }),
    Response.json({ flow: completedFlow }),
    Response.json({ flow: completedFlow }),
  ];
  const fetchMock = t.mock.method(globalThis, 'fetch', async () => responses.shift());
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787', token: 'fixture-token' });

  const startReq = {
    provider: 'codex',
    method: 'oauth_pkce',
    reconnect_instance_id: 'codex-oauth-1',
    callback_base_url: 'https://console.example.com',
  };
  assert.deepEqual(await client.startProviderAuth(startReq), startedFlow);
  assert.deepEqual(
    await client.startProviderAuth({ provider: 'codex', method: 'oauth_device_code' }),
    deviceFlow,
  );
  assert.deepEqual(await client.pollProviderAuth('flow_codex_1'), completedFlow);
  assert.deepEqual(
    await client.completeProviderAuth('flow_codex_1', 'https://console.example.com/callback?code=abc&state=xyz'),
    completedFlow,
  );
  await assert.rejects(client.pollProviderAuth('..'), TypeError);
  await assert.rejects(client.completeProviderAuth('', 'abc'), TypeError);

  const calls = fetchMock.mock.calls.map((call) => call.arguments);
  assert.deepEqual(
    calls.map(([url, init]) => [new URL(url).pathname, init.method ?? 'GET']),
    [
      ['/api/v1/providers/auth/start', 'POST'],
      ['/api/v1/providers/auth/start', 'POST'],
      ['/api/v1/providers/auth/flow_codex_1', 'GET'],
      ['/api/v1/providers/auth/flow_codex_1/complete', 'POST'],
    ],
  );
  assert.deepEqual(JSON.parse(calls[0][1].body), startReq);
  assert.deepEqual(JSON.parse(calls[1][1].body), { provider: 'codex', method: 'oauth_device_code' });
  assert.equal(calls[2][1].cache, 'no-store');
  assert.deepEqual(JSON.parse(calls[3][1].body), {
    code_or_url: 'https://console.example.com/callback?code=abc&state=xyz',
  });
  for (const [, init] of calls) {
    assert.equal(init.headers.get('authorization'), 'Bearer fixture-token');
  }

  // 2. Strict safeOAuthUrl validation.
  assert.equal(safeOAuthUrl('https://claude.ai/oauth/authorize?code=1'), 'https://claude.ai/oauth/authorize?code=1');
  assert.equal(safeOAuthUrl('http://localhost:8787/callback'), 'http://localhost:8787/callback');
  assert.equal(safeOAuthUrl('http://127.0.0.1:8787/callback'), 'http://127.0.0.1:8787/callback');
  assert.equal(safeOAuthUrl('http://evil.example.com/oauth'), null);
  assert.equal(safeOAuthUrl('http://localhost.evil.example.com/oauth'), null);
  assert.equal(safeOAuthUrl('javascript:alert(1)'), null);
  assert.equal(safeOAuthUrl('data:text/html,<script>alert(1)</script>'), null);
  assert.equal(safeOAuthUrl('https://user:pass@example.com/oauth'), null);
  assert.equal(safeOAuthUrl('/relative/path'), null);
  assert.equal(formatAuthFlowStatus('pending_device_code').pending, true);
  assert.equal(formatAuthFlowStatus('expired').pending, false);

  // 3. Active flow panels render device code, code paste, PKCE fallback, error state, and strip unsafe URLs.
  const expiredOAuth = {
    ...completedInstance,
    id: 'codex-expired',
    label: 'ChatGPT Expired',
    status: 'expired',
  };
  const erroredOAuth = {
    ...completedInstance,
    id: 'claude-err',
    provider: 'claude',
    label: 'Claude Pro',
    status: 'error',
    last_error: 'refresh token revoked',
  };
  const flowsHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(ProvidersSettingsSection, {
      initialProviders: [expiredOAuth, erroredOAuth],
      initialActiveFlows: {
        codex: deviceFlow,
        claude: {
          flow_id: 'flow_claude_3',
          provider: 'claude',
          method: 'oauth_code_paste',
          status: 'pending_code_paste',
          auth_url: 'https://claude.ai/oauth/authorize?state=abc',
          instructions: 'Sign in with Claude and paste the authorization code.',
          expires_at: 1_796_700_900,
        },
        antigravity: {
          flow_id: 'flow_agy_4',
          provider: 'antigravity',
          method: 'oauth_pkce',
          status: 'pending_browser',
          auth_url: 'javascript:alert(1)',
          poll_interval_sec: 4,
          expires_at: 1_796_700_900,
        },
      },
    }),
  ));
  assert.match(flowsHtml, /data-testid="provider-auth-flow-codex"/);
  assert.match(flowsHtml, /data-testid="device-user-code"[^>]*>ABCD-1234</);
  assert.match(flowsHtml, /Open verification page/);
  assert.match(flowsHtml, /href="https:\/\/auth\.openai\.com\/codex\/device"/);
  assert.match(flowsHtml, /rel="noopener noreferrer"/);
  assert.match(flowsHtml, /Checking authorization every 5s/);
  assert.match(flowsHtml, /data-testid="provider-auth-flow-claude"/);
  assert.match(flowsHtml, /Paste authorization code or callback URL/);
  assert.match(flowsHtml, /Complete sign-in/);
  assert.match(flowsHtml, /href="https:\/\/claude\.ai\/oauth\/authorize\?state=abc"/);
  assert.match(flowsHtml, /data-testid="provider-auth-flow-antigravity"/);
  assert.doesNotMatch(flowsHtml, /javascript:/);
  assert.match(flowsHtml, /Fallback: Paste authorization code or callback URL/);
  assert.match(flowsHtml, /Cancel flow/);
  assert.equal(flowsHtml.match(/>Reconnect</g)?.length, 2);

  // 4. Failed/expired flow alert renders clearly.
  const failedFlowHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    null,
    createElement(ProvidersSettingsSection, {
      initialActiveFlows: {
        codex: {
          ...startedFlow,
          status: 'failed',
          error: 'OAuth state mismatch',
        },
      },
    }),
  ));
  assert.match(failedFlowHtml, /OAuth state mismatch/);
  assert.doesNotMatch(failedFlowHtml, /Complete sign-in in your browser/);
  assert.match(failedFlowHtml, /Dismiss/);

  // 5. Sidebar provider health indicator shows amber dot for expired, red dot for error, and none when healthy.
  assert.equal(providerHealthSeverity([completedInstance]), null);
  assert.equal(providerHealthSeverity([completedInstance, expiredOAuth]), 'expired');
  assert.equal(providerHealthSeverity([expiredOAuth, erroredOAuth]), 'error');

  const noop = () => {};
  const healthySidebar = renderToStaticMarkup(createElement(
    FactoryProvider,
    { initialProviders: [completedInstance] },
    createElement(SettingsSidebar, { activeSection: 'general', onSelectSection: noop }),
  ));
  assert.doesNotMatch(healthySidebar, /data-testid="sidebar-providers-health-dot"/);

  const expiredSidebar = renderToStaticMarkup(createElement(
    FactoryProvider,
    { initialProviders: [expiredOAuth] },
    createElement(SettingsSidebar, { activeSection: 'general', onSelectSection: noop }),
  ));
  assert.match(expiredSidebar, /data-testid="sidebar-providers-health-dot"[^>]*dot-queued/);
  assert.match(expiredSidebar, /aria-label="Provider account expired"/);

  const errorSidebar = renderToStaticMarkup(createElement(
    FactoryProvider,
    { initialProviders: [expiredOAuth, erroredOAuth] },
    createElement(SettingsSidebar, { activeSection: 'general', onSelectSection: noop }),
  ));
  assert.match(errorSidebar, /data-testid="sidebar-providers-health-dot"[^>]*dot-block/);
  assert.match(errorSidebar, /aria-label="Provider account error"/);

  const mainSidebarWithError = renderToStaticMarkup(createElement(
    FactoryProvider,
    { initialProviders: [erroredOAuth] },
    createElement(Sidebar, {
      activeView: 'runs',
      onChangeView: noop,
      onOpenNewRun: noop,
      onOpenCommandPalette: noop,
      onOpenSettings: noop,
      isDesktop: false,
      collapsed: false,
      onToggleCollapse: noop,
    }),
  ));
  assert.match(mainSidebarWithError, /Connection Settings \(provider error\)/);

  // 6. Security check: zero innerHTML, outerHTML, document.write, or eval in provider auth UI sources.
  const webRoot = fileURLToPath(new URL('..', import.meta.url));
  for (const relPath of [
    'src/components/settings/ProvidersSettingsSection.tsx',
    'src/components/SettingsView.tsx',
    'src/api/client.ts',
    'src/components/sidebar/SidebarChrome.tsx',
  ]) {
    const src = readFileSync(new URL(`../${relPath}`, import.meta.url), 'utf8');
    assert.doesNotMatch(src, /\b(innerHTML|outerHTML|document\.write|eval)\b/, `${relPath} must not use unsafe DOM/eval APIs`);
  }
  assert.ok(webRoot.length > 0);
});

test('device approval polling survives fleet rerenders, retries outages and reports missing flows', async (t) => {
  const { act, createElement } = await import('react');
  const { createRoot } = await import('react-dom/client');
  const { ProviderAuthFlowPanel } = await vite.ssrLoadModule('/src/components/settings/ProvidersSettingsSection.tsx');
  const { ApiError } = await vite.ssrLoadModule('/src/api/client.ts');

  // Mount the real effects. The panel only needs inert nodes and a clock.
  const noop = () => {};
  const nodes = [];
  const doc = {
    nodeType: 9, addEventListener: noop,
    createTextNode: (text) => ({ nodeType: 3, nodeValue: text }),
    createElement(tag) {
      const node = {
        nodeType: 1, ownerDocument: doc, tagName: tag.toUpperCase(), namespaceURI: 'http://www.w3.org/1999/xhtml',
        addEventListener: noop, setAttribute: noop, removeAttribute: noop,
        appendChild: noop, removeChild: noop, insertBefore: noop,
      };
      nodes.push(node);
      return node;
    },
    createElementNS: (_, tag) => doc.createElement(tag),
  };
  globalThis.window = { document: doc, HTMLIFrameElement: class {} };
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const root = createRoot(doc.createElement('div'));
  t.after(async () => {
    await act(async () => root.unmount());
    delete globalThis.window;
    delete globalThis.IS_REACT_ACT_ENVIRONMENT;
  });
  t.mock.timers.enable({ apis: ['setInterval', 'setTimeout'] });
  const advance = (ms) => act(async () => t.mock.timers.tick(ms));
  const polls = [];
  const updates = [];
  const client = {
    pollProviderAuth(id, signal) {
      const poll = Promise.withResolvers();
      signal.addEventListener('abort', () => poll.reject(signal.reason));
      polls.push({ ...poll, signal, id });
      return poll.promise;
    },
  };
  const flow = {
    flow_id: 'first', provider: 'codex', method: 'oauth_device_code', status: 'pending_device_code',
    poll_interval_sec: 5, expires_at: Math.floor(Date.now() / 1000) + 600,
  };
  const render = (generation, id = flow.flow_id, status = flow.status) => act(async () => root.render(createElement(ProviderAuthFlowPanel, {
    meta: { id: 'codex' }, client, flow: { ...flow, flow_id: id, status },
    onFlowUpdate: (next) => updates.push([generation, next.status]), onCancel: noop,
  })));

  await render(0);
  for (let generation = 1; generation <= 4; generation++) {
    await advance(3000);
    await render(generation);
  }
  assert.equal(polls.length, 1);
  assert.equal(polls[0].signal.aborted, false);
  await act(async () => polls[0].resolve({ ...flow, status: 'completed' }));
  assert.deepEqual(updates, [[4, 'completed']]);

  await render(5, 'second');
  await advance(5000);
  await act(async () => polls[1].reject(new ApiError(503, 'unavailable')));
  assert.ok(nodes.some((node) => node.textContent?.includes('Retrying automatically')));
  await advance(5000);
  assert.equal(polls[2].id, 'second');
  await advance(45_000);
  assert.equal(polls[2].signal.aborted, true);
  await advance(5000);
  assert.equal(polls[3].signal.aborted, false);
  await render(6, 'third');
  assert.equal(polls[3].signal.aborted, true);
  await advance(5000);
  await act(async () => polls[4].reject(new ApiError(404, 'flow not found')));
  assert.deepEqual(updates, [[4, 'completed'], [6, 'expired']]);
  await render(7, 'third', 'expired');
  await advance(5000);
  assert.equal(polls.length, 5);
  await render(8, 'fourth');
  await advance(5000);
  await act(async () => root.render(null));
  assert.equal(polls[5].signal.aborted, true);
});

test('Milestone 2B live provider models API, ModelEffortPicker priority + dynamic efforts, and quota auto-resume wait indicators', async (t) => {
  const { readFileSync } = await import('node:fs');
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { ApiError, createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const {
    ModelEffortPicker,
    buildModelsByProvider,
    formatModelTriggerLabel,
    resolveEffortOptions,
  } = await vite.ssrLoadModule('/src/components/composer/ModelEffortPicker.tsx');
  const { NewRunComposer, EMPTY_NEW_RUN_DRAFT } = await vite.ssrLoadModule('/src/components/NewRunComposer.tsx');
  const {
    formatCompactQuotaWait,
    formatQuotaWait,
    runQuotaWaitLabel,
  } = await vite.ssrLoadModule('/src/lib/format.ts');
  const { RunThreadView } = await vite.ssrLoadModule('/src/components/RunThreadView.tsx');
  const { TopBar } = await vite.ssrLoadModule('/src/components/TopBar.tsx');
  const { SidebarRunRow, RunHoverCard } = await vite.ssrLoadModule('/src/components/sidebar/SidebarRunRow.tsx');

  // 1. getProviderModels() client request, graceful 404 & empty-body fallback, and non-404 error propagation.
  const liveCatalogs = [
    {
      provider: 'codex',
      updated_at: 1_796_700_100,
      models: [
        {
          id: 'gpt-5.5-codex',
          display_name: 'GPT-5.5 Codex',
          is_default: true,
          supported_efforts: ['low', 'medium', 'high'],
          default_effort: 'medium',
        },
        {
          id: 'gpt-5.4',
          display_name: 'GPT-5.4 Live',
          is_default: false,
          supported_efforts: ['low', 'high'],
          default_effort: 'high',
        },
      ],
    },
  ];
  const responses = [
    Response.json({ providers: liveCatalogs }),
    new Response(JSON.stringify({ error: 'Not Found' }), { status: 404 }),
    new Response('', { status: 200 }),
    new Response(JSON.stringify({ error: 'Server failed' }), { status: 500 }),
  ];
  const fetchMock = t.mock.method(globalThis, 'fetch', async () => responses.shift());
  const controller = new AbortController();
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787', token: 'fixture-token' });

  assert.deepEqual(await client.getProviderModels(controller.signal), liveCatalogs);
  assert.deepEqual(await client.getProviderModels(controller.signal), []);
  assert.deepEqual(await client.getProviderModels(controller.signal), []);
  await assert.rejects(client.getProviderModels(controller.signal), (err) => (
    err instanceof ApiError && err.status === 500
  ));
  const [url0, init0] = fetchMock.mock.calls[0].arguments;
  assert.equal(new URL(url0).pathname, '/api/v1/providers/models');
  assert.equal(init0.headers.get('authorization'), 'Bearer fixture-token');
  assert.equal(init0.signal, controller.signal);

  // 2. buildModelsByProvider merges Provider default -> Live fleet -> factory.toml -> fallbacks without duplicates.
  const merged = buildModelsByProvider({
    providerModels: liveCatalogs,
    catalogToml: '[builder.codex]\nmodel = "gpt-5.4-toml"\n[[builder.routes]]\ncli = "codex"\nmodel = "gpt-5.4"',
    builder: 'codex',
    model: 'gpt-5.4',
  });
  assert.deepEqual(
    merged.codex.map((entry) => entry.model),
    ['', 'gpt-5.5-codex', 'gpt-5.4', 'gpt-5.4-toml', 'gpt-5.3-codex', 'gpt-5.4-mini'],
  );
  assert.equal(merged.codex[0].subtitle, 'Live default: gpt-5.5-codex');
  assert.equal(merged.codex[1].badge, 'Default');
  assert.equal(merged.codex[2].badge, 'Live');
  assert.equal(merged.codex[2].label, 'GPT-5.4 Live');
  // Provider without live catalog seamlessly retains built-in defaults.
  assert.equal(merged.claude[0].subtitle, 'Use configured Claude default');
  assert.equal(merged.claude[1].model, 'claude-opus-4-6');

  // Dynamic effort resolution for selected live model, provider default, and fallback model.
  const selectedEfforts = resolveEffortOptions(merged.codex[2]);
  assert.deepEqual(selectedEfforts.map((e) => e.value), ['', 'low', 'high']);
  assert.equal(selectedEfforts[2].isModelDefault, true);
  const defaultEfforts = resolveEffortOptions(merged.codex[0]);
  assert.deepEqual(defaultEfforts.map((e) => e.value), ['', 'low', 'medium', 'high']);
  assert.equal(defaultEfforts[2].isModelDefault, true);
  assert.equal(resolveEffortOptions(merged.claude[1]).length, 5);

  assert.deepEqual(formatModelTriggerLabel('codex', 'gpt-5.5-codex', 'high', liveCatalogs), {
    primary: 'GPT-5.5 Codex',
    suffix: 'High',
  });

  // 3. ModelEffortPicker SSR renders live models ahead of fallbacks, live default subtitle, and dynamic efforts.
  const noop = () => {};
  const pickerHtml = renderToStaticMarkup(createElement(ModelEffortPicker, {
    open: true,
    builder: 'codex',
    model: 'gpt-5.4',
    effort: 'high',
    catalogToml: '[builder.codex]\nmodel = "gpt-5.4-toml"',
    providerModels: liveCatalogs,
    onToggleOpen: noop,
    onClose: noop,
    onChangeSelection: noop,
  }));
  assert.match(pickerHtml, /Live default: gpt-5\.5-codex/);
  assert.match(pickerHtml, /GPT-5\.5 Codex/);
  assert.match(pickerHtml, /data-model-badge="default"[^>]*>Default</);
  assert.match(pickerHtml, /data-model-badge="live"[^>]*>Live</);
  assert.ok(pickerHtml.indexOf('GPT-5.5 Codex') < pickerHtml.indexOf('gpt-5.4-toml'));
  assert.ok(pickerHtml.indexOf('gpt-5.4-toml') < pickerHtml.indexOf('GPT-5.3 Codex'));
  assert.match(pickerHtml, /data-effort-value="low"/);
  assert.match(pickerHtml, /data-effort-value="high"/);
  assert.match(pickerHtml, /data-default-effort="true"[^>]*>Default</);
  assert.doesNotMatch(pickerHtml, /data-effort-value="medium"/);
  assert.doesNotMatch(pickerHtml, /data-effort-value="xhigh"/);

  // NewRunComposer wires providerModels from FactoryContext into ModelEffortPicker.
  const composerLiveHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    { initialProviderModels: liveCatalogs },
    createElement(NewRunComposer, {
      draft: {
        ...EMPTY_NEW_RUN_DRAFT,
        repo: 'factory',
        builder: 'codex',
        model: 'gpt-5.5-codex',
      },
      onChangeDraft: noop,
      onEnqueued: noop,
    }),
  ));
  assert.match(composerLiveHtml, /GPT-5\.5 Codex/);

  // 4. Quota auto-resume wait helper & RunDetail / TopBar / Sidebar rendering.
  const baseNowSec = 1_800_000_000;
  assert.equal(formatQuotaWait(baseNowSec + 240, baseNowSec), 'Quota reset in 4m');
  assert.equal(formatQuotaWait(baseNowSec + 45, baseNowSec), 'Quota reset in 45s');
  assert.equal(formatQuotaWait(baseNowSec + 5400, baseNowSec), 'Quota reset in 1h 30m');
  assert.equal(formatCompactQuotaWait(baseNowSec + 240, baseNowSec), '4m');
  assert.equal(formatQuotaWait(baseNowSec, baseNowSec), null);
  assert.equal(formatQuotaWait(baseNowSec - 10, baseNowSec), null);
  assert.equal(formatQuotaWait(null, baseNowSec), null);
  assert.equal(formatQuotaWait(undefined, baseNowSec), null);
  assert.equal(runQuotaWaitLabel({ status: 'queued', retry_after: baseNowSec + 240 }, baseNowSec), 'Quota reset in 4m');
  assert.equal(runQuotaWaitLabel({ status: 'running', retry_after: baseNowSec + 240 }, baseNowSec), null);
  assert.equal(runQuotaWaitLabel({ status: 'queued', retry_after: baseNowSec - 5 }, baseNowSec), null);
  assert.equal(runQuotaWaitLabel({ status: 'queued', retry_after: null }, baseNowSec), null);

  const realNowSec = Math.floor(Date.now() / 1000);
  const queuedBaseRun = {
    run_id: 'run_quota_1',
    repo: 'factory',
    task: 'Auto-resume after quota reset',
    issue: null,
    blueprint: 'feature',
    risk_tier: 't1',
    builder: 'codex',
    required_tags: [],
    worktree_key: 'wt_1',
    max_attempts: 3,
    options: {
      draft_pr: false,
      allow_config_edit: false,
      unsafe_no_sandbox: false,
      budget: { max_budget_usd: null },
      execution: {},
    },
    status: 'queued',
    phase: 'queued',
    attempts: 1,
    repairs: 0,
    assigned_worker_id: null,
    worker_id: null,
    created_at: realNowSec - 60,
    updated_at: realNowSec - 10,
    verified_tree_sha: null,
    proof_packet: null,
    cost_usd: 0,
    input_tokens: 0,
    output_tokens: 0,
    usage: { cost_usd: 0, input_tokens: 0, output_tokens: 0 },
    draft_pr: false,
    branch: 'feat/quota-resume',
  };
  const futureQuotaRun = { ...queuedBaseRun, retry_after: realNowSec + 240 };
  const pastQuotaRun = { ...queuedBaseRun, retry_after: realNowSec - 120 };
  const noQuotaRun = { ...queuedBaseRun, retry_after: null };

  // RunThreadView (RunDetail) & TopBar show quota pill when queued with future retry_after.
  const detailFutureHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    { initialRuns: [futureQuotaRun] },
    createElement(RunThreadView, { onOpenNewRun: noop, onJumpToCompaction: noop }),
  ));
  assert.match(detailFutureHtml, /data-testid="run-quota-wait-pill"/);
  assert.match(detailFutureHtml, /Waiting for quota/);
  assert.match(detailFutureHtml, /Quota reset in 4m/);

  const topBarFutureHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    { initialRuns: [futureQuotaRun] },
    createElement(TopBar, {
      activeView: 'runs',
      sidebarCollapsed: false,
      inspectorOpen: false,
      onToggleInspector: noop,
    }),
  ));
  assert.match(topBarFutureHtml, /data-testid="topbar-quota-wait"/);
  assert.match(topBarFutureHtml, /Quota reset in 4m/);

  // Absent or past retry_after must NOT show quota wait indicators.
  for (const quietRun of [pastQuotaRun, noQuotaRun]) {
    const quietDetailHtml = renderToStaticMarkup(createElement(
      FactoryProvider,
      { initialRuns: [quietRun] },
      createElement(RunThreadView, { onOpenNewRun: noop, onJumpToCompaction: noop }),
    ));
    assert.doesNotMatch(quietDetailHtml, /data-testid="run-quota-wait-pill"/);
    assert.doesNotMatch(quietDetailHtml, /Waiting for quota/);
  }

  // SidebarRunRow & RunHoverCard show compact quota indicator for future retry_after, and plain Queued otherwise.
  const sidebarQuotaHtml = renderToStaticMarkup(createElement(SidebarRunRow, {
    run: futureQuotaRun,
    worker: null,
    variant: 'card',
    isActive: false,
    isPinned: false,
    isSettled: false,
    isUnseen: false,
    nowMs: realNowSec * 1000,
    onSelect: noop,
    onTogglePin: noop,
    onSettle: noop,
    onUnsettle: noop,
    onHoverStart: noop,
    onHoverEnd: noop,
  }));
  assert.match(sidebarQuotaHtml, /data-testid="sidebar-quota-wait"/);
  assert.match(sidebarQuotaHtml, />Quota</);
  assert.match(sidebarQuotaHtml, />4m</);

  const sidebarPastHtml = renderToStaticMarkup(createElement(SidebarRunRow, {
    run: pastQuotaRun,
    worker: null,
    variant: 'card',
    isActive: false,
    isPinned: false,
    isSettled: false,
    isUnseen: false,
    nowMs: realNowSec * 1000,
    onSelect: noop,
    onTogglePin: noop,
    onSettle: noop,
    onUnsettle: noop,
    onHoverStart: noop,
    onHoverEnd: noop,
  }));
  assert.doesNotMatch(sidebarPastHtml, /data-testid="sidebar-quota-wait"/);
  assert.match(sidebarPastHtml, />Queued</);

  const hoverQuotaHtml = renderToStaticMarkup(createElement(RunHoverCard, {
    run: futureQuotaRun,
    worker: null,
    top: 20,
    left: 270,
  }));
  assert.match(hoverQuotaHtml, /data-testid="hover-card-quota-wait"/);
  assert.match(hoverQuotaHtml, /Waiting for quota · Quota reset in 4m/);

  const hoverPastHtml = renderToStaticMarkup(createElement(RunHoverCard, {
    run: noQuotaRun,
    worker: null,
    top: 20,
    left: 270,
  }));
  assert.doesNotMatch(hoverPastHtml, /data-testid="hover-card-quota-wait"/);

  // 5. Security check: zero unsafe DOM/eval APIs in Milestone 2B files.
  for (const relPath of [
    'src/components/composer/ModelEffortPicker.tsx',
    'src/components/NewRunComposer.tsx',
    'src/components/RunThreadView.tsx',
    'src/components/RunInspector.tsx',
    'src/components/TopBar.tsx',
    'src/components/sidebar/SidebarRunRow.tsx',
    'src/lib/format.ts',
    'src/store/FactoryContext.tsx',
  ]) {
    const src = readFileSync(new URL(`../${relPath}`, import.meta.url), 'utf8');
    assert.doesNotMatch(src, /\b(innerHTML|outerHTML|document\.write|eval)\b/, `${relPath} must not use unsafe DOM/eval APIs`);
  }
});

test('Remote vs Local ChatGPT OAuth buttons, numbered 3-step remote paste UX, and worker-preparing polling state', async () => {
  const { readFileSync } = await import('node:fs');
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const {
    ProvidersSettingsSection,
    isLocalCoordinatorUrl,
  } = await vite.ssrLoadModule('/src/components/settings/ProvidersSettingsSection.tsx');

  // 1. Local vs remote Coordinator URL detection (explicit URL, SSR fallback, and window.location).
  assert.equal(isLocalCoordinatorUrl('http://localhost:8787'), true);
  assert.equal(isLocalCoordinatorUrl('http://127.0.0.1:8787'), true);
  assert.equal(isLocalCoordinatorUrl('http://[::1]:8787'), true);
  assert.equal(isLocalCoordinatorUrl('https://localhost:8443'), true);
  assert.equal(isLocalCoordinatorUrl('https://217.142.184.97.sslip.io'), false);
  assert.equal(isLocalCoordinatorUrl('https://factory.example.com'), false);
  assert.equal(isLocalCoordinatorUrl('http://localhost.evil.example.com'), false);
  assert.equal(isLocalCoordinatorUrl(''), true);
  assert.equal(isLocalCoordinatorUrl(undefined), true);

  globalThis.window = {
    location: { hostname: '217.142.184.97.sslip.io', origin: 'https://217.142.184.97.sslip.io' },
  };
  try {
    assert.equal(isLocalCoordinatorUrl(''), false);
    assert.equal(isLocalCoordinatorUrl('http://127.0.0.1:8787'), true);

    // Same-origin remote console switches ChatGPT primary button to Device Code + secondary Browser sign-in (paste URL).
    const sameOriginRemoteHtml = renderToStaticMarkup(createElement(
      FactoryProvider,
      null,
      createElement(ProvidersSettingsSection),
    ));
    assert.match(sameOriginRemoteHtml, /data-oauth-method="oauth_device_code"[^>]*>.*?Sign in with ChatGPT/);
    assert.match(sameOriginRemoteHtml, /data-oauth-method="oauth_pkce"[^>]*>.*?Browser sign-in \(paste URL\)/);
    assert.doesNotMatch(sameOriginRemoteHtml, />Device code</);

    globalThis.window.location = { hostname: 'localhost', origin: 'http://localhost:8787' };
    assert.equal(isLocalCoordinatorUrl(''), true);
    globalThis.window.location = { hostname: '[::1]', origin: 'http://[::1]:8787' };
    assert.equal(isLocalCoordinatorUrl(''), true);
  } finally {
    delete globalThis.window;
  }

  // 2. Explicit remote Coordinator baseUrl (e.g. Desktop app) vs explicit local Coordinator baseUrl.
  const remoteBaseHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    { baseUrl: 'https://217.142.184.97.sslip.io' },
    createElement(ProvidersSettingsSection),
  ));
  assert.match(remoteBaseHtml, /data-oauth-method="oauth_device_code"[^>]*>.*?Sign in with ChatGPT/);
  assert.match(remoteBaseHtml, /data-oauth-method="oauth_pkce"[^>]*>.*?Browser sign-in \(paste URL\)/);
  assert.doesNotMatch(remoteBaseHtml, />Device code</);

  const localBaseHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    { baseUrl: 'http://127.0.0.1:8787' },
    createElement(ProvidersSettingsSection),
  ));
  assert.match(localBaseHtml, /data-oauth-method="oauth_pkce"[^>]*>.*?Sign in with ChatGPT/);
  assert.match(localBaseHtml, /data-oauth-method="oauth_device_code"[^>]*>.*?Device code/);
  assert.doesNotMatch(localBaseHtml, /Browser sign-in \(paste URL\)/);

  const reconnectButtons = (baseUrl) => renderToStaticMarkup(createElement(
    FactoryProvider, { baseUrl }, createElement(ProvidersSettingsSection, {
      initialProviders: [
        { id: 'primary', provider: 'codex', auth_kind: 'oauth', label: 'Work', status: 'connected', enabled: true },
        { id: 'secondary', provider: 'codex', auth_kind: 'oauth', label: 'Personal', status: 'connected', enabled: true },
        { id: 'key', provider: 'codex', auth_kind: 'api_key', label: 'Service', status: 'connected', enabled: true },
      ],
    }),
  ));
  const localRows = reconnectButtons('http://localhost:8787');
  const remoteRows = reconnectButtons('https://factory.example.com');
  for (const rows of [localRows, remoteRows]) {
    assert.match(rows, /data-oauth-method="oauth_device_code" aria-label="Reconnect with device code · Work"/);
    assert.match(rows, /data-oauth-method="oauth_device_code" aria-label="Reconnect with device code · Personal"/);
    assert.equal(rows.match(/>Reconnect with device code</g)?.length, 2);
    assert.doesNotMatch(rows, /Reconnect[^"]* · Service/);
  }
  assert.match(localRows, /data-oauth-method="oauth_pkce" aria-label="Reconnect · Work"/);
  assert.doesNotMatch(remoteRows, /aria-label="Reconnect · Work"/);

  // 3. Worker-preparing state (pending_browser with auth_url: null) + numbered 3-step remote Codex paste UX.
  const activeUxHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    { baseUrl: 'https://217.142.184.97.sslip.io' },
    createElement(ProvidersSettingsSection, {
      initialActiveFlows: {
        codex: {
          flow_id: 'flow_codex_remote_paste',
          provider: 'codex',
          method: 'oauth_pkce',
          status: 'pending_code_paste',
          auth_url: 'https://auth.openai.com/oauth/authorize?client_id=oaiapp_test',
          instructions: 'Sign in in your browser and paste the redirected URL.',
          expires_at: 1_796_700_900,
        },
        claude: {
          flow_id: 'flow_claude_worker_prep',
          provider: 'claude',
          method: 'oauth_code_paste',
          status: 'pending_browser',
          auth_url: null,
          instructions: 'Starting sign-in via a connected worker…',
          expires_at: 1_796_700_900,
        },
      },
    }),
  ));

  // Worker-preparing spinner state for Claude while auth_url is null.
  assert.match(activeUxHtml, /data-testid="provider-auth-flow-claude"[^>]*data-flow-status="pending_browser"/);
  assert.match(activeUxHtml, /data-testid="oauth-worker-preparing"/);
  assert.match(activeUxHtml, /Preparing sign-in link via connected worker…/);

  // Numbered 3-step remote Codex paste callout + Open browser link.
  assert.match(activeUxHtml, /data-testid="provider-auth-flow-codex"[^>]*data-flow-status="pending_code_paste"/);
  assert.match(activeUxHtml, /data-testid="oauth-open-browser-link"[^>]*href="https:\/\/auth\.openai\.com\/oauth\/authorize\?client_id=oaiapp_test"/);
  assert.match(activeUxHtml, /data-testid="oauth-paste-steps"/);
  assert.match(activeUxHtml, />1\.<[\s\S]*?Sign in in the opened ChatGPT tab/);
  assert.match(activeUxHtml, />2\.<[\s\S]*?http:\/\/127\.0\.0\.1:\.\.\.\/auth\/callback\?\.\.\.[\s\S]*?Unable to connect[\s\S]*?expected on a remote Coordinator/);
  assert.match(activeUxHtml, />3\.<[\s\S]*?Paste that full URL below and click Complete sign-in/);

  // 4. Once worker reports auth_url and transitions to pending_code_paste, spinner disappears and Open browser appears.
  const workerReadyHtml = renderToStaticMarkup(createElement(
    FactoryProvider,
    { baseUrl: 'https://217.142.184.97.sslip.io' },
    createElement(ProvidersSettingsSection, {
      initialActiveFlows: {
        claude: {
          flow_id: 'flow_claude_worker_prep',
          provider: 'claude',
          method: 'oauth_code_paste',
          status: 'pending_code_paste',
          auth_url: 'https://claude.ai/oauth/authorize?state=worker123',
          expires_at: 1_796_700_900,
        },
      },
    }),
  ));
  assert.doesNotMatch(workerReadyHtml, /data-testid="oauth-worker-preparing"/);
  assert.match(workerReadyHtml, /data-testid="oauth-open-browser-link"[^>]*href="https:\/\/claude\.ai\/oauth\/authorize\?state=worker123"/);
  assert.match(workerReadyHtml, /data-testid="oauth-paste-steps"/);

  // 5. Security check: zero forbidden DOM/eval APIs in updated OAuth UI files.
  for (const relPath of [
    'src/components/settings/ProvidersSettingsSection.tsx',
    'src/api/client.ts',
  ]) {
    const src = readFileSync(new URL(`../${relPath}`, import.meta.url), 'utf8');
    assert.doesNotMatch(src, /\b(innerHTML|outerHTML|document\.write|eval)\b/, `${relPath} must not use unsafe DOM/eval APIs`);
  }
});

test('Antigravity keeps weekly-blocked sessions visible without counting them as available quota', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const { quotaPools } = await vite.ssrLoadModule('/src/lib/usagePools.ts');
  const { accountLimits } = await vite.ssrLoadModule('/src/lib/usageAccounts.ts');
  const now = 1_796_700_000;
  const weekly = { id: 'gemini-weekly', label: 'Weekly · Gemini', kind: 'weekly', used_percent: 100,
    window_duration_mins: 10080, resets_at: now + 22 * 3600 + 24 * 60 };
  const session = { id: 'gemini-5h', label: 'Session · Gemini', kind: 'session', used_percent: 1,
    window_duration_mins: 300, resets_at: now + 4 * 3600 + 44 * 60 };
  const connection = (id, windows) => ({
    id, label: id, provider: 'antigravity', enabled: true, auth_kind: 'oauth', status: 'connected',
    plan_limits: { provider: 'antigravity', instance_id: id, checked_at: now, windows },
  });
  const report = { sampled_at: now, provider_instances: [
    connection('AG', [weekly, { ...session, id: '3p-5h', label: 'Session · Claude & GPT', used_percent: 0 }]),
    connection('SG', [{ ...weekly, used_percent: 27 }, session]),
    connection('NG', [{ ...weekly, resets_at: weekly.resets_at + 26 * 60 }]),
  ] };
  const pools = (data) => quotaPools('antigravity', accountLimits(data, 'antigravity'), data.sampled_at);
  const [sessions, weeks, otherModel] = pools(report);
  assert.deepEqual(sessions.columns.map((segment) => segment.account.name), ['SG', 'AG', 'NG']);
  assert.equal(sessions.remaining, 99);
  assert.deepEqual(sessions.reset, { at: session.resets_at, percent: 1 });
  assert.equal(weeks.remaining, 24);
  assert.equal(otherModel.remaining, 100);
  assert.equal(otherModel.columns.filter(Boolean).length, 1);
  const render = (props) => renderToStaticMarkup(createElement(LimitsDashboard, { report, ...props }));
  const html = render();
  assert.match(html, /SG · Session · Gemini: 99% left · resets in 4h 44m/);
  assert.match(html, /AG · Session · Gemini: Weekly limit reached · resets in 22h 24m/);
  assert.match(html, /NG · Session · Gemini: Weekly limit reached · resets in 22h 50m/);
  assert.match(html, /AG · Session · Claude &amp; GPT: 100% left/);
  assert.doesNotMatch(html, /(?:AG|NG) · Session · Gemini: \d+%/);

  const onlyBlocked = render({ selectedAccounts: new Set(['AG', 'NG']) }).replace(/<[^>]+>/g, '').split('Weekly · Gemini')[0];
  assert.match(onlyBlocked, /Weekly limit reached/);
  assert.doesNotMatch(onlyBlocked, /% left|\d+%|NaN/);
  assert.doesNotMatch(render({ report: { ...report, sampled_at: weekly.resets_at + 26 * 60 } }), /Weekly limit reached/);
  const thirdParty = connection('Work', [
    { ...weekly, used_percent: 99.9 },
    { ...weekly, id: '3p-weekly', label: 'Weekly · Claude & GPT', resets_at: null },
  ]);
  const rows = pools({ sampled_at: now, provider_instances: [thirdParty] });
  assert.equal(rows.some((row) => row.key === 'session:gemini-5h'), false);
  const blocked = rows.find((row) => row.key === 'session:3p-5h');
  assert.equal(blocked.remaining, null);
  assert.equal(blocked.pace, null);
  assert.equal(blocked.reset, undefined);
  assert.equal(blocked.columns[0].win.resets_at, null);
});

test('provider appearance is connection-specific, validated and reflected in Settings and Usage', async (t) => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { ProviderAppearance } = await vite.ssrLoadModule('/src/components/settings/ProviderAppearance.tsx');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const { badgeText, hexToHsv, hsvToHex, providerAccent, providerInitials, providerName } =
    await vite.ssrLoadModule('/src/lib/providerAppearance.ts');
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const client = createFactoryClient();
  const instance = {
    id: 'a', provider: 'codex', label: 'Original', display_name: 'Team Green', accent_color: '#00AA00',
    enabled: true, auth_kind: 'oauth', status: 'connected',
    plan_limits: { provider: 'codex', instance_id: 'a', windows: [
      { id: 'week', kind: 'weekly', label: 'Weekly', used_percent: 30, resets_at: 1400 },
    ] },
  };
  assert.equal(providerName(instance), 'Team Green');
  assert.equal(providerName({ ...instance, display_name: ' ' }), 'Original');
  assert.equal(providerInitials('Team Green'), 'TG');
  assert.equal(providerInitials('teamGreen'), 'TG');
  assert.equal(badgeText('#ffffff'), '#000');
  assert.equal(badgeText('#123456'), '#fff');
  for (const color of ['#2563eb', '#113355', '#ccddee', '#999999', '#000000', '#ffffff', '#ff0077']) {
    assert.equal(hsvToHex(hexToHsv(color)), color);
  }
  const injection = '#123123),url(bad)';
  assert.equal(providerAccent(injection), undefined);
  const other = { ...instance, id: 'b', display_name: null, accent_color: injection,
    plan_limits: { ...instance.plan_limits, instance_id: 'b' } };
  const render = (instance) => renderToStaticMarkup(createElement(ProviderAppearance, {
    instance, client, placeholder: 'Codex', disabled: false, onSaved() {},
  }));
  assert.match(render(instance), /Display name.*Change accent color for Team Green.*background-color:#00aa00.*placeholder="Codex".*value="Team Green"/);
  assert.match(render(other), /Add accent color for Original/);
  const html = renderToStaticMarkup(createElement(LimitsDashboard, {
    report: { sampled_at: 1000, provider_instances: [instance, other] },
  }));
  assert.match(html, /Team Green · Weekly: 70% left.*background-color:#00aa00/);
  assert.match(html, /Original · Weekly: 70% left/);
  assert.doesNotMatch(html, /url\(bad\)|Account details/);
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json({ provider: instance }));
  for (const patch of [{ display_name: 'Team Green', accent_color: '#00aa00' }, { display_name: '', accent_color: '' }]) {
    await client.updateProvider('a', patch);
    const [url, request] = fetch.mock.calls.at(-1).arguments;
    assert.equal(url, '/api/v1/providers/a');
    assert.equal(request.method, 'PATCH');
    assert.deepEqual(JSON.parse(request.body), patch);
  }
});

test('banked reset indicators and expiry choices are scoped to each managed plan', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const { availableCredits, ResetOptions } = await vite.ssrLoadModule('/src/components/UsageResetCredits.tsx');
  const now = 1000;
  const credits = { available_count: 2, next_credit_id: 'credit-a', next_expires_at: now + 90000 };
  const instance = (id, reset_credits) => ({
    id, label: id, provider: 'codex', enabled: true, auth_kind: 'oauth', status: 'connected',
    plan_limits: { provider: 'codex', instance_id: id, reset_credits, windows: [
      { id: 'session', label: 'Session', kind: 'session', used_percent: 5, resets_at: null },
      { id: 'week', label: 'Weekly', kind: 'weekly', used_percent: 25, resets_at: now + 4500 },
    ] },
  });
  const render = (provider_instances) => renderToStaticMarkup(createElement(LimitsDashboard, {
    report: { sampled_at: now, provider_instances },
  }));
  const html = render([instance('Team', credits), instance('Other')]);
  assert.match(html, /Team · Session: 95% left · 2 reset credits banked/);
  assert.match(html, /Team · Weekly: 75% left · resets in 1h 15m · 2 reset credits banked/);
  assert.doesNotMatch(html, /Other · [^"]*banked|credit-a|Use reset|Account details/);
  assert.doesNotMatch(render([
    instance('Empty', { available_count: 0 }),
    instance('Expired', { ...credits, next_expires_at: now }),
    { ...instance('Wrong', credits), id: 'unrelated' },
  ]), /banked|ticket/);
  const options = (credits) => renderToStaticMarkup(createElement(ResetOptions, {
    credits, now, onChoose: () => assert.fail('render must never consume a reset'),
  }));
  assert.match(options(credits), /2 banked · expires in 1d 1h.*Use reset/);
  assert.doesNotMatch(options({ available_count: 1 }), /Use reset|expires/);
  const claude = { available_count: 3, options: [
    { credit_id: 'one', label: '5-hour reset', available_count: 1, expires_at: now + 3600 },
    { credit_id: 'two', label: 'Weekly reset', available_count: 2, expires_at: now - 1 },
  ] };
  const valid = availableCredits(claude, now);
  assert.equal(valid.available_count, 1);
  assert.match(options(valid), /5-hour reset · 1 left · expires in 1h 0m.*>Use</);
  assert.doesNotMatch(options(valid), /Weekly reset/);
  assert.equal(availableCredits(claude, now + 3600), undefined);
});

test('a reset is sent once per confirmation and an uncertain retry reuses its request ID', async (t) => {
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const { redeemCredit } = await vite.ssrLoadModule('/src/components/UsageResetCredits.tsx');
  const client = createFactoryClient();
  const choice = { instanceId: 'work/1', fingerprint: 'account-a', creditId: 'grant-2' };
  let attempts = 0;
  const fetch = t.mock.method(globalThis, 'fetch', async () => {
    if (!attempts++) throw Error('network');
    return Response.json({ code: attempts === 2 ? 'cooldown' : 'reset' });
  });
  await assert.rejects(redeemCredit(client, choice), /network/);
  assert.equal(fetch.mock.callCount(), 1);
  assert.match(await redeemCredit(client, choice), /cooldown/);
  assert.match(await redeemCredit(client, choice), /Reset applied/);
  await redeemCredit(client, choice);
  const ids = fetch.mock.calls.map(({ arguments: [url, req] }) => {
    assert.equal(url, '/api/v1/providers/work%2F1/reset-credits/consume');
    assert.equal(req.method, 'POST');
    const body = JSON.parse(req.body);
    assert.equal(body.credit_id, choice.creditId);
    assert.equal(body.account_fingerprint, choice.fingerprint);
    assert.match(body.request_id, /^[0-9a-f-]{36}$/);
    return body.request_id;
  });
  assert.equal(ids[0], ids[1]);
  assert.equal(ids[1], ids[2]);
  assert.notEqual(ids[2], ids[3]);
});

test('Usage persists the metric, time range and hidden providers only', async (t) => {
  const { usagePreferences, saveUsagePreferences } = await vite.ssrLoadModule('/src/lib/usagePreferences.ts');
  const values = new Map();
  const storage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: values });
  t.after(() => {
    if (storage) Object.defineProperty(globalThis, 'localStorage', storage);
    else delete globalThis.localStorage;
  });
  values.getItem = values.get;
  values.setItem = values.set;
  const defaults = { tab: 'limits', window: '30d', hidden: new Set() };
  assert.deepEqual(usagePreferences(), defaults);
  saveUsagePreferences('tokens', '7d', new Set(['claude']));
  assert.deepEqual(usagePreferences(), { tab: 'tokens', window: '7d', hidden: new Set(['claude']) });
  values.set('factory_usage', '{"tab":"bad","window":"any","hidden":["other"]}');
  assert.deepEqual(usagePreferences(), defaults);
  values.set('factory_usage', '{');
  assert.deepEqual(usagePreferences(), defaults);
});

test('model details chart follows the selected metric with empty buckets and no other models', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { ModelDetailDialog } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const bucket = {
    start_at: 3600, input_tokens: 42, output_tokens: 58, total_usd: 2, cached_input_tokens: 0,
    cache_hit_rate_pct: 0, turn_count: 1, run_count: 1,
  };
  const report = {
    bucket_seconds: 3600,
    buckets: [{ ...bucket, start_at: 0, total_usd: 33 }, { ...bucket, total_usd: 50 }],
    totals: { ...bucket, total_usd: 83 }, breakdowns: { provider: [{ name: 'codex', ...bucket }] },
  };
  const row = { ...bucket, name: 'One model', provider: 'codex', fast_usd: 1, buckets: [bucket] };
  const render = (metric, changes) => renderToStaticMarkup(createElement(ModelDetailDialog, {
    row: { ...row, ...changes }, report, metric, onClose() {}, onSetPrice() {},
  }));
  const cost = render('cost');
  assert.match(cost, /aria-label="Hourly cost by provider"/);
  assert.match(cost, /00:00:00 GMT, \$0\.00/);
  assert.match(cost, /01:00:00 GMT, \$2\.00/);
  assert.match(cost, /Cost by speed/);
  assert.doesNotMatch(cost, /\$33|\$50|>Hourly cost/);
  assert.match(render('tokens'), /01:00:00 GMT, 100 tokens/);
  assert.match(render('cost', { total_usd: 0, fast_usd: 0 }), /Hourly processed tokens by provider/);
  assert.match(render('cost', { total_usd: 0, fast_usd: 0, unpriced_tokens: 100 }), /Unpriced.*100 tokens have no known price.*Set price/);
  assert.doesNotMatch(render('cost', { buckets: undefined, fast_usd: 0 }), /Hourly cost|Cost by speed/);
});

test('an explicit zero Claude cap fills a missing monthly column without changing the pool', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const { accountLimits } = await vite.ssrLoadModule('/src/lib/usageAccounts.ts');
  const { quotaPools } = await vite.ssrLoadModule('/src/lib/usagePools.ts');
  const session = { id: 'five_hour', kind: 'session', label: 'Session', used_percent: 10 };
  const monthly = { id: 'monthly_spend', kind: 'monthly', label: 'Monthly spend', used_percent: 40 };
  const entry = (id, windows, monthly_zero_cap) => ({
    id, label: id, enabled: true, status: 'connected', auth_kind: 'oauth', provider: 'claude',
    plan_limits: { provider: 'claude', instance_id: id, windows, monthly_zero_cap },
  });
  const report = { sampled_at: 1000, provider_instances: [
    entry('A', [session], true), entry('B', [session, monthly]), entry('C', [session]),
  ] };
  const [, spend] = quotaPools('claude', accountLimits(report, 'claude'), report.sampled_at);
  assert.equal(spend.remaining, 60);
  assert.deepEqual(spend.zeroCaps.map((a) => a?.name), ['A', undefined, undefined]);
  const format = (selectedAccounts) => renderToStaticMarkup(createElement(LimitsDashboard, { report, selectedAccounts }));
  assert.match(format(), /Monthly spend.*\$0 cap/);
  assert.doesNotMatch(format(new Set(['A', 'C'])), /Monthly spend|\$0 cap/);
});

test('T3 profile mappings require explicit confirmation of name matches and scope overrides to a source', async (t) => {
  const { profileChange } = await vite.ssrLoadModule('/src/components/settings/UsageProfiles.tsx');
  const { createFactoryClient, ApiError } = await vite.ssrLoadModule('/src/api/client.ts');
  const source = 'a'.repeat(64);
  const profile_id = 'b'.repeat(64);
  const profile = { source, profile_id, name: 'My account', reason: 'name', suggested_instance_id: 'auto' };
  const client = createFactoryClient({ token: 'fixture-token' });
  const signal = new AbortController().signal;
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json({ profiles: [profile] }));
  assert.deepEqual(await client.usageProfiles(signal), { profiles: [profile] });
  assert.equal(fetch.mock.calls[0].arguments[1].cache, 'no-store');
  for (const [value, mode, instance_id] of [
    ['account:auto', 'manual', 'auto'], ['account:unmapped', 'manual', 'unmapped'],
    ['unmapped', 'unmapped', null], ['auto', 'auto', null],
  ]) {
    const update = profileChange(profile, value);
    assert.deepEqual(update, { source, profile_id, mode, instance_id });
    assert.deepEqual(await client.updateUsageProfile(update, signal), { profiles: [profile] });
    const [, init] = fetch.mock.calls.at(-1).arguments;
    assert.equal(init.method, 'PUT');
    assert.deepEqual(JSON.parse(init.body), update);
  }
  for (const { arguments: [url, init] } of fetch.mock.calls) {
    assert.equal(url, '/api/v1/usage/sync/profiles');
    assert.equal(init.headers.get('authorization'), 'Bearer fixture-token');
    assert.equal(init.signal, signal);
  }
  fetch.mock.mockImplementation(async () => Response.json({ error: 'Already assigned' }, { status: 400 }));
  await assert.rejects(client.updateUsageProfile(profileChange(profile, 'account:work')), (err) =>
    err instanceof ApiError && err.message === 'Already assigned');
});

test('T3 profile pickers separate providers, preserve overrides, and flag shared or inactive histories', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { UsageProfiles } = await vite.ssrLoadModule('/src/components/settings/UsageProfiles.tsx');
  const source = 'a'.repeat(64);
  const otherSource = 'c'.repeat(64);
  const profile = { source, profile_id: 'q'.repeat(64), mode: 'auto', active: true, configured: true, shared: false,
    provider: 'codex', name: 'Plus', reason: 'name', suggested_instance_id: 'work', instance_id: null };
  const work = { provider: 'codex', id: 'work', label: 'Original', display_name: 'Work' };
  const instances = [work, { provider: 'codex', id: 'home', label: 'Home' },
    { provider: 'antigravity', id: 'other', label: 'Other account' }];
  const render = (profiles, extra = {}) => renderToStaticMarkup(createElement(UsageProfiles, {
    profiles, provider: 'codex', instances, save() {}, ...extra,
  }));
  assert.equal(render([]), '');
  const suggestion = render([profile, { ...profile, provider: 'claude', name: 'Other profile' }]);
  assert.match(suggestion, /T3 Code usage/);
  assert.match(suggestion, /Name match only.*Use Work/);
  assert.match(suggestion, /value="auto" selected="">Automatic</);
  assert.match(suggestion, /value="account:work">Work · Suggested/);
  assert.doesNotMatch(suggestion, /Other profile|Other account|Original|aaaaaaa/);

  const identity = { ...profile, reason: 'identity', instance_id: 'home', suggested_instance_id: null };
  const matched = render([identity]);
  assert.match(matched, /Matched by account identity/);
  assert.match(matched, /value="auto" selected="">Automatic · Home/);
  assert.doesNotMatch(matched, /Suggested|Use Work/);

  const mixed = render([{ ...profile, shared: true, reason: 'shared', session_matching: true, suggested_instance_id: null }]);
  assert.match(mixed, /Automatic · By session/);
  assert.match(mixed, /Unknown sessions stay unassigned/);
  assert.match(mixed, /overrides affect every session/);
  assert.doesNotMatch(mixed, /Use Work|matching is off/);

  const manual = { ...profile, profile_id: 'm'.repeat(64), name: 'Shared', mode: 'manual', reason: 'manual',
    suggested_instance_id: null, instance_id: 'work', shared: true };
  const combined = render([manual, profile, { ...profile, source: otherSource }]);
  assert.match(combined, /profile’s entire usage history/);
  assert.match(combined, /Multiple accounts share this profile/);
  assert.match(combined, /value="account:work" selected="">Work</);
  assert.match(combined, /value="account:work" disabled="">Work · Assigned to Shared/);
  assert.match(combined, /Source cccccccc.*Use Work/);
  assert.equal(combined.match(/Use Work/g)?.length, 1);
  assert.doesNotMatch(combined, /a{64}|m{64}|q{64}/);
  const legacy = render([{ ...profile, mode: 'unmapped', reason: 'unmapped', active: false, configured: false,
    last_seen_at: 123456 }]);
  assert.match(legacy, /Legacy and inactive profiles \(1\).*Inactive · Last seen/);
  assert.match(legacy, /value="unmapped" selected="">Unassigned/);
  assert.match(legacy, /value="account:work" disabled=""/);
  assert.match(legacy, /Legacy profile outside/);
  assert.match(render([manual], { failed: { update: manual, message: 'Conflict' } }), /role="alert"[^>]*>Conflict/);
  assert.match(render([profile], { pending: profile }), /Saving….*<select[^>]*disabled=""/);
});

test('structured issue snapshots render as issue numbers in the run thread and sidebar', async t => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const { RunThreadView } = await vite.ssrLoadModule('/src/components/RunThreadView.tsx');
  const { SidebarRunRow } = await vite.ssrLoadModule('/src/components/sidebar/SidebarRunRow.tsx');
  const run = {
    run_id: 'example', repo: 'example', task: 'Restore history', status: 'pass', phase: 'complete',
    blueprint: 'bugfix', risk_tier: 't2', builder: 'codex', options: { execution: {} },
    created_at: 10, updated_at: 20, proof_packet: null, events: [], turns: [], findings: [],
    issue: { number: 1, title: 'History', body: 'Private details', supervision: { paths: ['history.js'] } },
  };
  const issues = [run.issue, 2, 'ABC-3', null, { number: '4' }, { external_id: 'github-issue:5' },
    { external_id: 'gitlab-issue:6' }, { external_id: 'qa:abc' }, { number: {} }, { number: -1 }];
  t.mock.method(globalThis, 'fetch', async url => Response.json(
    url.endsWith('/runs') ? issues.map(issue => ({ ...run, issue })) : run,
  ));
  const client = createFactoryClient({ baseUrl: 'http://localhost' });
  const rows = await client.runs();
  assert.deepEqual(rows.map(row => row.issue), [1, 2, 'ABC-3', null, 4, 5, 6, null, null, null]);
  const detail = await client.run(run.run_id);
  assert.equal(detail.issue, 1);
  const thread = renderToStaticMarkup(createElement(FactoryProvider, { initialRuns: [detail] },
    createElement(RunThreadView, {})));
  const sidebar = renderToStaticMarkup(createElement(SidebarRunRow, {
    run: rows[0], variant: 'card', worker: null, nowMs: 20000,
  }));
  assert.match(thread, /Issue #1/);
  assert.match(sidebar, /#1/);
  assert.doesNotMatch(thread + sidebar, /\[object Object\]|Private details/);
});
