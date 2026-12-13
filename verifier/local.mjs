import { createServer } from 'node:http'
import { createPrivateKey, createPublicKey } from 'node:crypto'
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { consumeAttempt, handler } from './relay.mjs'
import { deviceProfile } from './pair.mjs'
import { checkBaseline, desktopArtifact, dockerProfile, relayArtifact } from './guest.mjs'

export function localAuthorization(root, repo) {
  async function current(hash, challenge) {
    if (typeof challenge.nonce !== 'string' || !/^[0-9a-f-]{36}$/.test(challenge.nonce)) return false
    const file = join(root, 'approvals', challenge.nonce + '.json')
    const ticket = JSON.parse(await readFile(file, 'utf8'))
    return ticket.digest === hash && ticket.repo === repo && ticket.runId === challenge.plan.run_id
      && Number.isSafeInteger(ticket.expiresAt) && ticket.expiresAt > Date.now()
  }
  return {
    authorizeOnce: async (hash, challenge) => await current(hash, challenge)
      && consumeAttempt(join(root, 'consumed'), challenge.nonce, hash),
    current,
  }
}

async function serve(root) {
  if ((await stat(root)).mode & 0o077) throw Error('private verifier directory required')
  const config = JSON.parse(await readFile(join(root, 'config.json'), 'utf8'))
  const privateKey = createPrivateKey(await readFile(join(root, 'signing.pem')))
  const tests = new Map((await import(pathToFileURL(join(root, 'suite.mjs')))).tests)
  const suite = {
    version: config.suite, tests,
    resolveArtifact: relayArtifact(config.checkout, config.files, config.rust),
    profiles: new Map([[config.profile, dockerProfile(config)]]),
  }
  if (config.devices) {
    const evidence = join(root, 'devices')
    await mkdir(evidence, { mode: 0o700, recursive: true })
    const pair = deviceProfile(config.devices, tree => desktopArtifact(config.checkout, tree),
      (nonce, packet) => writeFile(join(evidence, nonce + '.json'), packet, { flag: 'wx', mode: 0o600 }))
    suite.profiles.set('pair', pair)
    tests.set('journey/native/ui/roundtrip/pair', pair.check)
  }
  const key = createPublicKey(privateKey).export({ format: 'jwk' })
  const publicKey = Buffer.from(key.x, 'base64url').toString('hex')
  const { authorizeOnce, current } = localAuthorization(root, config.repo)
  const server = createServer({ requestTimeout: 10000, headersTimeout: 5000 }, handler({
    authorizeOnce: async (hash, challenge) => await authorizeOnce(hash, challenge)
      && challenge.cases.length === tests.size && [...tests.keys()].every(id => challenge.cases.includes(id))
      && checkBaseline(config, challenge.plan, publicKey),
    current, suite, privateKey,
    stateDir: join(root, 'slots'), timeoutMs: 60000,
  }))
  server.maxConnections = 8
  server.listen(config.port, '127.0.0.1')
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  await serve(resolve(process.argv[2]))
}
