import test from 'node:test'
import assert from 'node:assert/strict'
import { createHash, generateKeyPairSync, randomUUID } from 'node:crypto'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { localAuthorization, serve } from './local.mjs'
import { dockerProfile, gitArtifact } from './guest.mjs'
import { JourneyFailure } from './controller.mjs'
import { requestProof } from './relay.mjs'

test('local tickets bind the exact request and permit only one concurrent attempt', async t => {
  const root = await mkdtemp(join(tmpdir(), 'factory-ticket-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  await mkdir(join(root, 'approvals'))
  const request = { nonce: randomUUID(), plan: { run_id: randomUUID() } }
  const digest = createHash('sha256').update(JSON.stringify(request)).digest('hex')
  const ticket = { repo: 'demo', digest, runId: request.plan.run_id, expiresAt: Date.now() + 60000 }
  const path = join(root, 'approvals', request.nonce + '.json')
  const { authorizeOnce, current } = localAuthorization(root, 'demo')
  await writeFile(path, JSON.stringify(ticket))
  assert.equal(await authorizeOnce('changed', request), false)
  assert.equal(await localAuthorization(root, 'other').authorizeOnce(digest, request), false)
  assert.equal(await authorizeOnce(digest, { ...request, plan: { run_id: 'other' } }), false)
  assert.equal(await current(digest, { ...request, nonce: '../bad' }), false)
  const attempt = () => authorizeOnce(digest, request)
  assert.deepEqual((await Promise.all([attempt(), attempt()])).sort(), [false, true])
  assert.equal(await current(digest, request), true)
  await writeFile(path, JSON.stringify({ ...ticket, expiresAt: Date.now() - 1 }))
  assert.equal(await current(digest, request), false)
})

test('artifact manifests reject paths outside the sealed tree and non-tree references', async () => {
  for (const path of ['../secret', '/absolute', 'src/.git/index', 'src//file']) {
    assert.throws(() => gitArtifact('.', [path]), /manifest/)
  }
  await assert.rejects(gitArtifact('.', ['app.js'])('HEAD'), /invalid tree/)
})

test('failed journeys are distinct from unavailable verification', async () => {
  const send = status => async () => ({ status })
  const opts = { port: 14667, challenge: '{}', evidenceDir: tmpdir() }
  await assert.rejects(requestProof({ ...opts, send: send(422) }), JourneyFailure)
  await assert.rejects(requestProof({ ...opts, send: send(503) }), /unavailable/)
})

test('a deployment can add cases but cannot drop or replace private checks', async t => {
  const root = await mkdtemp(join(tmpdir(), 'factory-host-'))
  t.after(() => rm(root, { recursive:true, force:true }))
  const { privateKey } = generateKeyPairSync('ed25519')
  await writeFile(join(root, 'signing.pem'), privateKey.export({format:'pem',type:'pkcs8'}))
  await writeFile(join(root, 'config.json'), JSON.stringify({repo:'shop',suite:'v1',port:0}))
  await writeFile(join(root, 'suite.mjs'), "export const tests = [['private', async () => false]]")
  for (const change of [tests=>tests.clear(), tests=>tests.set('private',async()=>true)]) {
    await assert.rejects(serve(root, (_, config, tests) => {
      change(tests)
      tests.set('extra',async()=>true)
      return {version:config.suite,tests}
    }), /Changed private suite/)
  }
  const server = await serve(root, (_, config, tests) => {
    tests.set('extra',async()=>true)
    return {version:config.suite,tests}
  })
  await new Promise(resolve => server.once('listening',resolve))
  t.after(()=>server.close())
  assert.equal(server.address().address,'127.0.0.1')
  const response = await fetch('http://127.0.0.1:'+server.address().port+'/verify',{method:'POST',body:'{}'})
  assert.equal(response.status,403)
})

test('legacy or incomplete binary pins cannot silently skip guest verification', () => {
  const config = {socket:'/vm.sock',image:'a'.repeat(64),slot:'guest'}
  for (const pin of [{rust:{binary:'b'.repeat(64)}},{binary:{}},{binary:{path:'/bin/example',sha256:'bad'}}]) {
    assert.throws(()=>dockerProfile({...config,...pin}),/binary pin/)
  }
  assert.equal(dockerProfile({...config,binary:{path:'/bin/example',sha256:'b'.repeat(64)}}).slot,'guest')
})
