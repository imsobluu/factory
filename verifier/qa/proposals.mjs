import { createHash } from 'node:crypto'
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

export const proposalId = ({capability,expected}) =>
  createHash('sha256').update(JSON.stringify([capability,expected])).digest('hex')

export function review(root, repo, action = 'list', id) {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,80}$/.test(repo ?? '')) throw Error('Invalid project')
  const dir = join(root, 'state', 'qa', repo, 'proposals')
  const read = name => {
    const item = JSON.parse(readFileSync(join(dir, name + '.json')))
    if (item.repo !== repo || item.id !== name || proposalId(item) !== name) throw Error('Changed proposal')
    return item
  }
  const decision = name => join(dir, name + '.decision')
  if (action === 'list') {
    if (!existsSync(dir)) return []
    return readdirSync(dir).filter(name => /^[a-f0-9]{64}\.json$/.test(name))
      .map(name => name.slice(0,64)).filter(name => !existsSync(decision(name))).map(read)
  }
  if (!['approve','dismiss'].includes(action) || !/^[a-f0-9]{64}$/.test(id)) throw Error('Invalid decision')
  read(id)
  const record = {id,action,time:new Date().toISOString()}
  writeFileSync(decision(id),JSON.stringify(record),{flag:'wx',mode:0o600})
  return record
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  console.log(JSON.stringify(review(...process.argv.slice(2))))
}
