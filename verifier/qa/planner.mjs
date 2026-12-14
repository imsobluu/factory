import { execFileSync, spawnSync } from 'node:child_process'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { coverage, validateItem } from './engine.mjs'

export function context(profile, checkout) {
  return Object.fromEntries(Object.entries(profile).map(([kind, spec]) => {
    if (!spec.path) return [kind, {numbers: [], operations: []}]
    const text = execFileSync('git', ['-C', checkout, 'show', 'HEAD:' + spec.path],
      {encoding:'utf8', timeout:5000, maxBuffer:524288})
    const numbers = [...new Set([...text.matchAll(/\b\d[\d_]*\b/g)].map(m => Number(m[0].replaceAll('_',''))))]
      .filter(n => n >= 0 && n <= 1048576).slice(0, 32)
    const operations = (spec.signals ?? []).filter(name => text.includes(name))
    return [kind, {numbers, operations}]
  }))
}

export function prompt(profile, history, source) {
  const counts = coverage(history)
  const capabilities = Object.fromEntries(Object.entries(profile).map(([kind, spec]) => {
    const {description, min, max, steps, variants} = spec
    return [kind, {description, min, max, steps, variants}]
  }))
  return [
    'Design one new QA workflow. No tools, commands, files or prose. Return only JSON.',
    'Use exactly { "kind": string, "variant": string, "value": integer, "steps": string[] }.',
    'Pick one capability, its variant, an in-range value and 1 to 4 ordered steps from its own list. Prefer unusual combinations with low coverage.',
    JSON.stringify(capabilities),
    'Recent coverage: ' + JSON.stringify([...counts].sort((a,b) => a[1]-b[1]).slice(0,40)),
    source ? 'Infer edge cases from these source constants and operations: ' + JSON.stringify(source)
      : 'Think as a user testing behavior without access to the implementation.'
  ].join('\n')
}

function request(provider, input) {
  const codex = provider === 'codex'
  const credential = codex ? '.codex/auth.json' : '.gemini/antigravity-cli/antigravity-oauth-token'
  const args = ['--die-with-parent','--unshare-pid','--unshare-ipc','--new-session',
    '--ro-bind','/usr','/usr','--symlink','usr/lib','/lib','--symlink','usr/bin','/bin',
    '--ro-bind-try','/lib64','/lib64','--dev','/dev','--proc','/proc','--tmpfs','/tmp',
    '--dir','/work','--chdir','/work','--tmpfs','/home','--dir','/home/qa',
    '--ro-bind',join(homedir(),credential),'/home/qa/' + credential]
  for (const path of ['/etc/ssl','/etc/resolv.conf','/etc/hosts','/etc/nsswitch.conf','/etc/passwd','/etc/group']) {
    args.push('--ro-bind',path,path)
  }
  args.push('--setenv','HOME','/home/qa')
  if (codex) args.push('/usr/bin/codex','exec','--ephemeral','--ignore-user-config',
    '--disable','shell_tool','--disable','shell_snapshot','--sandbox','read-only','--skip-git-repo-check',
    '-c','model_reasoning_effort="low"','-')
  else args.push('--ro-bind',join(homedir(),'.local/bin/agy'),'/agy','/agy','--mode','plan',
    '--disable-slash-commands','--output-format','json','--print-timeout','50s','-p',input)
  const result = spawnSync('/usr/bin/bwrap', args, {encoding:'utf8', timeout:60000, killSignal:'SIGKILL',
    input: codex ? input : '', maxBuffer:262144, env: {PATH:'/usr/bin:/bin', LANG:'C.UTF-8',
      AGY_CLI_FORCE_FILE_TOKEN_STORAGE:'1', AGY_CLI_DISABLE_AUTO_UPDATE:'true'}})
  if (result.status !== 0) throw Error(result.error?.code === 'ETIMEDOUT' ? 'timeout' : 'unavailable')
  const output = codex ? result.stdout : JSON.parse(result.stdout).response
  if (typeof output !== 'string' || output.length > 2048) throw Error('invalid')
  return JSON.parse(output.trim().replace(/^\x60{3}(?:json)?\s*|\s*\x60{3}$/g, ''))
}

export function propose(profile, history, checkout, ask = request) {
  const proposals = []
  const planning = {}
  for (const provider of ['codex','agy']) {
    try {
      const source = provider === 'agy' ? context(profile, checkout) : undefined
      const item = validateItem(profile, ask(provider, prompt(profile, history, source)))
      proposals.push(item)
      planning[provider] = item
    } catch (error) {
      planning[provider] = ['timeout','unavailable'].includes(error.message) ? error.message : 'invalid'
    }
  }
  return {proposals, planning}
}
