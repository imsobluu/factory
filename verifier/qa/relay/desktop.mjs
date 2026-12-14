import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { lstatSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { validatePlan } from '../engine.mjs'

const profile = JSON.parse(readFileSync(new URL('./desktop-profile.json', import.meta.url)))
const plan = validatePlan(profile, JSON.parse(process.env.FACTORY_QA_PLAN))
const hash = bytes => createHash('sha256').update(bytes).digest('hex')
const binary = join(import.meta.dirname, '..', 'relay-ui')
const approved = JSON.parse(readFileSync(binary + '.json'))
const paths = []
function visit(path) {
  const file = join(process.env.FACTORY_REPO_DIR, path)
  const stat = lstatSync(file)
  if (stat.isDirectory()) {
    for (const name of readdirSync(file)) visit(path + '/' + name)
  } else if (!stat.isFile()) throw Error('Unexpected desktop input')
  else if (path !== 'desktop/package-mac.sh') paths.push(path)
}
visit('desktop')
const inputs = paths.sort().map(path => [path,readFileSync(join(process.env.FACTORY_REPO_DIR,path),'base64')])
if (hash(JSON.stringify(inputs)) !== approved.source || !lstatSync(binary).isFile()
  || hash(readFileSync(binary)) !== approved.binary) throw Error('Stale desktop build')
const outcomes = plan.items.map(item => {
  const root = mkdtempSync(join(tmpdir(),'desktop-'))
  try {
    const result = spawnSync(binary, [], {cwd:root, encoding:'utf8', timeout:20000, killSignal:'SIGKILL',
      env:{HOME:root, TMPDIR:root, RELAY_UI_ROOT:root, FACTORY_UI_ITEM:JSON.stringify(item)}})
    if (result.status === 0 && result.stdout.trim() === 'RELAY_UI_PASS') return null
    if (result.status === 1 && result.stderr.split('\n').includes('RELAY_UI_FAIL interaction')) return 'interaction'
    throw Error('Desktop unavailable ' + result.status + ' ' + result.signal + ' ' + result.stderr?.slice(-500))
  } finally { rmSync(root,{recursive:true,force:true}) }
})
writeFileSync(join(process.env.FACTORY_EVIDENCE_DIR,'qa.json'),JSON.stringify({exploration:{plan,outcomes}}),{flag:'wx'})
if (outcomes.some(Boolean)) {
  writeFileSync(process.env.FACTORY_SYMPTOM_FILE,'Desktop interaction failed')
  process.exitCode = 1
}
