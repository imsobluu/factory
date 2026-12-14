import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, copyFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { desktopArtifact } from '../../guest.mjs'
import { hash, unpack } from '../../native.mjs'

const [repo, config, output] = process.argv.slice(2)
const tree = execFileSync('git', ['-C', repo, 'rev-parse', 'HEAD^{tree}'], {encoding:'utf8'}).trim()
const { devices } = JSON.parse(readFileSync(config))
const source = await desktopArtifact(repo, tree)
const entries = unpack(source, devices.approved)
const target = resolve(output)
mkdirSync(target, {recursive:true, mode:0o700})
const root = mkdtempSync(join(dirname(target), 'build-'))
try {
  for (const [name, content] of entries) {
    const path = join(root, name)
    mkdirSync(dirname(path), {recursive:true})
    writeFileSync(path, Buffer.from(content,'base64'), {flag:'wx'})
  }
  const hook = join(root, 'desktop/src/device_ui.rs')
  const before = readFileSync(hook,'utf8')
  const after = before.replace('window.eval(include_str!("device_ui.js"))',
    'window.eval(format!("window.factoryWorkflow=JSON.parse({});{}", serde_json::to_string(&std::env::var("FACTORY_UI_ITEM").unwrap_or_default()).unwrap_or_default(), include_str!("device_ui.js")))')
  if (before === after) throw Error('Unknown Relay desktop test hook')
  writeFileSync(hook, after)
  copyFileSync(new URL('./desktop-driver.js',import.meta.url),join(root,'desktop/src/device_ui.js'))
  const cache = join(dirname(target),'build-cache')
  execFileSync('cargo',['build','--offline','--locked','--bin','relay','--features','device-ui','--target-dir',cache],
    {cwd:join(root,'desktop'),stdio:'inherit',env:{PATH:process.env.PATH, HOME:process.env.HOME, CARGO_BUILD_JOBS:'4'}})
  const binary = join(target,'relay-ui')
  copyFileSync(join(cache,'debug/relay'),binary)
  writeFileSync(binary + '.json',JSON.stringify({tree,source:hash(source),binary:hash(readFileSync(binary))}))
} finally { rmSync(root,{recursive:true,force:true}) }
