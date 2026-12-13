import test from 'node:test'
import assert from 'node:assert/strict'
import { compare, configuration, receipt } from './device.mjs'

const source = '1'.repeat(64)
const proof = '2'.repeat(64)
const local = '100.64.0.1'
const peer = '100.127.0.2'

test('device control is restricted to distinct tailnet addresses and explicitly selected device addresses', () => {
  assert.deepEqual(JSON.parse(configuration(local, peer, 4567, '192.168.0.2', source)),
    [local + ':4567', peer + ':0', '192.168.0.2', source])
  assert.deepEqual(JSON.parse(configuration(peer, local, 4567, null, source)),
    [peer + ':0', local + ':4567', null, source])
  assert.deepEqual(JSON.parse(configuration(local, peer, 4567, local, source)),
    [local + ':4567', peer + ':0', local, source])
  assert.throws(() => configuration(local, peer, 4567, peer, source))
  assert.throws(() => configuration(local, peer, 4567, '100.99.1.2', source))
  for (const addr of [local, '100.63.0.1', '100.128.0.1', '127.0.0.1', 'localhost']) {
    assert.throws(() => configuration(local, addr, 4567, null, source))
  }
  assert.throws(() => configuration(local, peer, 4567, '0.0.0.0', source))
  assert.throws(() => configuration(local, peer, 0, null, source))
})

test('a loopback pass, failure or duplicated receipt cannot pass as a device run', () => {
  const pass = 'test lan::device::round_trip ... ok\r\n'
  const marker = 'RELAY_DEVICE_PASS ' + proof + '\r\n'
  assert.equal(receipt(marker + pass, 0), proof)
  for (const text of [pass, marker, marker + marker + pass]) assert.throws(() => receipt(text, 0))
  assert.throws(() => receipt(marker + pass, 1))
})

test('paired evidence requires both native platforms and identical sources and receipts', () => {
  const a = { platform: 'darwin', role: 'listen', source, receipt: proof, binary: '3'.repeat(64) }
  const b = { ...a, platform: 'win32', role: 'connect', binary: '4'.repeat(64) }
  assert.equal(compare(a, b).receipt, proof)
  for (const field of Object.keys(a)) {
    assert.throws(() => compare(a, { ...b, [field]: field === 'binary' ? a.binary : 'invalid' }))
  }
})

import { deviceProfile, evidence } from './pair.mjs'
import { hash, unpack } from './native.mjs'

test('native packages require exact approval before reserving either host', async () => {
  const input = Buffer.from(JSON.stringify([['desktop/src/main.rs', 'YQ==']]))
  const approved = [hash(input)]
  assert.equal(unpack(input, approved).length, 1)
  assert.throws(() => unpack(Buffer.concat([input, Buffer.from(' ')]), approved), /approval/)
  for (const path of ['../test', 'desktop/../../bad', 'desktop/src/.cargo/config.toml', 'desktop/a:b']) {
    const bad = Buffer.from(JSON.stringify([[path, '']]))
    assert.throws(() => unpack(bad, [hash(bad)]), /manifest/)
  }
  const pair = deviceProfile({ approved }, async () => Buffer.from('changed'))
  await assert.rejects(pair.provision({ nonce: 'a', artifact: { tree: 'b' } }), /approval/)
  assert.throws(() => pair.evidence({}), /missing/)
})

test('a UI result from a different attempt cannot complete the native pair', () => {
  const binding = 'a'.repeat(64)
  const mac = { platform: 'darwin', role: 'listen', source, receipt: proof, binary: '3'.repeat(64), binding, ui: '5'.repeat(64) }
  const win = { ...mac, platform: 'win32', role: 'connect', binary: '4'.repeat(64), ui: '6'.repeat(64) }
  assert.equal(evidence(mac, win, binding).macUI, mac.ui)
  assert.throws(() => evidence(mac, { ...win, binding: source }, binding))
  assert.throws(() => evidence({ ...mac, ui: undefined }, win, binding))
  assert.throws(() => evidence(mac, { ...win, receipt: binding }, binding))
})
