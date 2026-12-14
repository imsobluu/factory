import { proposalId } from './proposals.mjs'
import { constants, closeSync, fstatSync, lstatSync, mkdirSync, openSync, readFileSync, writeFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { isDeepStrictEqual, parseArgs } from 'node:util'
import { execute, findingId, generate, memory, validateResult, workflowId } from './engine.mjs'
import { planTurn } from './planner.mjs'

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
  const findings = left.outcomes.flatMap((failure, i) => failure ? [findingId(left.plan.items[i], failure, profile)] : [])
  const flaky = sweep.status === 'flaky' || !isDeepStrictEqual(left, right)
  if (!flaky && sweep.status !== (findings.length ? 'confirmed' : 'clean')) throw Error('Inconsistent QA verdict')
  return { ...sweep, status: flaky ? 'flaky' : sweep.status, exploration: left, findings: flaky ? [] : findings }
}

export function campaign({root, binary, repo, profile, checkout, verify = reproduce, ask, replay = execute}) {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,80}$/.test(repo)) throw Error('Invalid project')
  const paused = () => lstatSync(join(root, 'state', 'automation.paused'), {throwIfNoEntry:false})
  if (paused()) return {status:'paused'}
  const dir = join(root, 'state', 'qa', repo)
  mkdirSync(dir, {recursive:true, mode:0o700})
  const history = memory(profile, dir)
  const planning = {}
  const proposals = []
  const suggestions = []
  function turn(provider, feedback, base) {
    const {item, error, suggestion} = planTurn(provider, profile, history, resolve(checkout), ask, feedback, base)
    planning[provider] = item ?? error
    if (item) proposals.push(item)
    if (suggestion) suggestions.push({provider, ...suggestion})
    return item
  }
  function observe(plan, base) {
    if (paused()) return {status:'paused'}
    const result = replay(root, binary, repo, plan, base)
    if (result.status === 'busy') return {status:'busy'}
    if (result.repo !== repo || !uuid.test(result.id) || !/^[a-f0-9]{40}$/.test(result.base)
      || (base && result.base !== base) || result.attempts.length !== 2 || result.attempts[0].id !== result.id
      || result.attempts[1].id === result.id) throw Error('Invalid replay manifest')
    return verify(root, {...result, exploration:{plan}}, profile)
  }
  const initial = generate(profile, history)
  let pilot
  if (checkout) {
    const item = turn('codex') ?? initial.items[0]
    if (!proposals.length) proposals.push(item)
    pilot = observe({version:1, seed:initial.seed, items:[item]})
    if (!pilot.exploration) return pilot
    if (paused()) return {status:'paused'}
    const outcome = pilot.status === 'flaky' ? 'inconsistent' : pilot.exploration.outcomes[0] ?? 'passed'
    turn('agy', {item, outcome}, pilot.base)
  }
  const plan = pilot ? generate(profile, history, proposals, initial.seed) : initial
  const run = observe(plan, pilot?.base)
  if (!run.exploration) return run
  if (pilot) {
    const index = plan.items.findIndex(item => isDeepStrictEqual(item, proposals[0]))
    if (pilot.status === 'flaky' || index < 0 || pilot.exploration.outcomes[0] !== run.exploration.outcomes[index]
      || pilot.findings.some(id => !run.findings.includes(id))) {
      run.status = 'flaky'
      run.findings = []
      run.observations = []
    }
    run.pilot = pilot
    run.planning = planning
  }
  const prior = new Set(history.flatMap(h => h.plan.items.map(item => workflowId(item))))
  run.novel = plan.items.filter(item => !prior.has(workflowId(item))).length
  if (!run.novel) suggestions.push({provider:'generator',capability:'Extend workflow coverage',
    expected:'No new inputs selected. Review available actions and data boundaries.'})
  run.contracts = Object.fromEntries(Object.entries(profile).map(([kind,spec]) => [kind,spec.version ?? 1]))
  writeFileSync(join(dir, run.id + '.json'), JSON.stringify(run), {flag:'wx', mode:0o600})
  for (const suggestion of suggestions) {
    const queue = join(dir, 'proposals')
    mkdirSync(queue, {recursive:true, mode:0o700})
    const id = proposalId(suggestion)
    try {
      writeFileSync(join(queue, id + '.json'), JSON.stringify({id, repo, run:run.id, ...suggestion}), {flag:'wx', mode:0o600})
    } catch (error) { if (error.code !== 'EEXIST') throw error }
  }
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
