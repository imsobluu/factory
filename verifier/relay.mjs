import { createHash } from 'node:crypto'
import { isDeepStrictEqual } from 'node:util'
import { mkdir, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { JourneyFailure, verify } from './controller.mjs'

const limit = 262144

async function readLimited(stream) {
  const chunks = []
  let total = 0
  for await (const chunk of stream) {
    total += chunk.length
    if (total > limit) throw Error('oversized verifier message')
    chunks.push(chunk)
  }
  return Buffer.concat(chunks).toString('utf8')
}

export function authorizeAttempt({ stateDir, lookup }) {
  return async (hash, challenge) => {
    const approval = await lookup(challenge.plan.run_id)
    if (!approval || !Number.isFinite(approval.expiresAt) || approval.expiresAt <= Date.now()
      || typeof approval.attemptId !== 'string' || !approval.attemptId
      || !isDeepStrictEqual(approval.plan, challenge.plan)
      || !isDeepStrictEqual(approval.cases, challenge.cases)
      || approval.suite !== challenge.suite) return false
    return consumeAttempt(stateDir, approval.attemptId, hash)
  }
}

export async function consumeAttempt(stateDir, attemptId, hash) {
  const key = createHash('sha256').update(attemptId).digest('hex')
  await mkdir(stateDir, { recursive: true, mode: 0o700 })
  try {
    await writeFile(join(stateDir, key + '.used'), hash, { flag: 'wx', mode: 0o600 })
    return true
  } catch (error) {
    if (error.code === 'EEXIST') return false
    throw error
  }
}

export function handler({ authorizeOnce, ...controller }) {
  return async (req, res) => {
    const fail = code => { res.writeHead(code).end() }
    if (req.method !== 'POST' || req.url !== '/verify') return fail(404)
    try {
      const raw = await readLimited(req)
      const hash = createHash('sha256').update(raw).digest('hex')
      if (await authorizeOnce(hash, JSON.parse(raw)) !== true) return fail(403)
      const { body, signature } = await verify(raw, controller)
      res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' })
      res.end(JSON.stringify({ body: body.toString('base64'), signature: signature.toString('base64') }))
    } catch (error) {
      fail(error instanceof JourneyFailure ? 422 : 503)
    }
  }
}

export async function requestProof({ port, challenge, evidenceDir, send = fetch }) {
  if (!Number.isInteger(port) || port < 1 || port > 65535 || !challenge || !evidenceDir) {
    throw Error('incomplete verification request')
  }
  const response = await send(`http://127.0.0.1:${port}/verify`, {
    method: 'POST', body: challenge, redirect: 'error', signal: AbortSignal.timeout(240000),
  })
  if (response.status === 422) throw new JourneyFailure('verification failed')
  if (response.status !== 200) throw Error('trusted verifier unavailable or evaluation blocked')
  const packet = JSON.parse(await readLimited(response.body))
  for (const [name, part] of [['attestation.json', packet.body], ['attestation.sig', packet.signature]]) {
    if (typeof part !== 'string') throw Error('invalid verifier response')
    await writeFile(join(evidenceDir, name), Buffer.from(part, 'base64'), { flag: 'wx', mode: 0o600 })
  }
}
