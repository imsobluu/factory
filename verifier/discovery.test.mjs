import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash, randomUUID } from 'node:crypto'
import { chmodSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { generate, memory, validatePlan, validateResult } from './qa/engine.mjs'
import { propose } from './qa/planner.mjs'
import { campaign, reproduce } from './qa/campaign.mjs'
import { episodes } from './qa/improve.mjs'
import { profile } from './qa/relay-profile.mjs'
import { exercise } from './qa/history.mjs'
import { classify, describe } from './qa/report.mjs'
import { cases, seed, version } from './qa/catalog.mjs'

const cart = {basket:{min:0, max:99, edges:[0,1,98,99], variants:['guest','member'],
  steps:['add','remove','undo'], failures:['wrong-total'], description:'Keep cart totals correct.'}}
const proposal = {kind:'basket',variant:'guest',steps:['add','undo'],value:13}
const scratch = t => {
  const dir = mkdtempSync(join(tmpdir(),'campaign-'))
  t.after(() => rmSync(dir,{recursive:true,force:true}))
  return dir
}

test('an unrelated project gets repeatable plans, novel sequences and persistent regressions', t => {
  const dir = scratch(t)
  const first = generate(cart, [], [proposal], 123)
  assert.deepEqual(first, generate(cart, [], [proposal], 123))
  assert.deepEqual(first.items[0], proposal)
  const outcomes = first.items.map((_,i) => i === 0 ? 'wrong-total' : null)
  const record = {status:'confirmed', exploration:{plan:first,outcomes}}
  writeFileSync(join(dir,randomUUID()+'.json'),JSON.stringify(record))
  const next = generate(cart, memory(cart, dir), [], 123)
  assert.deepEqual(next.items[0], proposal)
  for (const item of next.items.slice(1)) assert.ok(!first.items.some(old => JSON.stringify(old) === JSON.stringify(item)))
})

test('strict input contract excludes extra instructions, unbounded or foreign actions and forged outcomes', () => {
  for (const change of [{cmd:'x'}, {kind:'constructor'}, {steps:[]}, {steps:['x']}, {steps:Array(5).fill('add')},
    {value:100}, {value:1.5}, {variant:'unknown'}]) {
    assert.throws(() => validatePlan(cart,{version:1,seed:1,items:[{...proposal,...change}]}))
  }
  const plan = {version:1,seed:2,items:[proposal]}
  assert.throws(() => validateResult(cart,{plan,outcomes:['invented']}))
  assert.throws(() => validateResult(cart,{plan,outcomes:[]}))
  assert.throws(() => validateResult(cart,{plan,outcomes:[null]}, {...plan,seed:3}))
  assert.throws(() => validatePlan(cart,{...plan, items:[proposal,proposal]}))
})

test('model failure leaves generated exploration active and only accepts validated suggestions', () => {
  const result = propose({}, [], '.', () => ({...proposal, command:'x'}))
  assert.deepEqual(result.proposals, [])
  const calls = []
  const testProfile = {basket:{...cart.basket,path:'Cargo.toml'}}
  const planned = propose(testProfile, [], '.', (name, prompt) => {
    calls.push(name)
    if (name === 'codex') return proposal
    assert.match(prompt,/source constants/)
    throw Error('timeout')
  })
  assert.deepEqual(calls,['codex','agy'])
  assert.deepEqual(planned.proposals,[proposal])
  assert.equal(planned.planning.agy,'timeout')
  assert.ok(generate(cart, [], result.proposals).items.length)
})

test('fresh matching observations confirm only the planned invariant, disagreements are flaky', t => {
  const dir = scratch(t)
  const plan = {version:1,seed:2,items:[proposal]}
  function sample(outcome) {
    const id = randomUUID()
    const data = JSON.stringify({exploration:{plan,outcomes:[outcome]}})
    const dest = join(dir,'runs',id,'evidence')
    mkdirSync(dest,{recursive:true})
    writeFileSync(join(dest,'qa.json'), data)
    const sha256 = createHash('sha256').update(data).digest('hex')
    return {id,evidence:[{filename:'qa.json',sha256,bytes:data.length}]}
  }
  const run = {attempts:[sample('wrong-total'),sample('wrong-total')],status:'confirmed',exploration:{plan}}
  assert.deepEqual(reproduce(dir,run,cart).findings,['wrong-total'])
  run.attempts[1] = sample(null)
  assert.equal(reproduce(dir,run,cart).status,'flaky')
  assert.deepEqual(reproduce(dir,run,cart).findings,[])
  run.attempts[1].evidence[0].sha256 = '0'.repeat(64)
  assert.throws(() => reproduce(dir,run,cart),/Changed/)
})

test('generated history mutations expose a reader that ignores malformed flags', t => {
  const previous = Object.getOwnPropertyDescriptor(globalThis,'localStorage')
  t.after(() => {
    if (previous) Object.defineProperty(globalThis,'localStorage',previous)
    else delete globalThis.localStorage
  })
  const item = {kind:'history',variant:'lan',steps:['reload'],value:21}
  const mutant = {readHistory:key => JSON.parse(globalThis.localStorage.getItem(key)).filter(Boolean).slice(0,20)}
  assert.equal(exercise(mutant,item),'filter')
})

test('a generated failure needs matching evidence, includes exact replay inputs and cannot bypass fixed checks', () => {
  const item = {kind:'receive',variant:'unicode',steps:['corrupt','interrupt'],value:4097}
  const plan = {version:1,seed:2,items:[item]}
  validatePlan(profile,plan)
  const sample = {version,seed,actions:15,firstRejected:null,results:Object.fromEntries(Object.keys(cases).map(k=>[k,true])),
    rust:{source:'a'.repeat(64),binary:'b'.repeat(64)},exploration:{plan,outcomes:['recovery']}}
  const id = randomUUID()
  const sweep = {id,repo:'relay',base:'c'.repeat(40),attempts:[{id},{id:randomUUID()}],status:'confirmed',exploration:{plan}}
  const {findings} = classify(sweep,sample,sample)
  assert.deepEqual(findings,['explore-recovery'])
  assert.ok(describe(findings[0],{...sweep,...sample}).body.includes(JSON.stringify(item)))
  assert.throws(() => classify(sweep,sample,{...sample,exploration:undefined}))
  assert.throws(() => classify(sweep,sample,{...sample,results:{}}))
  assert.equal(classify(sweep,sample,{...sample,exploration:{plan,outcomes:[null]}}).status,'flaky')
  const open = episodes([
    { ...sweep, status: 'confirmed', findings: ['explore-recovery'], exploration: { plan, outcomes: ['recovery'] } },
    { ...sweep, id: randomUUID(), base: 'd'.repeat(40), status: 'clean', findings: [], exploration: { plan, outcomes: [null] } }
  ])
  assert.equal(open.length, 1)
  assert.equal(open[0].category, 'explore-recovery')
  assert.ok(open[0].clearedBy)
})

test('campaign runs end-to-end for an unrelated project and retains regressions across sweeps', t => {
  const dir = scratch(t)
  const stub = join(dir, 'fake-factory.mjs')
  writeFileSync(stub, `#!/usr/bin/env node
import { createHash, randomUUID } from 'node:crypto'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
const args = process.argv.slice(2)
const root = args[args.indexOf('--root') + 1]
const repo = args[args.indexOf('qa') + 1]
const plan = JSON.parse(args[args.indexOf('--plan-json') + 1])
const outcomes = plan.items.map((_, i) => i === 0 ? 'wrong-total' : null)
const data = JSON.stringify({ exploration: { plan, outcomes } })
const sha256 = createHash('sha256').update(data).digest('hex')
const attempts = [randomUUID(), randomUUID()].map(id => {
  const dest = join(root, 'runs', id, 'evidence')
  mkdirSync(dest, { recursive: true })
  writeFileSync(join(dest, 'qa.json'), data)
  return { id, evidence: [{ filename: 'qa.json', sha256, bytes: data.length }] }
})
const status = outcomes.some(Boolean) ? 'confirmed' : 'clean'
console.log(JSON.stringify({ id: attempts[0].id, repo, base: 'a'.repeat(40), status, attempts }))
`)
  chmodSync(stub, 0o700)
  const first = campaign({ root: dir, binary: stub, repo: 'cart', profile: cart })
  assert.equal(first.repo, 'cart')
  assert.equal(first.exploration.plan.items.length, 4)
  const saved = JSON.parse(readFileSync(join(dir, 'state', 'qa', 'cart', first.id + '.json'), 'utf8'))
  assert.deepEqual(saved.findings, first.findings)
  const failing = first.exploration.plan.items[0]
  assert.deepEqual(first.findings, ['wrong-total'])
  const second = campaign({ root: dir, binary: stub, repo: 'cart', profile: cart })
  assert.deepEqual(second.exploration.plan.items[0], failing)
  assert.ok(second.exploration.plan.items.slice(1).every(item => !first.exploration.plan.items.some(old => JSON.stringify(old) === JSON.stringify(item))))
})
