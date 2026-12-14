import { findingId } from '../engine.mjs'
const core = 'desktop/src/core/transfer.rs'
const storage = 'desktop/ui/storage.js'
export const profile = {
  receive: {
    description: 'Receive a file of value bytes. Apply the sequence of transient conditions on successive retries, then retry normally. Preserve existing files and verify the final bytes.',
    path: core, signals: ['try_lock','set_len','hard_link','seek','content-range','sync_all','read_timeout'], min: 8, max: 262145, edges: [8, 17, 255, 4095, 4096, 4097, 65535, 65536, 65537, 131073, 262145],
    variants: ['ascii','unicode','spaces','long'], steps: ['interrupt','corrupt','occupied','offline'],
    failures: ['premature','recovery','preservation']
  },
  history: {
    description: 'Restore value valid records mixed with invalid entries. Exercise persistence, clearing and reloading. Keep the first 20 valid records in order.',
    path: storage, signals: ['slice','filter','isSafeInteger','isFinite','removeItem','hasOwn'], min: 0, max: 64, edges: [0,1,19,20,21,63,64],
    variants: ['size','date','name','lan','incoming'], steps: ['save','clear','reload','malformed','blocked'],
    failures: ['filter','persistence']
  }
}

export const properties = {
  premature: ['A failed receive publishes a file', 'A failed attempt leaves no completed destination.'],
  recovery: ['A valid retry fails to restore the original bytes', 'The final retry saves exactly the original bytes.'],
  preservation: ['A retry changes an occupied destination', 'Existing contents survive unchanged.'],
  filter: ['History restoration changes valid entries or retains a malformed entry', 'Only the first 20 valid entries remain, in order.'],
  persistence: ['History storage fails a save, clear or unavailable-storage check', 'Save and clear round-trip. Unavailable storage returns a safe failure.']
}

export function specs(exploration) {
  const results = {}
  if (!exploration) return results
  for (const [index, item] of exploration.plan.items.entries()) {
    for (const failure of profile[item.kind].failures) {
      if (exploration.outcomes[index] !== null && exploration.outcomes[index] !== failure) continue
      const id = findingId(item, failure, profile)
      const [title, expected] = properties[failure]
      results[id] = { category: 'explore-' + failure, title, expected, actual: title, path: profile[item.kind].path,
        steps: profile[item.kind].description + '\n\nReplay input: `' + JSON.stringify(item) + '`' }
    }
  }
  return results
}
