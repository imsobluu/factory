import { workflows } from './workflows.mjs'
import { properties } from './relay-profile.mjs'
import { approvedCli } from './rust.mjs'
import { spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { cases, seed, version } from './catalog.mjs'

const env = process.env
const root = await mkdtemp(join(tmpdir(), 'relay-qa-'))
const results = {}
const cli = approvedCli(env.FACTORY_REPO_DIR, join(import.meta.dirname, '..'))
let actions = 0
async function child(program, args, input = '', allowed = [0, 1]) {
  if (++actions > (env.FACTORY_QA_PLAN ? 100 : 24)) throw Error('action budget')
  const proc = spawn(program, args, {
    cwd: env.FACTORY_REPO_DIR, env: { HOME: root, TMPDIR: root, PATH: env.PATH },
    timeout: 10000, killSignal: 'SIGKILL', stdio: ['pipe', 'ignore', 'pipe']
  })
  let diagnostic = ''
  proc.stderr.setEncoding('utf8').on('data', text => {
    diagnostic += text
    if (diagnostic.length > 4096) proc.kill('SIGKILL')
  })
  proc.stdin.on('error', error => { if (error.code !== 'EPIPE') proc.kill('SIGKILL') })
  const closed = once(proc, 'close')
  proc.stdin.end(input)
  const [code, signal] = await closed
  if (signal || !allowed.includes(code)) throw Error('interrupted')
  return { code, tooLong: /File name too long|os error (?:36|63)\b/.test(diagnostic) }
}

async function saved(path) {
  try { return await readFile(path) } catch (error) {
    if (error.code !== 'ENOENT') throw error
    return null
  }
}

async function transfer(size, name, mode) {
  const data = Buffer.from(Array.from({ length: size }, (_, i) => (seed + i * 31) & 255))
  const digest = createHash('sha256').update(data).digest('hex')
  const dest = join(root, name)
  const token = '/' + randomBytes(32).toString('hex')
  let interrupted = false
  let resumed = false
  const server = createServer((req, res) => {
    if (req.url !== token) return res.writeHead(404).end()
    const headers = { 'Content-Length': size, 'X-Relay-Sha256': digest }
    if (req.method === 'HEAD') return res.writeHead(200, headers).end()
    if (mode === 'resume') {
      if (!interrupted) {
        interrupted = true
        res.writeHead(200, headers)
        res.write(data.subarray(0, 8193))
        setTimeout(() => res.destroy(), 250)
        return
      }
      const start = Number(/^bytes=(\d+)-$/.exec(req.headers.range)?.[1])
      if (!(start > 0 && start <= 8193)) return res.writeHead(416).end()
      resumed = true
      return res.writeHead(206, { ...headers, 'Content-Length': size - start,
        'Content-Range': 'bytes ' + start + '-' + (size - 1) + '/' + size }).end(data.subarray(start))
    }
    const payload = Buffer.from(data)
    if (mode === 'integrity') payload[0] ^= 1
    res.writeHead(200, headers).end(payload)
  })
  try {
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const receive = () => child(cli.path, ['receive', dest], 'http://127.0.0.1:' + server.address().port + token + '\n')
    if (mode === 'overwrite') await writeFile(dest, 'sentinel')
    if (mode === 'filename') {
      await writeFile(dest, '', { flag: 'wx' })
      await rm(dest)
    }
    if (mode === 'resume' && (!(await receive()).code || !interrupted || await saved(dest))) return false
    const { code, tooLong } = await receive()
    const file = await saved(dest)
    if (mode === 'overwrite') return code === 1 && file?.toString() === 'sentinel'
    if (mode === 'integrity') return code === 1 && !file
    if (mode === 'filename') {
      if ((code && (!tooLong || file)) || (!code && !file?.equals(data))) throw Error('unclassified filename failure')
      return !code
    }
    return code === 0 && Boolean(file?.equals(data)) && (mode !== 'resume' || resumed)
  } finally {
    server.close()
    server.closeAllConnections()
  }
}

try {
  if (!await transfer(17, 'control.bin')) throw Error('unavailable positive control')
  const sizes = [0, 1, 65535, 65536, 65537]
  const boundaries = []
  for (const size of sizes) boundaries.push(await transfer(size, size + '.bin'))
  results.boundary = boundaries.every(Boolean)
  for (const mode of ['resume', 'integrity', 'overwrite']) results[mode] = await transfer(65537, mode + '.bin', mode)
  const fits = length => transfer(17, 'a'.repeat(length - 4) + '.bin', 'filename')
  let low = 11
  let high = 200
  results.filename = await fits(high)
  while (!results.filename && high - low > 1) {
    const mid = Math.floor((high + low) / 2)
    if (await fits(mid)) low = mid
    else high = mid
  }
  const firstRejected = results.filename ? null : high
  const history = await child(process.execPath, ['--input-type=module', '-e', `
    import { readHistory } from './desktop/ui/storage.js'
    const entry = { name: 'example.bin', size: 17, date: 123 }
    const valid = Array.from({ length: 21 }, (_, i) => ({ ...entry, name: String(i) }))
    valid[1].incoming = true
    valid[2].incoming = false
    const rows = [{ ...entry, incoming: 'false' }, ...valid]
    Object.defineProperty(globalThis, 'localStorage', {value:{getItem:()=>JSON.stringify(rows)}})
    const saved = readHistory('relay.history.v1')
    if (!saved.some(item => item.name === '0')) process.exit(3)
    if (saved.some(item => item.incoming === 'false')) process.exitCode = 42
    else if (saved.length !== 20 || saved[19].name !== '19') process.exit(3)
  `], '', [0, 42])
  results.direction = history.code === 0
  const exploration = env.FACTORY_QA_PLAN ? await workflows(env.FACTORY_QA_PLAN, root, cli.path, child, saved) : undefined
  const failures = Object.keys(cases).filter(id => !results[id]).map(id => cases[id].title)
  for (const failure of new Set(exploration?.outcomes)) if (failure) failures.push(properties[failure][0])
  await writeFile(join(env.FACTORY_EVIDENCE_DIR, 'qa.json'), JSON.stringify({ version, seed, actions, firstRejected, results, rust: cli.build, exploration }), { flag: 'wx' })
  if (failures.length) {
    await writeFile(env.FACTORY_SYMPTOM_FILE, failures.join('\n'))
    process.exitCode = 1
  }
} catch {
  process.exitCode = 3
} finally {
  await rm(root, { recursive: true, force: true })
}
