import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { lstatSync, readdirSync, readFileSync } from 'node:fs'
import { isIPv4 } from 'node:net'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

const hash = bytes => createHash('sha256').update(bytes).digest('hex')
const tail = ip => isIPv4(ip) && ip.startsWith('100.') && Number(ip.split('.')[1]) >>> 6 === 1
const privateIp = ip => isIPv4(ip) && /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(ip)

export function sourceDigest(root) {
  const entries = []
  function visit(path) {
    const file = join(root, path)
    const stat = lstatSync(file)
    if (stat.isDirectory()) {
      for (const name of readdirSync(file).sort()) visit(path + '/' + name)
    } else if (stat.isFile()) {
      entries.push([path, hash(readFileSync(file))])
    } else throw Error('Expected regular build inputs')
  }
  for (const path of ['Cargo.lock', 'Cargo.toml', 'build.rs', 'tauri.conf.json', 'icons', 'src', 'ui']) visit(path)
  return hash(JSON.stringify(entries))
}

export function configuration(local, peer, port, lan, digest) {
  if (!tail(local) || !tail(peer) || peer === local || (lan && lan !== local && !privateIp(lan))
    || !Number.isInteger(port) || port < 1024 || port > 65535 || !/^[0-9a-f]{64}$/.test(digest)) {
    throw Error('Invalid device pair, port or source digest')
  }
  return JSON.stringify([local + ':' + (lan ? port : 0), peer + ':' + (lan ? 0 : port), lan || null, digest])
}

export function receipt(output, code) {
  const lines = output.replaceAll('\r', '').split('\n')
  const passes = lines.filter(line => line.startsWith('RELAY_DEVICE_PASS '))
  if (code !== 0 || passes.length !== 1 || !/^RELAY_DEVICE_PASS [0-9a-f]{64}$/.test(passes[0])
    || !lines.includes('test lan::device::round_trip ... ok')) throw Error('Missing native round trip')
  return passes[0].slice('RELAY_DEVICE_PASS '.length)
}

export function compare(a, b) {
  if (a.platform !== 'darwin' || b.platform !== 'win32' || a.role !== 'listen' || b.role !== 'connect'
    || !['source', 'receipt'].every(key => /^[0-9a-f]{64}$/.test(a[key]) && a[key] === b[key])
    || ![a,b].every(item => /^[0-9a-f]{64}$/.test(item.binary)) || a.binary === b.binary) {
    throw Error('Inconsistent device evidence')
  }
  return { source: a.source, receipt: a.receipt, macOS: a.binary, windows: b.binary }
}

export async function run([root, binary, local, peer, port, lan], { signal, ready, binding } = {}) {
  if (!port) throw Error('Usage: node device.mjs <desktop> <native-test-binary> <local-tail-ip> <peer-tail-ip> <port> [listener-lan-ip]')
  const source = sourceDigest(root)
  const config = configuration(local, peer, Number(port), lan, binding ? hash(source + binding) : source)
  const executable = resolve(binary)
  const fingerprint = hash(readFileSync(executable))
  const child = spawn(executable, ['--exact', 'lan::device::round_trip', '--nocapture', '--format=pretty', '--color=never'], {
    cwd: root, signal, timeout: 135000, stdio: ['ignore', 'pipe', 'inherit'],
    env: { ...process.env, RELAY_DEVICE_TEST: config }
  })
  let output = ''
  child.stdout.setEncoding('utf8').on('data', data => {
    output += data
    if (output.length > 16384) child.kill()
    if (output.includes('RELAY_DEVICE_READY') && ready) {
      ready()
      ready = null
    }
  })
  const code = await new Promise((ok, fail) => child.once('error', fail).once('close', ok))
  if (sourceDigest(root) !== source || hash(readFileSync(executable)) !== fingerprint) throw Error('Build changed')
  return { platform: process.platform, role: lan ? 'listen' : 'connect', source, binary: fingerprint, receipt: receipt(output, code) }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [mode, ...args] = process.argv.slice(2)
  const result = mode === 'compare'
    ? compare(...args.map(path => JSON.parse(readFileSync(path, 'utf8'))))
    : await run([mode, ...args])
  console.log(JSON.stringify(result))
}
