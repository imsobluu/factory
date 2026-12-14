import { findingId, validateResult } from '../engine.mjs'
import { profile, specs } from './relay-profile.mjs'
import { campaign, readAttempt } from '../campaign.mjs'
import { assessSweep } from './pipeline.mjs'
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { lstatSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { isDeepStrictEqual, parseArgs } from 'node:util'
import { cases, seed, version } from './catalog.mjs'

const hash = bytes => createHash('sha256').update(bytes).digest('hex')
const ids = Object.keys(cases)
const uuid = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/
const dailyLimit = 5
const day = 86400000
const fingerprintOf = id => id.startsWith('explore-') ? hash(JSON.stringify(['relay',id])) : hash(JSON.stringify([id, id === 'direction' ? cases[id].path : 'src/transfer.js']))

export function classify(sweep, left, right, suite = version) {
  if (sweep.repo !== 'relay' || !/^[0-9a-f]{40}$/.test(sweep.base) || !uuid.test(sweep.id)
    || sweep.attempts.length !== 2 || sweep.id !== sweep.attempts[0].id
    || sweep.id === sweep.attempts[1].id || !uuid.test(sweep.attempts[1].id)) throw Error('Invalid QA sweep')
  for (const sample of [left, right]) {
    if (sample.exploration !== undefined || sweep.exploration) {
      if (suite !== version || !sample.exploration) throw Error('Missing exploration evidence')
      validateResult(profile, sample.exploration, sweep.exploration?.plan)
    }
    const extra = sample.exploration?.plan.items.reduce((n, item) =>
      n + (item.kind === 'receive' ? item.steps.length + 1 : 1), 0) ?? 0
    if (sample.version !== suite || ![version, 'relay-qa-1'].includes(suite)
      || (suite === version && (!/^[0-9a-f]{64}$/.test(sample.rust?.source) || !/^[0-9a-f]{64}$/.test(sample.rust?.binary)))
      || sample.seed !== seed || !Number.isInteger(sample.actions)
      || sample.actions < 12 + extra || sample.actions > 24 + extra || !isDeepStrictEqual(Object.keys(sample.results), ids)
      || ids.some(id => typeof sample.results[id] !== 'boolean')
      || (sample.results.filename ? sample.firstRejected !== null
        : !Number.isInteger(sample.firstRejected) || sample.firstRejected < 12 || sample.firstRejected > 200)) {
      throw Error('Incomplete QA coverage')
    }
  }
  if (sweep.status === 'flaky' || !isDeepStrictEqual(left, right)) return { status: 'flaky', findings: [] }
  const findings = ids.filter(id => !left.results[id])
  left.exploration?.outcomes.forEach((failure, i) => {
    if (failure) findings.push(findingId(left.exploration.plan.items[i], failure, profile))
  })
  const status = findings.length ? 'confirmed' : 'clean'
  if (status !== sweep.status) throw Error('Inconsistent QA verdict')
  return { status, findings }
}

export function report(root, sweep, suite = version) {
  const observations = sweep.attempts.map(attempt => readAttempt(root, attempt))
  const { status, findings } = classify(sweep, ...observations, suite)
  const exploration = observations[0].exploration
  const catalog = { ...cases, ...specs(exploration) }
  return { exploration, identityVersion: 2, version: suite, rust: observations[0].rust, seed, base: sweep.base, id: sweep.id, platform: process.platform, node: process.version,
    attempts: sweep.attempts.map(a => ({ id: a.id, digest: a.evidence.find(e => e.filename === 'qa.json').sha256 })),
    status, findings,
    observations: findings.map(id => {
      const { path, steps, expected, actual } = catalog[id]
      return { id, path, steps, expected, actual, severity: id === 'integrity' || id === 'overwrite' ? 'high' : 'medium',
        fingerprint: fingerprintOf(id) }
    }),
    firstRejected: observations[0].firstRejected, actions: observations.map(o => o.actions) }
}

export function describe(id, run) {
  const item = cases[id] ?? specs(run.exploration)[id]
  const fingerprint = fingerprintOf(id)
  const marker = '<!-- factory-qa-' + fingerprint + ' -->'
  const detail = id === 'filename'
    ? ' The first failing ASCII name was ' + run.firstRejected + ' bytes. A name one byte shorter worked.' : ''
  const body = [
    '### Reproduction', item.steps,
    '### Expected', item.expected,
    '### Observed', item.actual + detail,
    '### Verification',
    'Reproduced on two fresh read-only checkouts of `' + run.base + '` using synthetic data.',
    'Area `' + item.path + '` · ' + run.platform + ' · Rust CLI ' + run.rust.binary + ' · Node harness ' + run.node + ' · ' + version + ' · seed ' + (run.exploration?.plan.seed ?? seed),
    'Evidence SHA-256 ' + run.attempts.map(a => '`' + a.digest + '`').join(' and '), marker
  ].join('\n\n')
  return { title: item.title, body, marker, fingerprint, match: item.match }
}

function github(repo) {
  if (!/^[\w-]+\/relay$/i.test(repo)) throw Error('Expected a Relay repository')
  const api = (suffix, options = [], input) => JSON.parse(execFileSync('gh',
    ['api', '--hostname', 'github.com', 'repos/' + repo + suffix, ...options],
    { encoding: 'utf8', timeout: 30000, maxBuffer: 8388608, input }))
  return {
    current() {
      const meta = api('')
      if (!meta.private || meta.full_name.toLowerCase() !== repo.toLowerCase() || meta.default_branch !== 'main') {
        throw Error('Expected the configured private repository and main branch')
      }
      return api('/commits/main').sha
    },
    included(number, base) {
      if (!Number.isSafeInteger(number) || number <= 0) throw Error('Invalid pull request')
      const pull = api('/pulls/' + number)
      const sha = pull.merge_commit_sha
      if (!pull.merged || pull.base.ref !== 'main' || !/^[0-9a-f]{40}$/.test(sha)) return false
      return ['identical', 'ahead'].includes(api('/compare/' + sha + '...' + base + '?per_page=1').status)
    },
    issues: () => api('/issues?state=all&per_page=100', ['--paginate', '--slurp']).flat(),
    create: ({ title, body }) => api('/issues', ['--method', 'POST', '--input', '-'], JSON.stringify({title, body}))
  }
}

export function publish(dir, run, forge, now = Date.now(), isPaused = () => false) {
  if (run.status !== 'confirmed' || !run.findings.length) return []
  const lock = join(dir, 'publisher.lock')
  writeFileSync(lock, run.id, { flag: 'wx', mode: 0o600 })
  try {
    return publishLocked(dir, run, forge, now, isPaused)
  } finally {
    unlinkSync(lock)
  }
}

function publishLocked(dir, run, forge, now, isPaused) {
  if (forge.current() !== run.base) throw Error('QA base is no longer current')
  const issues = forge.issues()
  const outcomes = []
  const pending = []
  for (const id of run.findings) {
    const item = describe(id, run)
    const known = issues.find(issue => !issue.pull_request && (issue.body?.includes(item.marker) || (!id.startsWith('explore-') && (item.match?.test(issue.title) || issue.title === item.title))))
    if (known) outcomes.push({ id, state: 'known', number: known.number })
    else pending.push({ id, item })
  }
  const ledger = join(dir, 'publication.json')
  let prior
  try { prior = JSON.parse(readFileSync(ledger)) } catch (error) { if (error.code !== 'ENOENT') throw error }
  const recent = new Map()
  function count({ number, time }) {
    if (!Number.isSafeInteger(number) || number <= 0 || !Number.isFinite(time)) throw Error('Invalid publication record')
    if (time > now - day) recent.set(number, Math.max(time, recent.get(number) ?? time))
  }
  for (const issue of issues) {
    if (!issue.pull_request && issue.body?.includes('<!-- factory-qa-')) {
      count({ number: issue.number, time: Date.parse(issue.created_at) })
    }
  }
  for (const record of prior?.history ?? []) count(record)
  if (prior && (prior.pending || prior.number === undefined)) {
    const match = issues.find(issue => !issue.pull_request && issue.body?.includes('<!-- factory-qa-' + prior.fingerprint + ' -->'))
    if (!match) return outcomes.concat(pending.map(({ id }) => ({ id, state: 'held' })))
    prior = { ...prior, pending: false, number: match.number }
    writeFileSync(ledger, JSON.stringify(prior))
  }
  if (prior) count(prior)
  for (const { id, item } of pending) {
    if (recent.size >= dailyLimit) {
      outcomes.push({ id, state: 'held' })
      continue
    }
    if (forge.current() !== run.base) throw Error('QA base moved before publication')
    if (isPaused()) {
      outcomes.push({ id, state: 'held' })
      continue
    }
    const history = Array.from(recent, ([number, time]) => ({ number, time }))
    const intent = { time: now, id, run: run.id, fingerprint: item.fingerprint, history }
    writeFileSync(ledger, JSON.stringify({ ...intent, pending: true }), { mode: 0o600 })
    const issue = forge.create(item)
    if (!Number.isSafeInteger(issue.number) || issue.number <= 0) throw Error('Uncertain issue creation')
    const record = { ...intent, time: Math.max(now, Date.parse(issue.created_at) || now), pending: false, number: issue.number }
    writeFileSync(ledger, JSON.stringify(record))
    count(record)
    outcomes.push({ id, state: 'created', number: issue.number })
  }
  return outcomes
}

function paused(root) {
  return lstatSync(join(root, 'state', 'automation.paused'), { throwIfNoEntry: false }) !== undefined
}

export function sweep(root, binary, repo, scheduled, assess = false, readOnlyRepo, options = {}) {
  if (readOnlyRepo && repo) throw Error('Choose read-only assessment or publication')
  if (assess && !repo) throw Error('Use --assess-only OWNER/relay for read-only assessment')
  if (paused(root)) return { status: 'paused' }
  const dir = join(root, 'state', 'qa', 'relay')
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  if (scheduled && repo && !options.models) throw Error('Scheduled publication requires --models')
  if (scheduled) {
    const slot = Math.floor(Date.now() / (day / 4))
    try { writeFileSync(join(dir, slot + '.slot'), '', { flag: 'wx' }) }
    catch (error) { if (error.code === 'EEXIST') return { status: 'already claimed' }; throw error }
  }
  const run = campaign({root, binary, repo:'relay', profile, checkout:options.models, verify:(root, sweep) => report(root, sweep)})
  if (['busy','paused'].includes(run.status)) return run
  const filename = join(dir, run.id + '.json')
  execFileSync(binary, ['--root', root, 'audit', 'relay', '--base', run.base], { timeout: 60000 })
  const forge = (repo || readOnlyRepo) && github(repo || readOnlyRepo)
  if (repo) {
    run.issues = publish(dir, run, forge, Date.now(), () => paused(root))
    writeFileSync(filename, JSON.stringify(run))
  }
  if (assess || readOnlyRepo) {
    run.assessments = assessSweep(root, binary, forge, run, describe)
    writeFileSync(filename, JSON.stringify(run))
  }
  return run
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { values } = parseArgs({ options: {
    root: { type: 'string' }, factory: { type: 'string', default: 'factory' },
    publish: { type: 'string' }, scheduled: { type: 'boolean' }, assess: { type: 'boolean' }, 'assess-only': { type: 'string' }, models: { type: 'string' }
  } })
  console.log(JSON.stringify(sweep(resolve(values.root), values.factory, values.publish, values.scheduled, values.assess, values['assess-only'], values)))
}
