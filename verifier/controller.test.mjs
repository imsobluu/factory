import test from 'node:test'
import assert from 'node:assert/strict'
import { generateKeyPairSync, verify as verifySignature } from 'node:crypto'
import { mkdtemp, readdir, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { verify } from './controller.mjs'
import { browserProfile, deviceProfile } from './profiles.mjs'
import { authorizeAttempt, handler, requestProof } from './relay.mjs'
import { readFile } from 'node:fs/promises'
import { Readable } from 'node:stream'
import { createHash } from 'node:crypto'

const id = 'journey/order/button/retry/browser'
const tree = '1'.repeat(40)
const image = '2'.repeat(64)
const artifact = '3'.repeat(64)
const { publicKey, privateKey } = generateKeyPairSync('ed25519')
const challenge = JSON.stringify({ suite: 'orders-1', nonce: 'request', cases: [id],
  plan: { version: 1, tree, base: tree, run_id: 'run', policy_digest: image, required: [id] } })

async function config(t) {
  const stateDir = await mkdtemp(join(tmpdir(),'factory-verifier-'))
  t.after(() => rm(stateDir, { recursive: true, force: true }))
  const profile = {
    slot: 'browser1', image,
    provision: async ({ nonce }) => ({ nonce }),
    inspect: async ({ guest }) => ({ ...guest, tree, image, artifact, ready: true }),
    seed: async ({ guest }) => { guest.orders = new Map() },
    destroy: async () => true,
  }
  const retry = async ({ guest }) => {
    for (const key of ['first', 'first', 'second']) guest.orders.set(key, true)
    return guest.orders.size === 2
  }
  const suite = { version: 'orders-1', resolveArtifact: async () => ({ tree, sha256: artifact }),
    tests: new Map([[id, retry]]), profiles: new Map([['browser',profile]]) }
  return { privateKey, stateDir, suite, profile }
}

test('signed results require an observed pass and verified cleanup', async t => {
  const options = await config(t)
  const { body, signature } = await verify(challenge, options)
  assert.ok(verifySignature(null, body, publicKey, signature))
  assert.deepEqual(JSON.parse(body).passed, [id])
  assert.deepEqual(await readdir(options.stateDir), [])
  options.suite.tests.set(id, async () => false)
  await assert.rejects(verify(challenge, options), /did not pass/)
  assert.deepEqual(await readdir(options.stateDir), [])
})

test('a stale instance and an unavailable profile cannot sign', async t => {
  const options = await config(t)
  options.profile.inspect = async () => ({ ready: true, tree: 'other' })
  await assert.rejects(verify(challenge, options), /identity/)
  options.suite.profiles.clear()
  await assert.rejects(verify(challenge, options), /unregistered/)
})

test('exclusive reservation and quarantine survive another request', async t => {
  const options = await config(t)
  options.profile.destroy = async () => false
  await assert.rejects(verify(challenge, options), /quarantined/)
  await assert.rejects(verify(challenge, options), /EEXIST/)
})

test('browser and device sessions close before host reuse', async t => {
  for (const kind of ['browser', 'device']) {
    const options = await config(t)
    const calls = []
    const done = async () => calls.push('close')
    const host = {
      acquire: async () => ({}),
      inspect: async ({ nonce }) => ({ nonce, tree, image, artifact, ready: true }),
      seed: async () => calls.push('seed'),
      release: async () => calls.push('release'),
      isClean: async () => true,
    }
    const profile = kind === 'browser'
      ? browserProfile({ slot: kind, image, host, browserType: { connect: async () => ({
        newContext: async () => ({ newPage: async () => ({}) }), close: done,
      }) } })
      : deviceProfile({ slot: kind, image, host, remote: async () => ({ deleteSession: done }) })
    options.suite.profiles.set('browser', profile)
    options.suite.tests.set(id, async ({ guest }) => Boolean(guest.client.page || guest.client.driver))
    await verify(challenge, options)
    assert.deepEqual(calls, ['seed', 'close', 'release'])
  }
})

test('relay consumes a preauthorized challenge once and preserves exact binary proof', async t => {
  const options = await config(t)
  const allow = new Set([createHash('sha256').update(challenge).digest('hex')])
  const handle = handler({ ...options, authorizeOnce: hash => allow.delete(hash) })
  const send = async (url, opts) => {
    assert.equal(opts.redirect, 'error')
    const req = Object.assign(Readable.from([Buffer.from(opts.body)]), { method: opts.method, url: new URL(url).pathname })
    const response = {
      writeHead(status) { this.status = status; return this },
      end(data) { this.body = Readable.from([Buffer.from(data ?? '')]) },
    }
    await handle(req, response)
    return response
  }
  const args = { port: 14667, challenge, evidenceDir: options.stateDir, send }
  await requestProof(args)
  const bytes = await readFile(join(options.stateDir, 'attestation.json'))
  const signature = await readFile(join(options.stateDir, 'attestation.sig'))
  assert.ok(verifySignature(null, bytes, publicKey, signature))
  await assert.rejects(requestProof(args), /blocked/)
})

test('authorization rejects changed plans, expiry and a fresh nonce on a spent attempt', async t => {
  const { stateDir } = await config(t)
  const request = JSON.parse(challenge)
  const approval = { ...JSON.parse(challenge), attemptId: 'attempt-1', expiresAt: Date.now() + 60000 }
  const authorize = authorizeAttempt({ stateDir, lookup: async run => run === 'run' && approval })
  assert.equal(await authorize('changed', { ...request, plan: { ...request.plan, tree: '4'.repeat(40) } }), false)
  const results = await Promise.all([authorize('first', request), authorize('second', request)])
  assert.deepEqual(results.sort(), [false, true])
  assert.equal(await authorize('replay', { ...request, nonce: 'fresh' }), false)
  approval.attemptId = 'attempt-2'
  approval.expiresAt = Date.now() - 1
  assert.equal(await authorize('late', request), false)
})

test('revocation after guest cleanup prevents signing a passing result', async t => {
  const options = await config(t)
  let active = true
  options.profile.destroy = async () => {
    active = false
    return true
  }
  await assert.rejects(verify(challenge, { ...options, current: () => active }), /approval revoked/)
  assert.deepEqual(await readdir(options.stateDir), [])
})

test('native proof binds evidence following exclusive reservation and verified cleanup', async t => {
  const options = await config(t)
  const digest = 'a'.repeat(64)
  options.profile.evidence = () => digest
  const { body } = await verify(challenge, options)
  assert.equal(JSON.parse(body).artifact_sha256, createHash('sha256').update(artifact + digest).digest('hex'))
  options.profile.evidence = () => 'invalid'
  await assert.rejects(verify(challenge, options), /Invalid device evidence/)
  assert.deepEqual(await readdir(options.stateDir), [])
  const acquired = Promise.withResolvers()
  const release = Promise.withResolvers()
  options.profile.evidence = () => digest
  const seed = options.profile.seed
  options.profile.seed = async args => { await seed(args); acquired.resolve(); await release.promise }
  const active = verify(challenge, options)
  await acquired.promise
  try {
    await assert.rejects(verify(challenge, options), /EEXIST/)
  } finally {
    release.resolve()
  }
  await active
  assert.deepEqual(await readdir(options.stateDir), [])
})
