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

test('usage client requests the selected window and carries auth and cancellation', async (t) => {
  const { createFactoryClient } = await vite.ssrLoadModule('/src/api/client.ts');
  const fixture = { window: '24h', totals: { total_usd: 0.25, cached_input_tokens: 80 } };
  const fetch = t.mock.method(globalThis, 'fetch', async () => Response.json(fixture));
  const controller = new AbortController();
  const client = createFactoryClient({ baseUrl: 'http://127.0.0.1:8787/', token: 'fixture-token' });
  assert.deepEqual(await client.usage('24h', controller.signal), fixture);
  const [[url, init]] = fetch.mock.calls.map((call) => call.arguments);
  assert.equal(url, 'http://127.0.0.1:8787/api/v1/usage?window=24h');
  assert.equal(init.headers.get('authorization'), 'Bearer fixture-token');
  assert.equal(init.signal, controller.signal);
});

test('usage dashboard renders controls, estimates, stacked tokens and fleet breakdowns', async () => {
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const { createDemoStore } = await vite.ssrLoadModule('/src/demo/demoStore.ts');
  const { UsageDashboard, UsageView } = await vite.ssrLoadModule('/src/components/UsageView.tsx');
  const { FactoryProvider } = await vite.ssrLoadModule('/src/store/FactoryContext.tsx');
  const report = createDemoStore().usage('24h');
  assert.equal(report.totals.cached_input_tokens, 27000);
  assert.equal(report.totals.run_count, 3);
  assert.equal(report.buckets.reduce((total, row) => total + row.turn_count, 0), report.totals.turn_count);
  const controls = renderToStaticMarkup(createElement(FactoryProvider, null,
    createElement(UsageView, { metric: 'cost', onMetric() {} }),
  ));
  assert.match(controls, /Usage &amp; Spend/);
  assert.match(controls, /aria-pressed="true">7d/);
  assert.match(controls, /24h.*30d.*90d/);
  assert.match(controls, /aria-keyshortcuts="C".*aria-keyshortcuts="T".*disabled=""[^>]*>Limits/);
  const render = (metric) => renderToStaticMarkup(createElement(UsageDashboard, { report, metric }));
  const cost = render('cost');
  assert.match(cost, /Estimated API-Equivalent Cost/);
  assert.match(cost, /\$1\.27/);
  assert.match(cost, /Estimated cost over time/);
  const tokens = render('tokens');
  assert.match(tokens, /Tokens over time/);
  assert.ok(tokens.includes(`Cached input ${new Intl.NumberFormat().format(27000)}`));
  assert.match(tokens, /Cache Hit Rate/);
  for (const label of ['Provider', 'Model', 'Repository', 'Worker']) {
    assert.match(tokens, new RegExp(`<caption[^>]*>${label}</caption>`));
  }
  assert.match(tokens, /aria-label="[^"]+ UTC, [^"]+ tokens"/);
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
