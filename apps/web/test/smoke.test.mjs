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
