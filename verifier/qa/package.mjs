import { execFileSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

export function install(checkout, revision, destination) {
  if (!/^[0-9a-f]{40}$/.test(revision)) throw Error('Pin a complete adapter commit')
  const git = (...args) => execFileSync('git',['--no-replace-objects','-C',checkout,...args],{timeout:15000,maxBuffer:1048576})
  if (git('cat-file','-t',revision).toString().trim() !== 'commit') throw Error('Expected a commit')
  const entries = new Map()
  for (const row of git('ls-tree','-rz',revision).toString().split('\0').filter(Boolean)) {
    const [meta,file] = row.split('\t')
    const match = /^100(644|755) blob ([a-f0-9]{40})$/.exec(meta)
    if (!match || !/^[a-zA-Z0-9._/-]+$/.test(file) || file.split('/').some(s=>['','.','..','.git'].includes(s))) {
      throw Error('Invalid adapter file')
    }
    entries.set(file,{mode:match[1]==='755'?0o700:0o600,oid:match[2]})
  }
  const read = file => git('cat-file','blob',entries.get(file).oid)
  const {api,name,version,fixtures} = JSON.parse(read('adapter.json'))
  if (api !== 1 || !/^[a-z][a-z0-9-]{0,48}$/.test(name) || !/^\d+\.\d+\.\d+$/.test(version)
    || !Array.isArray(fixtures) || !fixtures.includes('qa.sh')
    || fixtures.some(f=>!entries.has('qa/'+name+'/'+f) || f.includes('/'))) throw Error('Invalid adapter manifest')
  const root = resolve(destination)
  mkdirSync(dirname(root),{recursive:true,mode:0o700})
  const stage = mkdtempSync(root+'.stage-')
  try {
    const host = join(stage,'operator')
    const holdout = join(stage,'holdout')
    for (const dir of [join(host,name),join(holdout,name)]) mkdirSync(dir,{recursive:true})
    for (const file of ['engine','planner','campaign','proposals']) {
      const path = file+'.mjs'
      copyFileSync(join(import.meta.dirname,path),join(host,path))
      if (file === 'engine') copyFileSync(join(host,path),join(holdout,path))
    }
    for (const [file,{mode}] of entries) {
      if (file.startsWith('qa/'+name+'/')) {
        const relative = file.slice(3)
        const path = join(host,relative)
        mkdirSync(dirname(path),{recursive:true})
        writeFileSync(path,read(file),{flag:'wx',mode})
        if (fixtures.includes(relative.slice(name.length+1))) copyFileSync(path,join(holdout,relative===name+'/qa.sh'?'qa.sh':relative))
      } else if (/^[a-z-]+\.test\.mjs$/.test(file)) writeFileSync(join(stage,file),read(file),{flag:'wx',mode})
    }
    writeFileSync(join(stage,'receipt.json'),JSON.stringify({api,name,version,revision}))
    renameSync(stage,root)
  } finally { rmSync(stage,{recursive:true,force:true}) }
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) install(...process.argv.slice(2))
