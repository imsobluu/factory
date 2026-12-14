import assert from 'node:assert/strict'
import { randomUUID, createHash } from 'node:crypto'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import test from 'node:test'
import { cases, seed, version } from './qa/relay/catalog.mjs'
import { episodes, generate, reviews, summarize } from './qa/relay/improve.mjs'

const fail = base => ({ base, id: randomUUID(), findings: ['filename'], status: 'confirmed' })
const clean = base => ({ base, id: randomUUID(), findings: [], status: 'clean' })
const decision = (record, action) => ({ id: randomUUID(), incident: record.incident, category: 'filename',
  destination: 'contract', resolution: 'Validate a long destination', repo: 'relay',
  owner: 'team', reviewOn: '2030-01-01', decision: action })

test('only new failures after independent clean observations advance the threshold', () => {
  const runs = [fail('a'), fail('a'), { ...clean('b'), status: 'flaky' }, fail('c')]
  const single = episodes(runs)
  assert.equal(single.length, 1)
  assert.equal(single[0].observations, 3)
  assert.equal(summarize(single).proposals.length, 0)
  const records = episodes([...runs, clean('d'), fail('e'), clean('f'), fail('g')])
  const { proposals } = summarize(records)
  assert.equal(proposals.length, 1)
  assert.equal(proposals[0].evidence.length, 3)
  assert.equal(proposals[0].state, 'needs_owner_review')
  assert.equal(proposals[0].example.accept, cases.filename.expected)
  assert.equal(proposals[0].example.reject, cases.filename.actual)
  assert.equal(summarize(records, [decision(records[1], 'dismiss')]).proposals.length, 0)
})

test('owner nominations are scoped, reversible and require an unambiguous decision history', () => {
  const records = episodes([fail('a')])
  const first = decision(records[0], 'nominate')
  const next = decision(records[0], 'retire')
  assert.equal(summarize(records, [first]).proposals.length, 1)
  assert.deepEqual(summarize(records, [first], '2030-01-01').reviewDue, [first.id])
  for (const override of [{repo:'other'}, {incident:'unknown'}, {destination:'builder'}, {owner:''}]) {
    assert.throws(() => summarize(records, [{...first,...override}]), /Invalid/)
  }
  assert.throws(() => summarize(records, [first, next]), /conflicting/)
  const retired = summarize(records, [first, { ...next, supersedes: first.id }])
  assert.equal(retired.proposals.length, 0)
  assert.equal(retired.decisions.length, 2)
})

function database(file = ':memory:') {
  const db = new DatabaseSync(file)
  db.exec(`CREATE TABLE runs(run_id,repo,status,issue_json,task);
    CREATE TABLE findings(id INTEGER PRIMARY KEY,run_id,repo,severity,file,title,detail);`)
  return db
}

test('review retries for one issue count once and require owner confirmation', t => {
  const db = database()
  t.after(() => db.close())
  for (const [id, repo, issue] of [['a','relay',1],['b','relay',1],['c','other',2],['d','relay',3],['e','relay',4]]) {
    db.prepare('INSERT INTO runs VALUES (?,?,?,?,?)').run(id, repo, 'pass', JSON.stringify({ number: issue }), 'private task')
    db.prepare('INSERT INTO findings VALUES (NULL,?,?,?,?,?,?)').run(id, repo, 'BLOCK', cases.filename.path, 'Long name', 'private finding')
  }
  const rows = reviews(db)
  assert.equal(rows.length, 3)
  assert.equal(rows[0].observations, 2)
  assert.equal(summarize(rows).proposals.length, 0)
  const summary = summarize(rows, rows.map(row => decision(row, 'confirm')))
  assert.equal(summary.proposals.length, 1)
  assert.doesNotMatch(JSON.stringify(summary), /private/)
  const correction = {repo:'relay',path:cases.filename.path,run:'a',category:'filename'}
  const combined = reviews(db, [{ ...correction, run: 'b' }])
  assert.equal(combined.at(-1).source, 'owner')
  const sameIssue = [combined[0], combined[1], combined.at(-1)]
  assert.equal(summarize(sameIssue, sameIssue.map(row => decision(row, 'confirm'))).proposals.length, 0)
  assert.throws(() => reviews(db, [{...correction,run:'c'}]), /Invalid/)
})

test('changed replay evidence cannot replace the last valid weekly report', t => {
  const root = mkdtempSync(join(tmpdir(), 'factory-improve-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const dir = join(root, 'state', 'qa', 'relay')
  mkdirSync(dir, { recursive: true })
  database(join(root, 'state', 'factory.db')).close()
  const results = Object.fromEntries(Object.keys(cases).map(id => [id, id !== 'filename']))
  const bytes = JSON.stringify({ version, seed, rust: { source: 'a'.repeat(64), binary: 'b'.repeat(64) }, actions: 20, results, firstRejected: 179 })
  const attempts = [randomUUID(),randomUUID()].map(id => {
    const path = join(root, 'runs', id, 'evidence')
    mkdirSync(path, { recursive: true })
    writeFileSync(join(path, 'qa.json'), bytes)
    return { id, digest: createHash('sha256').update(bytes).digest('hex') }
  })
  const id = attempts[0].id
  writeFileSync(join(dir, id + '.json'), JSON.stringify({ ...fail('a'.repeat(40)), id, attempts }))
  const result = generate(root)
  assert.equal(result.incidents, 1)
  writeFileSync(join(root,'runs',id,'evidence','qa.json'), '{}')
  assert.throws(() => generate(root), /Changed/)
  assert.deepEqual(readFileSync(join(root,'state','improvement','relay','latest.json')), readFileSync(result.path))
})
