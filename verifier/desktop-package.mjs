import { writeFile } from 'node:fs/promises'
import { desktopArtifact } from './guest.mjs'
import { hash } from './native.mjs'

const [checkout, tree, destination] = process.argv.slice(2)
if (!checkout || !tree) throw Error('Expected Relay checkout and full tree ID')
const bytes = await desktopArtifact(checkout, tree)
if (destination) await writeFile(destination, bytes, { flag: 'wx', mode: 0o600 })
console.log(hash(bytes))
