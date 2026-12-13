import { connect, createServer } from 'node:net'
import { once } from 'node:events'
import { readFile } from 'node:fs/promises'
import { setTimeout as pause } from 'node:timers/promises'
import { pathToFileURL } from 'node:url'
import { compare, configuration } from './device.mjs'
import { hash, prepare } from './native.mjs'

function channel(socket, signal) {
  const stop = () => socket.destroy()
  signal.addEventListener('abort', stop, { once: true })
  socket.once('close', () => signal.removeEventListener('abort', stop))
  socket.on('error', stop)
  socket.setTimeout(180000, stop)
  const chunks = socket.iterator({ destroyOnReturn: false })
  let pending = ''
  return {
    send(value) { socket.write(JSON.stringify(value) + '\n') },
    async read() {
      while (!pending.includes('\n')) {
        const chunk = await chunks.next()
        if (chunk.done) throw Error('Device disconnected')
        pending += chunk.value.toString('ascii')
        if (pending.length > 6000000) throw Error('Device message limit')
      }
      const end = pending.indexOf('\n')
      const value = JSON.parse(pending.slice(0, end))
      pending = pending.slice(end + 1)
      return value
    }
  }
}

export function evidence(mac, windows, binding) {
  for (const item of [mac, windows]) {
    if (!/^[0-9a-f]{64}$/.test(item.ui) || item.binding !== binding) throw Error('Missing UI evidence or stale run')
  }
  return { ...compare(mac, windows), binding, macUI: mac.ui, windowsUI: windows.ui }
}

export async function reserve(config, signal) {
  configuration(config.local, config.peer, config.port, config.lan, '0'.repeat(64))
  const server = createServer()
  const available = AbortSignal.any([signal, AbortSignal.timeout(30000)])
  try {
    server.listen({ host: config.local, port: config.broker, exclusive: true })
    await once(server, 'listening', { signal: available })
    for (;;) {
      const [socket] = await once(server, 'connection', { signal: available })
      if (socket.remoteAddress === config.peer) return socket
      socket.destroy()
    }
  } finally {
    server.close()
  }
}

export async function coordinate(config, socket, bytes, binding, signal) {
  const peer = channel(socket, signal)
  peer.send({ binding, data: bytes.toString('base64') })
  const local = await prepare(config, bytes, signal)
  try {
    if (await peer.read() !== local.source) throw Error('Different device inputs')
    const mac = await local.transfer(binding, () => peer.send('start'))
    const windows = await peer.read()
    const result = evidence(mac, windows, binding)
    peer.send('done')
    return result
  } finally {
    await local.cleanup()
  }
}

async function work(config) {
  configuration(config.local, config.peer, config.port, null, '0'.repeat(64))
  const abort = new AbortController()
  const signal = AbortSignal.any([abort.signal, AbortSignal.timeout(200000)])
  const socket = connect({ host: config.peer, port: config.broker, localAddress: config.local })
  socket.once('close', () => abort.abort())
  const peer = channel(socket, signal)
  try {
    await once(socket, 'connect', { signal })
    const { binding, data } = await peer.read()
    if (!/^[0-9a-f]{64}$/.test(binding)) throw Error('Invalid binding')
    const local = await prepare(config, Buffer.from(data, 'base64'), signal)
    let result
    try {
      peer.send(local.source)
      if (await peer.read() !== 'start') throw Error('Pair not ready')
      result = await local.transfer(binding)
    } finally {
      await local.cleanup()
    }
    peer.send(result)
    if (await peer.read() !== 'done') throw Error('Missing acknowledgement')
  } finally {
    socket.destroy()
  }
}

export function deviceProfile(config, resolve, record) {
  const image = hash(JSON.stringify(config.approved))
  const active = new Map()
  return {
    image, slot: 'relay-native-pair', timeoutMs: 180000,
    async provision({ nonce, artifact, signal }) {
      const bytes = await resolve(artifact.tree)
      if (!config.approved.includes(hash(bytes))) throw Error('Desktop source requires approval')
      const socket = await reserve(config, signal)
      const binding = hash(JSON.stringify([nonce, artifact.tree, hash(bytes)]))
      const guest = { socket, bytes, binding, nonce, tree: artifact.tree, artifact: artifact.sha256 }
      active.set(nonce, guest)
      return guest
    },
    async inspect({ guest }) {
      const { nonce, tree, artifact } = guest
      return { nonce, tree, artifact, image, ready: active.get(nonce) === guest }
    },
    async seed() {},
    async check({ guest, signal }) {
      const result = await coordinate(config, guest.socket, guest.bytes, guest.binding, signal)
      const packet = JSON.stringify({ tree: guest.tree, linux: guest.artifact, desktop: hash(guest.bytes), ...result })
      await record(guest.nonce, packet)
      guest.digest = hash(packet)
      return true
    },
    evidence(guest) {
      if (!guest.digest) throw Error('Device evidence missing')
      return guest.digest
    },
    async destroy({ nonce }) {
      active.get(nonce)?.socket.destroy()
      active.delete(nonce)
      return true
    }
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const config = JSON.parse(await readFile(process.argv[2], 'utf8'))
  if (process.argv[3]) {
    const local = await prepare(config, await readFile(process.argv[3]), AbortSignal.timeout(900000))
    await local.cleanup()
    console.log('Native UI ready', local.source)
  } else {
    if (process.platform !== 'win32' || config.lan) throw Error('Windows connector required')
    for (;;) {
      try {
        await work(config)
      } catch (error) {
        if (!['ECONNREFUSED','ETIMEDOUT','ENETUNREACH','EADDRNOTAVAIL'].includes(error.code)) console.error(error.message)
      }
      await pause(5000)
    }
  }
}
