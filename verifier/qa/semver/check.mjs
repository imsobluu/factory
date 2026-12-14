import { spawnSync } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { validatePlan } from '../engine.mjs'

const profile = JSON.parse(readFileSync(new URL('./profile.json', import.meta.url)))
const plan = validatePlan(profile, JSON.parse(process.env.FACTORY_QA_PLAN))
const outcomes = plan.items.map(({value, steps, variant}) => {
  const expected = [value, 1, 2]
  for (const step of steps) {
    const input = (variant === 'prefix' ? 'v' : '') + expected.join('.')
    const index = ['major', 'minor', 'patch'].indexOf(step)
    expected[index]++
    expected.fill(0, index + 1)
    const result = spawnSync(process.execPath, ['bin/semver.js', input, '-i', step], {
      cwd:process.env.FACTORY_REPO_DIR, encoding:'utf8', env:{}, timeout:5000, maxBuffer:4096,
    })
    if (result.status !== 0) throw Error('CLI unavailable')
    if (result.stdout.trim() !== expected.join('.')) return 'wrong-version'
  }
  return null
})
writeFileSync(join(process.env.FACTORY_EVIDENCE_DIR,'qa.json'), JSON.stringify({exploration:{plan,outcomes}}), {flag:'wx'})
if (outcomes.some(Boolean)) {
  writeFileSync(process.env.FACTORY_SYMPTOM_FILE,'Version increment produced an unexpected version')
  process.exitCode = 1
}
