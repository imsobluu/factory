import test from 'node:test'
import assert from 'node:assert/strict'
import { compare, configuration, receipt } from './device.mjs'

const source = '1'.repeat(64)
const proof = '2'.repeat(64)
const local = '100.64.0.1'
const peer = '100.127.0.2'

test('device control is restricted to distinct tailnet addresses and private LAN data', () => {
  assert.deepEqual(JSON.parse(configuration(local, peer, 4567, '192.168.0.2', source)),
    [local + ':4567', peer + ':0', '192.168.0.2', source])
  assert.deepEqual(JSON.parse(configuration(peer, local, 4567, null, source)),
    [peer + ':0', local + ':4567', null, source])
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
