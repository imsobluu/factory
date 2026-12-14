import { isDeepStrictEqual } from 'node:util'

export function exercise(storage, item) {
  const key = 'qa'
  const rows = new Map()
  let blocked = false
  const access = fn => (...args) => {
    if (blocked) throw Error('unavailable')
    return fn(...args)
  }
  Object.defineProperty(globalThis, 'localStorage', {configurable: true, value: {
    getItem: access(k => rows.get(k) ?? null),
    setItem: access((k, v) => rows.set(k, String(v))),
    removeItem: access(k => rows.delete(k))
  }})
  const invalid = {
    size: [-1, 0.5, '1', null, 2 ** 53], date: ['1', null, 8640000000000001],
    name: [null, {}, 1, false], lan: [null, 0, 'false', []], incoming: [1, null, 'true', {}]
  }[item.variant]
  const valid = Array.from({length: item.value}, (_, i) => ({
    name: '日 ' + i, date: i, size: i, incoming: i % 2 === 0, lan: true
  }))
  for (let i = 0; i < 128; i++) {
    const input = [...valid]
    input.splice(i % (valid.length + 1), 0, null, {name:'x', date:0, size:0, [item.variant]: invalid[i % invalid.length]})
    rows.set(key, JSON.stringify(input))
    let expected = valid.slice(0, 20)
    for (const step of ['reload', ...item.steps]) {
      if (step === 'blocked') {
        blocked = true
        try {
          if (storage.writeSetting(key, input) !== false || !isDeepStrictEqual(storage.readHistory(key), [])) return 'persistence'
        } finally { blocked = false }
      } else if (step === 'clear') {
        if (!storage.writeSetting(key, null) || rows.has(key)) return 'persistence'
        expected = []
      } else if (step === 'save') {
        if (!storage.writeSetting(key, input)) return 'persistence'
        expected = valid.slice(0, 20)
      } else if (step === 'malformed') {
        rows.set(key, '{')
        expected = []
      }
      if (!isDeepStrictEqual(storage.readHistory(key), expected)) return 'filter'
    }
  }
  return null
}
