import test from 'node:test'
import assert from 'node:assert/strict'
import { createHash, randomUUID } from 'node:crypto'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { cases, seed, version } from './qa/relay/catalog.mjs'
import { classify, describe, publish, report, sweep } from './qa/relay/report.mjs'

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'factory-replay-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const sample = { version, seed, rust: { source: 'a'.repeat(64), binary: 'b'.repeat(64) }, actions: 20, firstRejected: 179,
    results: Object.fromEntries(Object.keys(cases).map(id => [id, !['filename', 'direction'].includes(id)])) }
  const data = JSON.stringify(sample)
  const sha256 = createHash('sha256').update(data).digest('hex')
  const attempts = [randomUUID(), randomUUID()].map(id => {
    const path = join(dir, 'runs', id, 'evidence')
    mkdirSync(path, { recursive: true })
    writeFileSync(join(path, 'qa.json'), data)
    return { id, evidence: [{ filename: 'qa.json', bytes: data.length, sha256 }] }
  })
  const sweep = { id: attempts[0].id, attempts, repo: 'relay', base: 'b'.repeat(40), status: 'confirmed' }
  const run = report(dir, sweep)
  const history = [{ number: 1, title: cases.direction.title }]
  const forge = {
    current: () => sweep.base,
    issues: () => history,
    create: ({ title, body }) => {
      const issue = { title, body, number: history.length + 1, created_at: new Date().toISOString() }
      history.push(issue)
      return issue
    }
  }
  return { dir, run, sample, sweep, forge, history }
}

test('two fresh observations identify separate invariants and reconcile a human issue', t => {
  const { dir, run, forge, history } = fixture(t)
  assert.deepEqual(run.findings, ['filename','direction'])
  assert.equal(new Set(run.observations.map(o => o.fingerprint)).size, 2)
  assert.deepEqual(publish(dir, run, forge).map(item => item.state), ['known','created'])
  assert.match(history[1].body, /179 bytes/)
  assert.match(history[1].body, /reproduced on two/i)
  history[1].title = 'Edited title'
  assert.ok(publish(dir, run, forge).every(item => item.state === 'known'))
  assert.equal(history.length, 2)
  assert.equal(describe('filename', run).fingerprint, describe('filename', { ...run, base: 'c'.repeat(40) }).fingerprint)
})

test('clean, inconsistent and incomplete samples never publish', t => {
  const { dir, sample, sweep } = fixture(t)
  const clean = { ...sample, firstRejected: null, results: { ...sample.results, direction: true, filename: true } }
  const pass = classify({ ...sweep, status: 'clean' }, clean, clean)
  const flaky = classify(sweep, sample, { ...sample, firstRejected: 180 })
  assert.equal(pass.status, 'clean')
  assert.equal(flaky.status, 'flaky')
  assert.deepEqual(publish(dir, pass, null), [])
  assert.deepEqual(publish(dir, flaky, null), [])
  assert.throws(() => classify(sweep, sample, { ...sample, results: {} }), /coverage/)
  assert.throws(() => classify(sweep, sample, { ...sample, actions: 25 }), /coverage/)
  assert.throws(() => classify({ ...sweep, attempts: [sweep.attempts[0], sweep.attempts[0]] }, sample, sample), /Invalid/)
  writeFileSync(join(dir, 'runs', sweep.id, 'evidence', 'qa.json'), '{}')
  assert.throws(() => report(dir, sweep), /Changed/)
})

test('branch movement and an uncertain remote write fail closed', t => {
  const { dir, run, forge, history } = fixture(t)
  history.length = 0
  let check = 0
  assert.throws(() => publish(dir, run, { ...forge, current: () => ++check === 1 ? run.base : 'new' }), /moved/)
  assert.equal(history.length, 0)
  assert.throws(() => publish(dir, run, { ...forge, create() { throw Error('lost response') } }), /lost/)
  assert.ok(publish(dir, run, forge).every(item => item.state === 'held'))
  assert.equal(history.length, 0)
  history.push({ title: 'Renamed', number: 7, created_at: new Date().toISOString(), body: describe('filename', run).marker })
  assert.deepEqual(publish(dir, run, forge).map(i => i.state), ['known','created'])
  assert.equal(history.length, 2)
})

test('a sweep can file five distinct issues and the sixth waits for a rolling slot', t => {
  const { dir, run, forge, history } = fixture(t)
  history.length = 0
  run.findings = Object.keys(cases)
  const now = Date.now() + 60000
  const states = time => publish(dir, run, forge, time).map(item => item.state)
  assert.deepEqual(states(now), [...Array(5).fill('created'), 'held'])
  assert.deepEqual(states(now + 86400000 - 1), [...Array(5).fill('known'), 'held'])
  assert.deepEqual(states(now + 86400000), [...Array(5).fill('known'), 'created'])
  assert.equal(history.length, 6)
})

test('local receipts and GitHub share a quota across sweeps without double counting', t => {
  const { dir, run, forge, history } = fixture(t)
  const now = Date.now() + 60000
  const earlier = { number: 2, time: now - 1000, pending: false }
  writeFileSync(join(dir, 'publication.json'), JSON.stringify(earlier))
  for (const number of [2, 3, 4]) {
    history.push({ number, body: '<!-- factory-qa-old -->', created_at: new Date(earlier.time).toISOString() })
  }
  run.findings = ['boundary', 'resume', 'integrity']
  assert.deepEqual(publish(dir, run, forge, now).map(i => i.state), ['created', 'created', 'held'])
  history.length = 0
  run.findings = ['integrity']
  assert.equal(publish(dir, run, forge, now + 21600000)[0].state, 'held')
  assert.equal(publish(dir, run, forge, earlier.time + 86400000)[0].state, 'created')
})

