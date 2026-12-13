import { createHash } from 'node:crypto'
import { lstatSync, readdirSync, readFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

const digest = data => createHash('sha256').update(data).digest('hex')
const core = 'desktop/src/core'
const manifests = ['desktop/Cargo.lock', 'desktop/Cargo.toml']

export function coreDigest(entries) {
  const inputs = entries.filter(([name]) => manifests.includes(name) || name.startsWith(core + '/'))
  if (!manifests.concat(core + '/Cargo.toml', core + '/cli.rs', core + '/transfer.rs', core + '/lib.rs')
    .every(path => inputs.some(([name]) => name === path))) throw Error('Missing Relay build inputs')
  return digest(JSON.stringify(inputs))
}

export function rustBuild(root, binary) {
  const paths = [...manifests]
  function visit(path) {
    const stat = lstatSync(join(root, path))
    if (stat.isDirectory()) {
      for (const name of readdirSync(join(root, path))) visit(path + '/' + name)
    } else if (stat.isFile()) paths.push(path)
    else throw Error('Unexpected Relay build input')
  }
  visit(core)
  const entries = paths.sort().map(path => {
    const file = join(root, path)
    if (!lstatSync(file).isFile()) throw Error('Invalid Relay build input')
    return [path, readFileSync(file, 'base64')]
  })
  if (!lstatSync(binary).isFile()) throw Error('Expected a regular Relay binary')
  return { source: coreDigest(entries), binary: digest(readFileSync(binary)) }
}

export function approvedCli(root, dir) {
  const path = join(dir, 'relay-cli')
  const expected = JSON.parse(readFileSync(join(dir, 'relay-cli.json')))
  const build = rustBuild(root, path)
  if (build.source !== expected.source || build.binary !== expected.binary) throw Error('Stale Relay CLI approval')
  return { path, build }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const [, , root, binary] = process.argv
  console.log(JSON.stringify(rustBuild(resolve(root), resolve(binary))))
}
