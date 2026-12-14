import { execFile } from 'node:child_process'
import { createHash, randomUUID } from 'node:crypto'

const digest = bytes => createHash('sha256').update(bytes).digest('hex')

const core = 'desktop/src/core'
const manifests = ['desktop/Cargo.lock', 'desktop/Cargo.toml']

function coreDigest(entries) {
  const inputs = entries.filter(([name]) => manifests.includes(name) || name.startsWith(core + '/'))
  if (!manifests.concat(core + '/Cargo.toml', core + '/cli.rs', core + '/transfer.rs', core + '/lib.rs')
    .every(path => inputs.some(([name]) => name === path))) throw Error('Missing Relay build inputs')
  return digest(JSON.stringify(inputs))
}

function execute(program, args, input, signal) {
  return new Promise((resolve, reject) => {
    const child = execFile(program, args, {
      encoding: 'buffer', timeout: 20000, maxBuffer: 4 * 1024 * 1024, signal,
      env: { PATH: process.env.PATH, HOME: process.env.HOME, GIT_NO_REPLACE_OBJECTS: '1', GIT_NO_LAZY_FETCH: '1' },
    }, (error, stdout) => error ? reject(Error('guest operation failed')) : resolve(stdout))
    child.stdin.on('error', reject)
    child.stdin.end(input)
  })
}

export async function checkBaseline({ checkout, branch, suite }, plan, publicKey) {
  if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(plan.base)) return false
  const git = (...args) => execute('git', ['-C', checkout, ...args])
  await git('merge-base', '--is-ancestor', plan.base, 'refs/heads/' + branch)
  const raw = await git('cat-file', 'blob', plan.base + ':.factory-policy.json')
  const policy = JSON.parse(raw)
  return digest(raw) === plan.policy_digest && policy.suite === suite
    && (policy.verifier_ed25519 ?? policy.verifier_key) === publicKey
}

export async function desktopArtifact(repo, tree) {
  if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(tree)) throw Error('Invalid desktop tree')
  const paths = await execute('git', ['-C', repo, 'ls-tree', '-rz', '--name-only', tree, '--', 'desktop/'])
  const files = paths.toString().split('\0').filter(path => path && path !== 'desktop/package-mac.sh')
  return (await gitArtifact(repo, files)(tree)).bytes
}

export function relayArtifact(repo, files, rust) {
  if (!rust) return gitArtifact(repo, files)
  return async tree => {
    if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(tree)) throw Error('Invalid Relay tree')
    const paths = await execute('git', ['-C', repo, 'ls-tree', '-rz', '--name-only', tree, '--', 'desktop/src/core/'])
    const inputs = paths.toString().split('\0').filter(Boolean)
    const artifact = await gitArtifact(repo, [...files, 'desktop/Cargo.lock', 'desktop/Cargo.toml', ...inputs])(tree)
    if (coreDigest(JSON.parse(artifact.bytes)) !== rust.source) throw Error('Unapproved Relay source')
    return artifact
  }
}

export function gitArtifact(repo, files) {
  const paths = [...new Set(files)].sort()
  if (!paths.length || paths.some(path => !/^[a-zA-Z0-9._/-]+$/.test(path)
    || path.split('/').some(part => !part || part === '.' || part === '..' || part === '.git'))) {
    throw Error('invalid artifact manifest')
  }
  return async tree => {
    if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(tree)) throw Error('invalid tree')
    const git = (...args) => execute('git', ['-C', repo, '--literal-pathspecs', ...args])
    if ((await git('cat-file', '-t', tree)).toString().trim() !== 'tree') throw Error('expected a tree')
    const entries = []
    for (const path of paths) {
      const row = (await git('ls-tree', '-z', tree, '--', path)).toString()
      const [mode, type, oid] = row.split('\t')[0].split(' ')
      if (mode !== '100644' || type !== 'blob' || row !== `100644 blob ${oid}\t${path}\0`) throw Error('invalid artifact entry')
      const data = await git('cat-file', 'blob', oid)
      entries.push([path, data.toString('base64')])
    }
    const bytes = Buffer.from(JSON.stringify(entries))
    if (bytes.length > 4 * 1024 * 1024) throw Error('oversized artifact')
    return { tree, bytes, sha256: digest(bytes) }
  }
}

const install = `
const fs = require('node:fs')
for (const [path, data] of JSON.parse(fs.readFileSync(0))) {
  fs.mkdirSync(require('node:path').dirname(path), { recursive: true })
  fs.writeFileSync(path, Buffer.from(data, 'base64'), { flag: 'wx', mode: 0o444 })
}`

export function dockerProfile({ socket, image, slot, rust }) {
  if (!/^[a-f0-9]{64}$/.test(image) || !socket.startsWith('/')) throw Error('invalid VM configuration')
  const live = new Map()
  const docker = (args, input, signal) => execute('docker', ['--host', 'unix://' + socket, ...args], input, signal)
  return {
    slot, image,
    async provision({ nonce, artifact, signal }) {
      const name = 'factory-' + randomUUID()
      live.set(nonce, name)
      await docker(['run', '--pull=never', '-d', '--name', name, '--network', 'none',
        '--read-only', '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges',
        '--memory', '256m', '--cpus', '1', '--pids-limit', '64', '--log-driver', 'none',
        '--tmpfs', '/app:rw,nosuid,nodev,noexec,size=16m,mode=0755',
        '--tmpfs', '/tmp:rw,nosuid,nodev,noexec,size=32m,mode=1777',
        '--user', '10001:10001', '--workdir', '/app', '--label', 'factory.nonce=' + nonce,
        '--label', 'factory.tree=' + artifact.tree, '--label', 'factory.artifact=' + artifact.sha256,
        '--entrypoint', '/bin/sleep', 'sha256:' + image, '300'], null, signal)
      await docker(['exec', '-i', '-u', '0', name, 'node', '-e', install], artifact.bytes, signal)
      if (rust) {
        const checksum = await docker(['exec', name, 'sha256sum', '/usr/local/bin/relay-cli'], null, signal)
        if (checksum.toString().split(' ')[0] !== rust.binary) throw Error('Unapproved Relay binary')
      }
      const paths = JSON.parse(artifact.bytes).map(([path]) => path)
      const readback = await docker(['exec', '-i', name, 'node', '-e',
        "const fs=require('node:fs');process.stdout.write(JSON.stringify(JSON.parse(fs.readFileSync(0)).map(p=>[p,fs.readFileSync(p,'base64')])))"],
      JSON.stringify(paths), signal)
      if (digest(readback) !== artifact.sha256) throw Error('guest artifact mismatch')
      return { name, exec: (args, input) => docker(['exec', '-i', name, ...args], input, signal) }
    },
    async inspect({ guest, signal }) {
      const [info] = JSON.parse(await docker(['inspect', '--type', 'container', guest.name], null, signal))
      const labels = info.Config.Labels
      return { nonce: labels['factory.nonce'], tree: labels['factory.tree'], artifact: labels['factory.artifact'],
        image: info.Image.slice(7), ready: info.State.Running && info.HostConfig.NetworkMode === 'none'
          && info.HostConfig.ReadonlyRootfs && info.Config.User === '10001:10001'
          && info.Mounts.every(m => m.Type === 'tmpfs') }
    },
    async seed({ guest }) {
      await guest.exec(['test', '-w', '/tmp'])
    },
    async destroy({ nonce }) {
      const name = live.get(nonce)
      if (!name) return false
      await docker(['rm', '--force', name])
      live.delete(nonce)
      return !(await docker(['ps', '-aq', '--filter', 'name=^/' + name + '$'])).length
    },
  }
}
