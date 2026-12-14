import { randomInt } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { readFileSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { isDeepStrictEqual } from 'node:util'

const key = item => JSON.stringify([item.kind, item.variant, item.value, item.steps])
const fields = (obj, names) => obj && typeof obj === 'object' && !Array.isArray(obj)
  && isDeepStrictEqual(Object.keys(obj).sort(), names.split(' ').sort())

export function validateItem(profile, item) {
  if (!fields(item, 'kind variant value steps') || !Object.hasOwn(profile, item.kind)) throw Error('Unknown workflow')
  const spec = profile[item.kind]
  if (typeof item.kind !== 'string' || !spec.variants.includes(item.variant)
    || !Number.isSafeInteger(item.value) || item.value < spec.min || item.value > spec.max
    || !Array.isArray(item.steps) || !item.steps.length || item.steps.length > 4
    || item.steps.some(step => !spec.steps.includes(step))) throw Error('Invalid workflow parameters')
  return item
}

export function validatePlan(profile, plan) {
  if (!fields(plan, 'version seed items') || plan.version !== 1 || !Number.isSafeInteger(plan.seed)
    || plan.seed < 0 || plan.seed > 0xffffffff || !Array.isArray(plan.items)
    || !plan.items.length || plan.items.length > 16) throw Error('Invalid QA plan')
  const keys = new Set(plan.items.map(item => key(validateItem(profile, item))))
  if (keys.size !== plan.items.length) throw Error('Duplicate workflow')
  return plan
}

export function validateResult(profile, result, expected) {
  if (!fields(result, 'plan outcomes') || !Array.isArray(result.outcomes)
    || result.outcomes.length !== validatePlan(profile, result.plan).items.length
    || result.outcomes.some((outcome, i) => outcome !== null &&
      !profile[result.plan.items[i].kind].failures.includes(outcome))
    || (expected && !isDeepStrictEqual(expected, result.plan))) throw Error('Invalid workflow evidence')
}

export function memory(profile, dir) {
  const history = []
  const files = readdirSync(dir).filter(name => /^[a-f0-9-]{36}\.json$/.test(name))
  for (const name of files) {
    const run = JSON.parse(readFileSync(join(dir, name)))
    if (!run.exploration || run.status === 'flaky') continue
    validateResult(profile, run.exploration)
    history.push(run.exploration)
  }
  return history
}

export function coverage(history) {
  const counts = new Map()
  for (const {plan} of history) for (const item of plan.items) {
    for (const token of features(item)) counts.set(token, (counts.get(token) ?? 0) + 1)
  }
  return counts
}

function features({ kind, variant, steps, value }) {
  return [kind, kind + '/' + variant, kind + '/' + Math.floor(Math.log2(value + 1)),
    ...steps.map((step, i) => [kind, steps[i-1] ?? 'start', step].join('/'))]
}

export function generate(profile, history = [], proposals = [], seed = randomInt(0x100000000)) {
  let state = seed
  function draw(n) {
    state = (Math.imul(1664525, state) + 1013904223) >>> 0
    return Math.floor(state / 0x100000000 * n)
  }
  const pick = list => list[draw(list.length)]
  const seen = new Set(history.flatMap(h => h.plan.items.map(key)))
  const regressions = new Map()
  for (const {plan, outcomes} of history) outcomes.forEach((failure, i) => {
    if (failure) regressions.set(failure, plan.items[i])
  })
  const items = []
  const counts = coverage(history)
  function add(item) {
    if (items.some(other => key(other) === key(item))) return
    items.push(item)
    for (const token of features(item)) counts.set(token, (counts.get(token) ?? 0) + 1)
  }
  for (const item of [...regressions.values()].slice(0, 6)) add(item)
  for (const item of proposals.slice(0, 2)) if (!seen.has(key(validateItem(profile, item)))) add(item)
  for (const [kind, spec] of Object.entries(profile)) {
    for (let i = 0; i < 4; i++) {
      let best, score = -1
      for (let j = 0; j < 48; j++) {
        const value = draw(2) ? spec.min + draw(spec.max - spec.min + 1) : pick(spec.edges)
        const steps = Array.from({length: 1 + draw(4)}, () => pick(spec.steps))
        const item = {kind, variant: pick(spec.variants), value, steps}
        if (seen.has(key(item)) || items.some(other => key(item) === key(other))) continue
        const tokens = features(item)
        const rank = tokens.reduce((sum, s) => sum + 1 / (1 + (counts.get(s) ?? 0)), 0) / tokens.length
        if (rank > score) { score = rank; best = item }
      }
      if (best && items.length < 16) add(best)
    }
  }
  return validatePlan(profile, {version: 1, seed, items})
}

export function execute(root, binary, repo, plan, base) {
  const args = ['--root', root, 'qa', repo, '--json', '--plan-json', JSON.stringify(plan)]
  if (base) args.push('--base', base)
  return JSON.parse(execFileSync(binary, args, { encoding: 'utf8', timeout: 720000 }))
}
