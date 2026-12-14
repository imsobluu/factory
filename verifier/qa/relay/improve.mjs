import { specs } from './relay-profile.mjs'
import { createHash, randomUUID } from 'node:crypto'
import { existsSync, mkdirSync, readdirSync, readFileSync, renameSync, statSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { pathToFileURL } from 'node:url'
import { isDeepStrictEqual, parseArgs } from 'node:util'
import { cases } from './catalog.mjs'
import { report } from './report.mjs'

const key = (...parts) => createHash('sha256').update(JSON.stringify(['relay', ...parts])).digest('hex')
const read = path => JSON.parse(readFileSync(path, 'utf8'))
const destinations = ['contract', 'adapter', 'playbook', 'design', 'backlog']
const token = value => typeof value === 'string' && /^[\w.-]{1,64}$/.test(value)

function verifiedRuns(root) {
  const dir = join(root, 'state', 'qa', 'relay')
  const used = new Set()
  return readdirSync(dir).filter(name => /^[a-f0-9-]{36}\.json$/.test(name)).map(name => {
    const path = join(dir, name)
    const saved = read(path)
    if (name !== saved.id + '.json') throw Error('Mismatched report identity')
    let time = 0
    const attempts = saved.attempts.map(({ id, digest }) => {
      if (!/^[a-f0-9-]{36}$/.test(id) || used.has(id)) throw Error('Invalid or reused replay')
      used.add(id)
      const stat = statSync(join(root, 'runs', id, 'evidence', 'qa.json'))
      time = Math.max(time, stat.mtimeMs)
      const bytes = stat.size
      return { id, evidence: [{ filename: 'qa.json', bytes, sha256: digest }] }
    })
    const run = report(root, { ...saved, repo: 'relay', attempts }, saved.version)
    const recorded = saved.identityVersion === 2 ? run.findings
      : [...new Set(run.findings.map(id => specs(run.exploration)[id]?.category ?? id))]
    if (!isDeepStrictEqual(recorded, saved.findings)) throw Error('Inconsistent findings')
    return { ...run, time }
  }).sort((a, b) => a.time - b.time || a.id.localeCompare(b.id))
}

export function episodes(runs) {
  const open = new Map()
  const changes = new Set()
  const records = []
  for (const run of runs) {
    if (run.status === 'flaky') continue
    const catalog = { ...cases, ...specs(run.exploration) }
    for (const id of Object.keys(catalog)) {
      if (!run.findings.includes(id)) {
        const prior = open.get(id)
        if (prior && prior.base !== run.base) {
          prior.clearedBy = run.id
          open.delete(id)
        }
        continue
      }
      if (open.has(id)) {
        open.get(id).observations++
        continue
      }
      const incident = key(id, run.base)
      if (changes.has(incident)) continue
      changes.add(incident)
      const record = { incident, source: 'qa', category: catalog[id].category ?? id, path: catalog[id].path,
        base: run.base, evidence: run.id, observations: 1 }
      records.push(record)
      open.set(id, record)
    }
  }
  return records
}

export function reviews(db, corrections = []) {
  const rows = db.prepare(`SELECT r.run_id, r.issue_json, r.task, f.file, f.title
    FROM findings f JOIN runs r ON r.run_id=f.run_id AND r.repo=f.repo
    WHERE r.repo='relay' AND f.severity='BLOCK' AND r.status NOT IN ('running','queued')
    ORDER BY f.id`).all()
  const lookup = db.prepare(`SELECT run_id, issue_json, task FROM runs WHERE run_id=? AND repo='relay'
    AND status NOT IN ('running','queued')`)
  for (const { repo, run, path, category } of corrections) {
    const source = lookup.get(run)
    if (!source || repo !== 'relay' || !token(category) || typeof path !== 'string'
      || !/^[a-zA-Z0-9_./-]{1,256}$/.test(path) || path.startsWith('/') || path.split('/').includes('..')) {
      throw Error('Invalid owner correction')
    }
    rows.push({ ...source, file: path, title: category, ownerCorrection: true })
  }
  const records = new Map()
  for (const row of rows) {
    const issue = JSON.parse(row.issue_json)
    const change = key('change', issue?.number ?? issue?.external_id ?? row.task.trim().replace(/\s+/g, ' '))
    const category = key(row.file, row.title.trim().toLowerCase().replace(/\s+/g, ' '))
    const source = row.ownerCorrection ? 'owner' : 'review'
    const incident = key(source, category, change)
    if (records.has(incident)) records.get(incident).observations++
    else records.set(incident, { incident, source, category, change, path: row.file,
      title: row.title.slice(0, 160), evidence: row.run_id, observations: 1 })
  }
  return [...records.values()]
}

function decisionsFor(records, history) {
  const known = new Set(records.map(record => record.incident))
  const ids = new Set()
  const current = new Map()
  if (!Array.isArray(history)) throw Error('Expected a list of decisions')
  for (const entry of history) {
    const { id, repo, incident, supersedes, owner, decision, destination, category, reviewOn } = entry
    if (repo !== 'relay' || !known.has(incident) || !token(id) || ids.has(id) || !token(owner)
      || supersedes !== current.get(incident)?.id || !destinations.includes(destination)
      || !['confirm', 'dismiss', 'nominate', 'retire'].includes(decision) || !token(category)
      || !/^\d{4}-\d\d-\d\d$/.test(reviewOn) || new Date(reviewOn).toISOString().slice(0, 10) !== reviewOn
      || typeof entry.resolution !== 'string' || !entry.resolution.trim() || entry.resolution.length > 512) {
      throw Error('Invalid, orphaned or conflicting Relay decision')
    }
    ids.add(id)
    current.set(incident, entry)
  }
  return current
}

export function summarize(records, history = [], today = new Date().toISOString().slice(0, 10)) {
  const current = decisionsFor(records, history)
  const groups = new Map()
  const attention = []
  for (const record of records) {
    const entry = current.get(record.incident)
    if (entry ? ['dismiss', 'retire'].includes(entry.decision) : record.source !== 'qa') continue
    if (entry && entry.reviewOn <= today) attention.push(entry.id)
    const category = entry?.category ?? record.category
    const destination = entry?.destination ?? 'contract'
    const id = key(category, destination, record.path)
    if (!groups.has(id)) groups.set(id, { id, category, destination, path: record.path,
      evidence: new Map(), nominated: false })
    const group = groups.get(id)
    group.evidence.set(record.change ?? record.evidence, record.evidence)
    if (entry?.decision === 'nominate') group.nominated = true
  }
  const proposals = []
  for (const group of groups.values()) {
    if (group.destination === 'backlog' || (!group.nominated && group.evidence.size < 3)) continue
    const spec = Object.hasOwn(cases, group.category) ? cases[group.category] : undefined
    const example = spec?.path === group.path && group.destination === 'contract'
      ? { steps: spec.steps, accept: spec.expected, reject: spec.actual, diagnostic: spec.title } : undefined
    proposals.push({ ...group, evidence: [...group.evidence.values()], example, state: 'needs_owner_review' })
  }
  return { repo: 'relay', incidents: records, decisions: history, reviewDue: attention, proposals }
}

export function generate(root, qaOnly = false) {
  const runs = verifiedRuns(root)
  const dir = join(root, 'state', 'improvement', 'relay')
  const decisions = join(dir, 'decisions.json')
  const corrections = join(dir, 'corrections.json')
  const records = episodes(runs)
  if (!qaOnly) {
    const db = new DatabaseSync(join(root, 'state', 'factory.db'), { readOnly: true })
    try {
      records.push(...reviews(db, existsSync(corrections) ? read(corrections) : []))
    } finally {
      db.close()
    }
  }
  const summary = summarize(records, existsSync(decisions) ? read(decisions) : [])
  const generated = new Date().toISOString()
  const result = { generated, qaOnly, sweeps: runs.length, flaky: runs.filter(run => run.status === 'flaky').length, ...summary }
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const path = join(dir, generated.replaceAll(':', '-') + '.json')
  const data = JSON.stringify(result, null, 2) + '\n'
  writeFileSync(path, data, { flag: 'wx', mode: 0o600 })
  const tmp = join(dir, randomUUID() + '.tmp')
  writeFileSync(tmp, data, { flag: 'wx', mode: 0o600 })
  renameSync(tmp, join(dir, 'latest.json'))
  return { path, sweeps: runs.length, incidents: records.length, proposals: result.proposals.length, due: result.reviewDue.length }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { values } = parseArgs({ options: { root: { type: 'string' }, 'qa-only': { type: 'boolean' } } })
  console.log(JSON.stringify(generate(resolve(values.root), values['qa-only'])))
}
