import { specs } from './relay-profile.mjs'
import { execFileSync } from 'node:child_process'
import { cases } from './catalog.mjs'

export function assessment(run, tickets, describe, inspect, included = () => false) {
  if (run.status === 'flaky') return []
  const items = []
  for (const [id, spec] of Object.entries({ ...cases, ...specs(run.exploration) })) {
    const { marker } = describe(id, run)
    const matches = tickets.filter(ticket => !ticket.pull_request && ticket.body?.includes(marker))
    const failed = run.findings.includes(id)
    if (!failed && !matches.length) continue
    const plan = inspect(spec.path)
    if (plan.repo !== 'relay' || plan.base !== run.base || plan.paths?.length !== 1
        || plan.paths[0] !== spec.path || plan.automatic !== false) throw Error('Unexpected assessment')
    const item = { id, ...plan, evidence: run.id, status: 'needs_triage' }
    items.push(item)
    if (matches.length !== 1) continue
    const ticket = matches[0]
    if (!Number.isSafeInteger(ticket.number) || ticket.number <= 0) throw Error('Invalid ticket')
    item.issue = ticket.number
    const related = tickets.filter(t => t.pull_request && t.body?.startsWith('Related issue #' + ticket.number + '\n\nFactory run `'))
    const draft = related.find(t => t.state === 'open')
    const merged = related.find(t => t.pull_request.merged_at && included(t.number, run.base))
    if (draft) {
      item.status = 'awaiting_review'
      item.pull = draft.number
    } else if (merged) {
      item.status = failed ? 'regression_after_merge' : 'verified_after_merge'
      item.pull = merged.number
    } else if (!failed) {
      item.status = 'no_longer_reproduced'
    } else if (ticket.state === 'open' && plan.route !== 'blocked') {
      item.status = plan.route === 'security_review' ? 'needs_security_approval' : 'needs_approval'
    }
  }
  return items
}

export function assessSweep(root, binary, forge, run, describe) {
  if (forge.current() !== run.base) throw Error('QA revision is stale')
  const plans = new Map()
  const result = assessment(run, forge.issues(), describe, path => {
    if (!plans.has(path)) {
      const output = execFileSync(binary, ['--root', root, 'assess', 'relay', '--base', run.base, '--path', path],
        { encoding: 'utf8', timeout: 60000 })
      plans.set(path, JSON.parse(output))
    }
    return plans.get(path)
  }, forge.included)
  if (forge.current() !== run.base) throw Error('QA revision changed during assessment')
  return result
}
