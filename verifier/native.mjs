import { createHash } from 'node:crypto'
import { spawn } from 'node:child_process'
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { join, dirname } from 'node:path'
import { run, sourceDigest } from './device.mjs'

export const hash = bytes => createHash('sha256').update(bytes).digest('hex')

export function unpack(bytes, approved) {
  if (!approved.includes(hash(bytes))) throw Error('Desktop source requires approval')
  const entries = JSON.parse(bytes)
  const seen = new Set()
  for (const [name] of entries) {
    const key = name.toLowerCase()
    if (!/^desktop\/(?:[a-zA-Z0-9_-]+\/)*[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)*$/.test(name)
      || seen.has(key)) throw Error('Invalid desktop manifest')
    seen.add(key)
  }
  return entries
}

function execute(program, args, options) {
  return new Promise((resolve, reject) => {
    const child = spawn(program, args, { ...options, windowsHide: true, stdio: ['ignore','pipe','inherit'] })
    let output = ''
    child.stdout.setEncoding('utf8').on('data', chunk => {
      output += chunk
      if (output.length > 8388608) child.kill()
    })
    child.once('error', reject)
    child.once('close', code => code === 0 ? resolve(output) : reject(Error('Native command failed')))
  })
}

export async function prepare(config, bytes, signal) {
  const files = unpack(bytes, config.approved)
  await mkdir(config.work, { recursive: true, mode: 0o700 })
  const dir = await mkdtemp(join(config.work, 'job-'))
  const cleanup = () => rm(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 300 })
  try {
    for (const [name, data] of files) {
      const file = join(dir, name)
      await mkdir(dirname(file), { recursive: true })
      await writeFile(file, Buffer.from(data, 'base64'), { flag: 'wx' })
    }
    const root = join(dir, 'desktop')
    const source = sourceDigest(root)
    const env = { ...process.env, CARGO_TARGET_DIR: config.target, CARGO_NET_OFFLINE: 'true', RELAY_UI_ROOT: dir }
    const opts = { cwd: root, env, signal }
    async function build(action, ...args) {
      const report = await execute('cargo', [action, ...args, '--bin','relay','--locked','--offline','--message-format=json'], opts)
      const artifacts = report.trim().split('\n').map(line => JSON.parse(line))
        .filter(row => row.reason === 'compiler-artifact' && row.target.name === 'relay' && row.executable)
      if (artifacts.length !== 1) throw Error('Missing native artifact')
      return artifacts[0].executable
    }
    const binary = await build('test', '--no-run')
    const ui = await build('build', '--features', 'device-ui')
    const uiHash = hash(await readFile(ui))
    const result = await execute(ui, [], { ...opts, timeout: 30000 })
    if (!result.split(/\r?\n/).includes('RELAY_UI_PASS') || hash(await readFile(ui)) !== uiHash
      || sourceDigest(root) !== source) throw Error('Desktop UI failed')
    return {
      source, cleanup,
      async transfer(binding, ready) {
        const proof = await run([root, binary, config.local, config.peer, config.port, config.lan], { signal, ready, binding })
        if (proof.source !== source) throw Error('Desktop inputs changed')
        return { ...proof, ui: uiHash, binding }
      }
    }
  } catch (error) {
    await cleanup()
    throw error
  }
}
