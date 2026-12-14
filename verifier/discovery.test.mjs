import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createHash, randomUUID } from 'node:crypto'
import { chmodSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { findingId, generate, memory, validatePlan, validateResult } from './qa/engine.mjs'
import { planTurn } from './qa/planner.mjs'
import { campaign, reproduce } from './qa/campaign.mjs'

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
  const result = planTurn('codex', {}, [], '.', () => ({...proposal, command:'x'}))
  assert.equal(result.error, 'invalid')
  const calls = []
  const testProfile = {basket:{...cart.basket,path:'Cargo.toml'}}
  const planned = ['codex','agy'].map(provider => planTurn(provider, testProfile, [], '.', (name, prompt) => {
    calls.push(name)
    if (name === 'codex') return proposal
    assert.match(prompt,/source constants/)
    throw Error('timeout')
  }))
  assert.deepEqual(calls,['codex','agy'])
  assert.deepEqual(planned[0].item,proposal)
  assert.equal(planned[1].error,'timeout')
  assert.ok(generate(cart, []).items.length)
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
  assert.deepEqual(reproduce(dir,run,cart).findings,[findingId(proposal,'wrong-total')])
  run.attempts[1] = sample(null)
  assert.equal(reproduce(dir,run,cart).status,'flaky')
  assert.deepEqual(reproduce(dir,run,cart).findings,[])
  run.attempts[1].evidence[0].sha256 = '0'.repeat(64)
  assert.throws(() => reproduce(dir,run,cart),/Changed/)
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
  assert.deepEqual(first.findings, [findingId(failing,'wrong-total')])
  const second = campaign({ root: dir, binary: stub, repo: 'cart', profile: cart })
  assert.deepEqual(second.exploration.plan.items[0], failing)
  assert.ok(second.exploration.plan.items.slice(1).every(item => !first.exploration.plan.items.some(old => JSON.stringify(old) === JSON.stringify(item))))
})

import { review } from './qa/proposals.mjs'

test('same-category regressions rotate past six and retired contracts stay out of active plans', t => {
  const items = Array.from({length:9},(_,value)=>({...proposal,value}))
  const first = {plan:{version:1,seed:1,items},outcomes:items.map(()=>'wrong-total')}
  const next = generate(cart,[first],[],1)
  const last = generate(cart,[first,{plan:next,outcomes:next.items.map(()=>null)}],[],1)
  for (const item of items) assert.ok([...next.items,...last.items].includes(item))
  const dir = scratch(t)
  writeFileSync(join(dir,randomUUID()+'.json'),JSON.stringify({exploration:first}))
  const updated = {basket:{...cart.basket,version:2,steps:['checkout']}}
  assert.deepEqual(memory(updated,dir),[])
  assert.deepEqual(memory({},dir),[])
  assert.notEqual(findingId(proposal,'wrong-total',cart),findingId(proposal,'wrong-total',updated))
  const tiny = {basket:{...cart.basket,max:0,edges:[0],steps:['add'],variants:['guest']}}
  const all = items.slice(0,4).map((_,i)=>({...proposal,value:0,steps:Array(i+1).fill('add')}))
  assert.equal(generate(tiny,[{plan:{items:all},outcomes:all.map(()=>null)}]).items.length,4)
})

test('planner feedback follows pinned replay and proposals require a separate owner decision', t => {
  const root = scratch(t)
  const base = 'd'.repeat(40)
  const calls = []
  const suggestion = {capability:'Change currency',expected:'Totals update correctly'}
  const ask = (provider,prompt) => {
    calls.push(provider)
    if (provider === 'agy') assert.match(prompt,/"outcome":"passed"/)
    return {workflow:{...proposal,value:provider==='agy'?14:13},suggestion}
  }
  let seed
  function replay(_,binary,repo,plan,pin) {
    calls.push('replay')
    if (plan.items.length === 1) {
      assert.equal(pin,undefined)
      seed = plan.seed
    } else {
      assert.equal(pin,base)
      assert.equal(plan.seed,seed)
    }
    const id = randomUUID()
    return {repo,base,id,attempts:[{id},{id:randomUUID()}]}
  }
  const verify = (_,run) => {
    const {plan} = run.exploration
    const outcomes = plan.items.map(item=>plan.items.length>1 && item.value===13?'wrong-total':null)
    return {...run,status:outcomes.some(Boolean)?'confirmed':'clean',findings:[],
      exploration:{plan,outcomes}}
  }
  const args = {root,repo:'shop',checkout:root,profile:cart,ask,replay,verify}
  const result = campaign(args)
  assert.equal(result.status,'flaky')
  assert.deepEqual(result.findings,[])
  assert.deepEqual(calls,['codex','replay','agy','replay'])
  const pending = review(root,'shop')
  assert.equal(pending.length,1)
  assert.equal(pending[0].run,result.id)
  review(root,'shop','approve',pending[0].id)
  assert.deepEqual(review(root,'shop'),[])
  assert.throws(()=>review(root,'shop','dismiss',pending[0].id),{code:'EEXIST'})
  assert.throws(()=>campaign({...args,replay:(...params)=>({...replay(...params),base:params[4]?'e'.repeat(40):base})}),/manifest/)
})

test('programs admit new typed values and require a bounded operation sequence ending with a check', () => {
  const item = {kind:'basket',variant:'guest',value:2,steps:[['put','pears',2],['total']]}
  const profile = {basket:{...cart.basket,program:{operations:{put:['text','integer'],total:[]},checks:['total']},examples:[item]}}
  const first = generate(profile,[],[],1)
  assert.deepEqual(first.items,[item])
  const next = generate(profile,[{plan:first,outcomes:[null]}],[],1)
  assert.notDeepEqual(next.items,[item])
  for (const steps of [[['put','x',1]], [['total'],['total']], [['put','x',false],['total']],
    [['put','../file',2],['total']], [['put','x',2],['eval']], [['constructor'],['total']],
    [...Array(12).fill(['put','y',1]),['total']]]) {
    assert.throws(()=>validatePlan(profile,{...first,items:[{...item,steps}]}))
  }
  const custom = {...item,steps:[['put','林檎',0],['total'],['put','pear',1],['total']]}
  assert.deepEqual(planTurn('codex',profile,[],'.',()=>({workflow:custom})).item,custom)
  assert.ok(generate(profile,[],[custom]).items.includes(custom))
})
