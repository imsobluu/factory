import { test } from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { install } from './qa/package.mjs'

test('adapter installation reads only pinned Git blobs and isolates host files', t=>{
  const root = mkdtempSync(join(tmpdir(),'adapter-'))
  t.after(()=>rmSync(root,{recursive:true,force:true}))
  const repo = join(root,'repo')
  const dest = join(root,'output')
  const dir = join(repo,'qa','demo')
  mkdirSync(dir,{recursive:true})
  const git = (...args)=>execFileSync('git',['-C',repo,'-c','user.name=Fixture','-c','user.email=fixture@example.org',...args],{encoding:'utf8'}).trim()
  git('init','-q')
  writeFileSync(join(repo,'adapter.json'),JSON.stringify({api:1,name:'demo',version:'1.0.0',fixtures:['qa.sh']}))
  writeFileSync(join(dir,'qa.sh'),'approved',{mode:0o700})
  writeFileSync(join(dir,'report.mjs'),'private')
  git('add','.')
  git('commit','-qm','test')
  const sha = git('rev-parse','HEAD')
  writeFileSync(join(dir,'qa.sh'),'changed')
  assert.throws(()=>install(repo,'HEAD',dest),/commit/)
  install(repo,sha,dest)
  assert.equal(readFileSync(join(dest,'holdout','qa.sh'),'utf8'),'approved')
  assert.ok(!existsSync(join(dest,'holdout','demo','report.mjs')))
  assert.equal(readFileSync(join(dest,'operator','demo','report.mjs'),'utf8'),'private')
  assert.throws(()=>install(repo,sha,dest))
  symlinkSync('report.mjs',join(dir,'link'))
  git('add','.')
  git('commit','-qm','bad')
  assert.throws(()=>install(repo,git('rev-parse','HEAD'),join(root,'bad')),/Invalid adapter/)
})
