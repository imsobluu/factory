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

test('demo keeps run, proof, fleet and findings coherent across actions', async () => {
  const { createDemoStore } = await vite.ssrLoadModule('/src/demo/demoStore.ts');
  const demo = createDemoStore();
  assert.equal(demo.runs().length, 4);
  assert.equal(demo.status().active_runs, 1);
  assert.equal(demo.findings({ severity: 'BLOCK' }).findings.length, 2);

  const active = demo.runs().find((run) => run.status === 'running');
  demo.cancel(active.run_id);
  assert.equal(demo.status().active_runs, 0);
  assert.equal(demo.workers().some((worker) => worker.active_run_id === active.run_id), false);
  assert.equal(demo.proof(active.run_id).status, 'interrupted');

  const payload = { repo: 'factory', blueprint: 'feature', issue: 19 };
  const plan = demo.plan(payload);
  assert.equal(plan.task, 'Resolve issue #19');
  assert.equal(demo.runs().length, 4);
  const created = demo.enqueue(payload);
  assert.equal(demo.runs()[0].run_id, created.run_id);
  assert.equal(demo.status().queued_runs, 2);
  assert.equal(demo.proof(created.run_id).finalized, false);
  demo.cancel(created.run_id);
  assert.equal(demo.run(created.run_id).events.at(-1).kind, 'cancelled');
  assert.equal(demo.status().queued_runs, 1);
  assert.throws(() => demo.cancel(created.run_id), { status: 409 });

  const artifact = demo.proof('run_01jfd8factory01').holdout.evidence[0];
  const blob = await demo.evidence('run_01jfd8factory01', artifact.filename);
  assert.equal(blob.type, 'image/svg+xml');
  assert.match(await blob.text(), /<svg/);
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
    assert.match(controls, /Usage &amp; Spend/);
    assert.match(controls, new RegExp(`aria-keyshortcuts="${shortcut}" aria-pressed="true"`));
    assert.doesNotMatch(controls, /disabled/);
    if (tab === 'limits') {
      assert.match(controls, /Loading limits/);
      assert.doesNotMatch(controls, /aria-label="Time window"/);
    } else {
      assert.match(controls, /aria-pressed="true">7d/);
      assert.match(controls, /24h.*30d.*90d/);
      assert.match(controls, /aria-label="Provider".*>All<.*Codex.*Claude.*Antigravity/);
    }
  }
});

test('usage renders ranked breakdowns and provider-filtered charts, including empty selections', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { createDemoStore } = await vite.ssrLoadModule('/src/demo/demoStore.ts');
  const { UsageDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const demo = createDemoStore();
  const report = demo.usage('24h');
  const render = (metric, provider = '') => renderToStaticMarkup(createElement(UsageDashboard, {
    report: provider ? demo.usage('24h', provider) : report, metric, provider,
  }));
  assert.equal(report.totals.cached_input_tokens, 27000);
  assert.equal(report.totals.run_count, 3);
  assert.equal(report.buckets.reduce((total, row) => total + row.turn_count, 0), report.totals.turn_count);
  const cost = render('cost');
  assert.match(cost, /Estimated API-Equivalent Cost/);
  assert.match(cost, /\$1\.27/);
  assert.match(cost, /Estimated cost over time/);
  assert.match(cost, /<svg.*<line.*<path/);
  const filtered = demo.usage('24h', 'claude');
  assert.ok(filtered.totals.turn_count > 0 && filtered.totals.turn_count < report.totals.turn_count);
  assert.deepEqual(filtered.breakdowns.provider.map(({ name }) => name), ['claude']);
  assert.ok(filtered.buckets.every(({ cost_by_provider }) => Object.keys(cost_by_provider).every((id) => id === 'claude')));
  assert.doesNotMatch(render('cost', 'claude'), />Codex<|>Antigravity</);

  const tokens = render('tokens');
  assert.match(tokens, /Tokens over time/);
  assert.ok(tokens.includes(`Cached input ${new Intl.NumberFormat().format(27000)}`));
  assert.match(tokens, /Cache Hit Rate/);
  for (const label of ['Provider', 'Model', 'Repository', 'Worker']) {
    assert.match(tokens, new RegExp(`<h2[^>]*>${label}</h2>`));
  }
  assert.match(tokens, /% share.*% cache hit/);
  assert.match(tokens, /aria-label="[^"]+ GMT, [^"]+ tokens"/);
  assert.match(render('tokens', 'antigravity'), /No turns were recorded for this selection/);
});

test('limits dashboard renders live-account and budget states and handles an empty fleet', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { createDemoStore } = await vite.ssrLoadModule('/src/demo/demoStore.ts');
  const { LimitsDashboard } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const demo = createDemoStore();
  const report = demo.limits();
  report.active_runs[0].cap_usd = 2;
  const render = (props) => renderToStaticMarkup(createElement(LimitsDashboard, props));
  const limits = render({ report });
  assert.match(limits, /Connected Plans/);
  assert.match(limits, /prolite/);
  assert.match(limits, /enterprise/);
  assert.match(limits, /74% left/);
  assert.match(limits, /Gemini Models · Weekly/);
  // Duplicate Antigravity account on a second worker with drifting 5h reset_time should deduplicate into one row.
  const agyPlan = report.workers[0].plan_limits.find((p) => p.provider === 'antigravity');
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
  for (const provider of ['Codex', 'Claude', 'Antigravity']) assert.match(limits, new RegExp(`${provider} accounts`));
  assert.match(limits, /Proxy API Key.*Active.*Requests remaining/);
  assert.match(limits, /OAuth.*Cooldown · 4m 30s/);
  assert.match(limits, /Standby/);
  assert.match(limits, /Active run budgets.*<progress aria-label="Recorded spend/);
  assert.doesNotMatch(render({ report, receivedAt: Date.now() - 280_000 }), />Cooldown ·/);
  const empty = render({ report: { ...report, workers: [], active_runs: [] } });
  assert.match(empty, /No accounts reported by online workers/);
  assert.match(empty, /No active runs/);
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
