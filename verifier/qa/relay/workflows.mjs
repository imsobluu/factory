import { createHash, randomBytes } from 'node:crypto'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { mkdir, rm, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { profile } from './relay-profile.mjs'
import { validatePlan } from '../engine.mjs'

async function receive(item, dir, cli, child, saved) {
  const names = {ascii:'sample', spaces:'two words', unicode:'こんにちは🌳', long:'é'.repeat(112)}
  const dest = join(dir, names[item.variant] + '.bin')
  await writeFile(dest, '', {flag:'wx'})
  await rm(dest)
  const data = Buffer.alloc(item.value)
  for (let i = 0; i < data.length; i++) data[i] = (i * 31 + item.value) & 255
  const checksum = createHash('sha256').update(data).digest('hex')
  const token = '/' + randomBytes(32).toString('hex')
  let step, injected
  const server = createServer((req, res) => {
    if (req.url !== token) return res.writeHead(404).end()
    if (step === 'offline') {
      injected = true
      return res.writeHead(503).end()
    }
    const headers = {'Content-Length': data.length, 'X-Relay-Sha256': checksum}
    if (req.method === 'HEAD') return res.writeHead(200, headers).end()
    const start = req.headers.range ? Number(/^bytes=(\d+)-$/.exec(req.headers.range)?.[1]) : 0
    if (!Number.isInteger(start) || start >= data.length) return res.writeHead(416).end()
    if (start) headers['Content-Range'] = 'bytes ' + start + '-' + (data.length - 1) + '/' + data.length
    const block = Buffer.from(data.subarray(start))
    headers['Content-Length'] = block.length
    res.writeHead(start ? 206 : 200, headers)
    injected = true
    if (step === 'interrupt') {
      res.write(block.subarray(0, Math.floor(block.length / 2)))
      setTimeout(() => res.destroy(), 100)
    } else {
      if (step === 'corrupt') block[block.length - 1] ^= 1
      res.end(block)
    }
  })
  try {
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    for (step of [...item.steps, 'finish']) {
      injected = false
      if (step === 'occupied') await writeFile(dest, 'original', {flag:'wx'})
      const link = 'http://127.0.0.1:' + server.address().port + token + '\n'
      const {code} = await child(cli, ['receive', dest], link)
      const bytes = await saved(dest)
      if (step === 'finish') return code || !bytes?.equals(data) ? 'recovery' : null
      if (step === 'occupied') {
        if (!code || bytes?.toString() !== 'original') return 'preservation'
        await rm(dest)
      } else {
        if (!injected) throw Error('Unobserved test condition')
        if (!code || bytes) return 'premature'
      }
    }
  } finally {
    server.close()
    server.closeAllConnections()
  }
}

export async function workflows(raw, root, cli, child, saved) {
  const plan = validatePlan(profile, JSON.parse(raw))
  const outcomes = []
  for (const [index, item] of plan.items.entries()) {
    const dir = join(root, String(index))
    await mkdir(dir)
    if (item.kind === 'receive') outcomes.push(await receive(item, dir, cli, child, saved))
    else {
      const script = `
        import * as storage from './desktop/ui/storage.js'
        import { exercise } from ${JSON.stringify(new URL('./history.mjs', import.meta.url).href)}
        const failure = exercise(storage, JSON.parse(process.argv[1]))
        process.exitCode = failure === null ? 0 : failure === 'filter' ? 41 : 42
      `
      const {code} = await child(process.execPath, ['--input-type=module','-e',script, JSON.stringify(item)], '', [0,41,42])
      outcomes.push(code === 0 ? null : code === 41 ? 'filter' : 'persistence')
    }
  }
  return {plan, outcomes}
}
