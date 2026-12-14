import { constants, closeSync, fstatSync, lstatSync, mkdirSync, openSync, readFileSync, writeFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { isDeepStrictEqual, parseArgs } from 'node:util'
import { execute, generate, memory, validateResult } from './engine.mjs'
import { propose } from './planner.mjs'

const hash = bytes => createHash('sha256').update(bytes).digest('hex')
const uuid = /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/

export function readAttempt(root, attempt) {
  const files = attempt.evidence.filter(file => file.filename === 'qa.json')
  if (!uuid.test(attempt.id) || files.length !== 1) throw Error('Missing replay evidence')
  const file = join(root, 'runs', attempt.id, 'evidence', 'qa.json')
  const fd = openSync(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
  try {
    const stat = fstatSync(fd)
    if (!stat.isFile() || stat.nlink !== 1 || stat.size > 32768) throw Error('Invalid replay file')
    const bytes = readFileSync(fd)
    if (hash(bytes) !== files[0].sha256 || bytes.length !== files[0].bytes) throw Error('Changed replay evidence')
    return JSON.parse(bytes)
  } finally {
    closeSync(fd)
  }
}

export function reproduce(root, sweep, profile) {
  const [left, right] = sweep.attempts.map(attempt => readAttempt(root, attempt).exploration)
  for (const result of [left,right]) validateResult(profile, result, sweep.exploration.plan)
  const findings = [...new Set(left.outcomes.filter(Boolean))]
  const flaky = sweep.status === 'flaky' || !isDeepStrictEqual(left, right)
  if (!flaky && sweep.status !== (findings.length ? 'confirmed' : 'clean')) throw Error('Inconsistent QA verdict')
  return { ...sweep, status: flaky ? 'flaky' : sweep.status, exploration: left, findings: flaky ? [] : findings }
}

export function campaign({root, binary, repo, profile, checkout, verify = reproduce}) {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,80}$/.test(repo)) throw Error('Invalid project')
  const paused = () => lstatSync(join(root, 'state', 'automation.paused'), {throwIfNoEntry:false})
  if (paused()) return {status:'paused'}
  const dir = join(root, 'state', 'qa', repo)
  mkdirSync(dir, {recursive:true, mode:0o700})
  const history = memory(profile, dir)
  const {proposals, planning} = checkout ? propose(profile, history, resolve(checkout)) : {proposals: []}
  const plan = generate(profile, history, proposals)
  if (paused()) return {status:'paused'}
  const result = execute(root, binary, repo, plan)
  if (result.status === 'busy') return {status:'busy'}
  if (result.repo !== repo || !uuid.test(result.id) || !/^[a-f0-9]{40}$/.test(result.base)
    || result.attempts.length !== 2 || result.attempts[0].id !== result.id
    || result.attempts[1].id === result.id) throw Error('Invalid replay manifest')
  const run = verify(root, {...result, exploration:{plan}}, profile)
  run.planning = planning
  writeFileSync(join(dir, run.id + '.json'), JSON.stringify(run), {flag:'wx', mode:0o600})
  return run
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const { values } = parseArgs({options:{
    root:{type:'string'}, repo:{type:'string'}, profile:{type:'string'},
    factory:{type:'string', default:'factory'}, models:{type:'string'}
  }})
  const profile = JSON.parse(readFileSync(values.profile))
  console.log(JSON.stringify(campaign({root:resolve(values.root), binary:values.factory, repo:values.repo,
    profile, checkout:values.models})))
}