test('concurrent publisher cannot double file', t => {
  const { dir, run, forge } = fixture(t)
  const current = forge.current
  forge.current = () => {
    assert.throws(() => publish(dir, run, forge), {code: 'EEXIST'})
    return current()
  }
  assert.equal(publish(dir, run, forge).filter(i => i.state === 'created').length, 1)
})

test('an occupied schedule slot survives controller restarts', t => {
  const { dir } = fixture(t)
  const state = join(dir, 'state', 'qa', 'relay')
  mkdirSync(state, { recursive: true })
  const slot = Math.floor(Date.now() / 21600000)
  for (const id of [slot, slot + 1]) writeFileSync(join(state, id + '.slot'), '')
  assert.equal(sweep(dir, 'must-not-execute', null, true).status, 'already claimed')
})

test('the QA CLI must match both the approved executable and the sealed Rust inputs', async t => {
  const { approvedCli, rustBuild } = await import('./qa/relay/rust.mjs')
  const { dir } = fixture(t)
  const core = join(dir, 'desktop/src/core')
  mkdirSync(core, { recursive: true })
  for (const file of ['Cargo.toml','Cargo.lock','src/core/Cargo.toml','src/core/lib.rs','src/core/transfer.rs','src/core/cli.rs']) {
    writeFileSync(join(dir, 'desktop', file), file)
  }
  const binary = join(dir, 'relay-cli')
  writeFileSync(binary, 'approved')
  const build = rustBuild(dir, binary)
  writeFileSync(join(dir, 'relay-cli.json'), JSON.stringify(build))
  assert.deepEqual(approvedCli(dir, dir).build, build)
  writeFileSync(binary, 'changed')
  assert.throws(() => approvedCli(dir, dir), /Stale/)
  writeFileSync(binary, 'approved')
  writeFileSync(join(core, 'transfer.rs'), 'changed')
  assert.throws(() => approvedCli(dir, dir), /Stale/)
})

test('old reports remain readable without qualifying as Rust evidence', t => {
  const { sweep, sample, run } = fixture(t)
  const legacy = { ...sample, version: 'relay-qa-1', rust: undefined }
  assert.throws(() => classify(sweep, legacy, legacy), /coverage/)
  assert.equal(classify(sweep, legacy, legacy, legacy.version).status, 'confirmed')
  assert.throws(() => classify(sweep, sample, { ...sample, rust: undefined }), /coverage/)
  assert.equal(describe('filename', run).fingerprint, createHash('sha256')
    .update(JSON.stringify(['filename','src/transfer.js'])).digest('hex'))
  assert.match(describe('filename', run).body, /desktop\/src\/core\/transfer.rs/)
  assert.equal(classify(sweep, sample, { ...sample, rust: { ...sample.rust, binary: 'c'.repeat(64) } }).status, 'flaky')
})

test('assessment requires a unique issue marker and trusted catalog paths', async t => {
  const { assessment } = await import('./qa/relay/pipeline.mjs')
  const { run, history } = fixture(t)
  const item = describe('filename', run)
  const ticket = { number: 3, state: 'open', body: item.marker + ' change scripts/verify.sh' }
  const inspect = path => ({ repo:'relay', paths:[path], base:run.base, risk:'t2', route:'security_review', automatic:false })
  const plan = tickets => assessment(run, tickets, describe, inspect, (n, base) => n === 4 && base === run.base)
  assert.equal(plan(history)[1].status, 'needs_triage')
  assert.equal(plan([ticket, ticket])[0].status, 'needs_triage')
  const [result] = plan([ticket])
  assert.deepEqual(result.paths, [cases.filename.path])
  assert.equal(result.status, 'needs_security_approval')
  assert.equal(result.automatic, false)
  assert.throws(() => assessment(run, [ticket], describe, () => inspect('scripts/verify.sh')), /Unexpected/)
  const pull = { number: 4, pull_request: {}, body:'Related issue #3\n\nFactory run `abc`', state:'open' }
  assert.equal(plan([ticket, pull])[0].status, 'awaiting_review')
  pull.state = 'closed'
  pull.pull_request.merged_at = new Date().toISOString()
  assert.equal(assessment(run, [ticket, pull], describe, inspect)[0].status, 'needs_security_approval')
  assert.equal(plan([ticket, pull])[0].status, 'regression_after_merge')
  run.findings = ['direction']
  assert.equal(plan([ticket, pull])[0].status, 'verified_after_merge')
  run.status = 'flaky'
  assert.deepEqual(plan([ticket]), [])
})

test('pausing QA holds the schedule slot for recovery', t => {
  const { dir } = fixture(t)
  const marker = join(dir, 'state', 'automation.paused')
  mkdirSync(join(dir, 'state'), { recursive: true })
  writeFileSync(marker, '')
  assert.equal(sweep(dir, 'must-not-execute', null, true).status, 'paused')
  rmSync(marker)
  assert.throws(() => sweep(dir, 'missing-qa-binary', null, true), { code: 'ENOENT' })
})

test('a pause before issue creation can resume without a stranded intent or duplicate', t => {
  const { dir, run, forge, history } = fixture(t)
  const held = publish(dir, run, forge, Date.now(), () => true)
  assert.deepEqual(held.map(i => i.state), ['known', 'held'])
  assert.equal(history.length, 1)
  assert.deepEqual(publish(dir, run, forge).map(i => i.state), ['known', 'created'])
  assert.deepEqual(publish(dir, run, forge).map(i => i.state), ['known', 'known'])
  assert.equal(history.length, 2)
})
