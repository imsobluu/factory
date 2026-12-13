import { strict as assert } from 'node:assert'
import { generateKeyPairSync, verify as verifySignature } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { verify } from './controller.mjs'

const base = '7'.repeat(40)
const image = '8'.repeat(64)

const { privateKey, publicKey } = generateKeyPairSync('ed25519')

async function orderService(fixed) {
  const orders = []
  const server = createServer(async (req, res) => {
    if (req.method === 'GET') return res.end(JSON.stringify(orders.length))
    const key = req.headers['idempotency-key']
    let body = ''
    for await (const chunk of req) body += chunk
    const previous = fixed && orders.find(order => order.key === key)
    if (previous && previous.body !== body) return res.writeHead(409).end()
    if (!previous) orders.push({ key, body, id: orders.length + 1 })
    res.end(JSON.stringify(previous?.id ?? orders.length))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  return {
    origin: 'http://127.0.0.1:' + server.address().port,
    async stop() {
      const closed = once(server, 'close')
      server.close()
      server.closeAllConnections()
      await closed
    },
  }
}

async function exercise({ guest, signal }, concurrent) {
  const post = (key, body) => fetch(guest.origin, {
    method: 'POST', body, signal, headers: { 'Idempotency-Key': key },
  })
  const create = async key => {
    const response = await post(key, 'sku=5')
    assert.equal(response.status, 200)
    return response.json()
  }
  const count = async () => (await fetch(guest.origin, { signal })).json()
  if (concurrent) {
    const ids = await Promise.all([create('first'), create('first')])
    assert.equal(ids[0], ids[1], 'concurrent duplicate')
  } else {
    await create('first')
    await create('first')
  }
  assert.equal(await count(), 1, 'retry duplicate')
  assert.equal((await post('first', 'sku=6')).status, 409)
  assert.equal(await count(), 1)
  await create('second')
  return await count() === 2
}

test('direct retries bypass button debounce and only a shared fix earns a signature', async t => {
  const stateDir = await mkdtemp(join(tmpdir(), 'factory-order-drill-'))
  t.after(() => rm(stateDir, { recursive: true, force: true }))
  let service
  let tree = base
  let artifact = '9'.repeat(64)
  const fixedTree = 'a'.repeat(40)
  const profile = {
    slot: 'orders', image,
    async provision() {
      service = await orderService(tree === fixedTree)
      return { origin: service.origin }
    },
    inspect: async () => ({ ready: true, tree, artifact, image, nonce: 'drill' }),
    seed: async () => {},
    async destroy() {
      await service.stop()
      return true
    },
  }
  const tests = new Map(['retry', 'concurrent'].map(variant => [
    'journey/orders/api/' + variant + '/local', ctx => exercise(ctx, variant === 'concurrent'),
  ]))
  const suite = {
    version: 'orders-1', tests, profiles: new Map([['local', profile]]),
    resolveArtifact: async () => ({ tree, sha256: artifact }),
  }
  const run = cases => verify(JSON.stringify({
    suite: suite.version, cases, nonce: 'drill',
    plan: { version: 1, tree, base, run_id: 'orders', policy_digest: image, required: cases },
  }), { privateKey, suite, stateDir })
  const cases = [...tests.keys()]
  const ui = await orderService(false)
  try {
    let pending
    const click = () => pending ??= fetch(ui.origin, {
      method: 'POST', body: 'sku=5', headers: { 'Idempotency-Key': 'first' },
    })
    await Promise.all([click(), click()])
    assert.equal(await (await fetch(ui.origin)).json(), 1)
  } finally {
    await ui.stop()
  }
  await assert.rejects(run([cases[0]]), /retry duplicate/)
  await assert.rejects(run([cases[1]]), /concurrent duplicate/)
  tree = fixedTree
  artifact = 'b'.repeat(64)
  const { body, signature } = await run(cases)
  assert.deepEqual(JSON.parse(body).passed, cases)
  assert.ok(verifySignature(null, body, publicKey, signature))
})
