import { createHash, sign } from 'node:crypto'
import { mkdir, open, unlink } from 'node:fs/promises'
import { join } from 'node:path'

const digest = bytes => createHash('sha256').update(bytes).digest('hex')
const identifier = /^[a-zA-Z0-9._-]{1,64}$/
const sha = /^[a-f0-9]{64}$/
const gitId = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/

export class JourneyFailure extends Error {}

function validate(challenge, suite) {
  const { plan, cases, nonce } = challenge
  if (plan.version !== 1 || !gitId.test(plan.tree) || !gitId.test(plan.base)
    || !sha.test(plan.policy_digest) || typeof nonce !== 'string' || !identifier.test(nonce)
    || typeof plan.run_id !== 'string' || !identifier.test(plan.run_id) || suite.version !== challenge.suite
    || !Array.isArray(cases) || cases.length === 0 || cases.length > 256
    || new Set(cases).size !== cases.length) throw Error('invalid verification challenge')
  const required = plan.required.filter(id => id.startsWith('journey/'))
  if (required.length !== cases.length || !cases.every(id => required.includes(id))) throw Error('incomplete coverage')
  for (const id of cases) {
    const [kind, flow, entry, variant, profile, ...rest] = id.split('/')
    if (kind !== 'journey' || rest.length || ![flow,entry,variant,profile].every(v => v && identifier.test(v))
      || !suite.tests.has(id) || !suite.profiles.has(profile)) throw Error('unregistered journey or environment')
  }
}

async function runCase({ id, suite, artifact, stateDir, nonce, timeoutMs }) {
  const profile = suite.profiles.get(id.split('/').at(-1))
  const { slot, image } = profile
  timeoutMs = profile.timeoutMs ?? timeoutMs
  if (typeof slot !== 'string' || !identifier.test(slot) || !sha.test(image)) throw Error('invalid environment profile')
  const lock = join(stateDir, digest(slot) + '.lock')
  const lease = await open(lock, 'wx', 0o600)
  try {
    await lease.writeFile(JSON.stringify({ slot, id, nonce }))
    await lease.sync()
  } finally {
    await lease.close()
  }
  const signal = AbortSignal.timeout(timeoutMs)
  let timedOut = false
  let timer
  const work = async () => {
    const guest = await profile.provision({ nonce, artifact, signal })
    const verify = async () => {
      const meta = await profile.inspect({ guest, signal })
      if (meta.nonce !== nonce || meta.image !== image || meta.tree !== artifact.tree
        || meta.artifact !== artifact.sha256 || meta.ready !== true) throw Error('instance identity mismatch')
    }
    await verify()
    await profile.seed({ guest, signal })
    const outcome = await suite.tests.get(id)({ guest, signal })
    if (outcome !== true) throw new JourneyFailure('journey did not pass')
    await verify()
    return profile.evidence?.(guest)
  }
  try {
    return await Promise.race([work(), new Promise((_, reject) => {
      signal.addEventListener('abort', () => {
        timedOut = true
        reject(Error('verification timed out'))
      }, { once: true })
    })])
  } finally {
    const reset = await Promise.race([profile.destroy({ nonce }), new Promise(resolve => {
      timer = setTimeout(() => resolve(false), timeoutMs)
    })]).finally(() => clearTimeout(timer))
    if (timedOut || reset !== true) throw Error('slot quarantined pending cleanup')
    await unlink(lock)
  }
}

export async function verify(raw, { suite, privateKey, stateDir, current, timeoutMs = 120000 }) {
  if (Buffer.byteLength(raw) > 262144 || privateKey.asymmetricKeyType !== 'ed25519') throw Error('invalid verifier input')
  const challenge = JSON.parse(raw)
  validate(challenge, suite)
  const { plan, cases, nonce } = challenge
  const artifact = await suite.resolveArtifact(plan.tree)
  if (artifact.tree !== plan.tree || !sha.test(artifact.sha256)) throw Error('wrong artifact')
  await mkdir(stateDir, { recursive: true, mode: 0o700 })
  let artifactDigest = artifact.sha256
  for (const id of cases) {
    const evidence = await runCase({ id, suite, artifact, stateDir, nonce, timeoutMs })
    if (evidence !== undefined) {
      if (!sha.test(evidence)) throw Error('Invalid device evidence')
      artifactDigest = digest(artifactDigest + evidence)
    }
  }
  if (current && await current(digest(raw), challenge) !== true) throw Error('approval revoked')
  const body = Buffer.from(JSON.stringify({
    challenge_sha256: digest(raw), artifact_sha256: artifactDigest, tree: plan.tree, passed: cases,
  }))
  return { body, signature: sign(null, body, privateKey) }
}
