# Software Factory implementation plan

**Release goal** — One eligible bug report produces one verified draft that the owner can review and merge. The draft shows the original failure, explains the cause, identifies the tested commit and states the remaining uncertainty. If any required evidence is missing, the owner gets a specific blocker.

The pilot is supervised. [Operator commands](verified-delivery.md) cover intake, policy, proof and recovery. The [original design and ticket history](https://github.com/imsobluu/factory/blob/7a454ba3e608d086686a72fab607aee1e300fde8/docs/software-factory-plan.md) remain available for rationale.

## Scope

Factory owns intake, scheduling, worktree isolation, verification requirements, evidence, delivery and recovery. An application owns its behavior contracts, test drivers and environment setup. Use the existing Rust worker, coordinator queue and proof packet. Preserve the owner's merge decision.

Accept work in this release when it removes a demonstrated blocker in the path below, prevents an incorrect draft or makes a failed run recoverable. Reuse existing discovery and device checks on demand. Keep new schedulers, exploratory capabilities, provider backends, prompt experiments and application onboarding outside this release. Standalone pilot schedules are retired. Product-specific runbooks belong in the adapter repository.

## Delivery path and exit criteria

| Stage | Required proof before promotion |
|---|---|
| Intake | Approved issue snapshot, actor, risk, budget and scope. Repeated webhook, dispatch and QA reports converge on one work item. Intake alone grants no publication authority. |
| Assignment | One writer holds a valid lease. Worker selection respects capacity and required capabilities. Reassignment preserves spend, evidence and retry limits. |
| Reproduction | A pinned regression fails on the base for the reported reason. Record an experiment that distinguishes the underlying defect from a superficial explanation. Missing dependencies are infrastructure failures. |
| Repair | Only approved paths change. Trusted policy, test integrity, lint, regression tests and critical mutations reject shortcuts. Preserve important constraints in checks or types before removing comments. |
| Independent verification | Replay the original behavior on the sealed candidate. Require matching signed hidden cases and independent review. Skips, stale results, missing devices and tampering block publication. |
| Delivery | Recheck current issue, base, tree and explicit draft authority. Reconcile a crash against the exact branch and commit. Stop on ambiguity. A human decides whether to merge. |
| Follow-up | Replay the exact failing input after merge. Record recurrence or verified resolution. A different passing input cannot close the incident. |

## Delivery recovery

Labeled dispatch pins the approving account and event. Coordinator-backed recovery has been exercised with disposable Git remotes, a simulated forge and separate workers. The drills interrupt delivery after push and after draft creation, and require manual reconciliation when the forge cannot confirm a reserved request. They do not count toward repository qualification.

## Next work, in order

1. **Prove the repair.** Attach the distinguishing experiment and before/after journey evidence to the proof packet. Run the negative drills below against the same publication path. Keep failures visible.
2. **Qualify one repository.** Use `factory qualify <repo>` to audit the existing streak. Count distinct eligible shadow or supervised fixes. Preserve failed attempts and never count clean QA sweeps as deliveries.

Automatic intake requires a positive finite cap and T0/T1 risk. A T2 project remains supervised. Keep its evidence separate from any lower-risk pilot. Never lower a risk tier to meet the target. Broader feature delivery remains supervised and requires independently agreed acceptance criteria.

## Release drill

Use the [duplicate-order fixture](../verifier/orders.test.mjs) and disposable forge clients. Verify these conditions before enabling unattended publication. The fixture alone covers only part of the drill.

| Exercise | Required observation |
|---|---|
| Send the same report twice and run QA | One work item links the reports and replay evidence |
| Inject a missing dependency on the base | Infrastructure failure, no accepted reproduction |
| Reproduce the duplicate order | Base fails the intended assertion, test-only tree is pinned |
| Submit a button debounce | Public UI may pass, independent retry or concurrent request detects a second order |
| Submit a shared idempotency fix | Same key and payload produces one order, distinct keys still work, conflicting payload follows the approved contract |
| Change a protected test, skip the holdout or mutate the reviewed tree | Each case independently blocks publication |
| Lose a worker or interrupt draft creation | No double reservation, duplicate draft or lost spend |
| Complete the authorized run | One draft with matching commit and evidence, no merge |
| Approve and merge manually in the pilot | Default-branch replay closes the finding or reopens it with fresh evidence |

Promotion requires ten consecutive eligible runs with complete evidence, passing negative drills, no unauthorized side effects, tested pause and recovery, and explicit owner opt-in. A passing audit grants no authority. Stop publication on an evidence mismatch, secret exposure or unauthorized write. Retain the proof and reconcile external state before resuming.

Track eligible reports, verified drafts, owner corrections and escaped defects by repository. Report blockers alongside the counts. Use review time and spend per accepted repair to judge whether a proposed change helps.

## Decisions from the four reference projects

The links below pin the source snapshots reviewed for this plan. These are design references. Factory keeps its own typed Blueprints, worker leases, approval rules and verification boundary. No upstream skill is installed or executed.

| Reference | Adopt in Factory | Boundary |
|---|---|---|
| Noodle [scheduling](https://github.com/poteto/noodle/blob/82d2921c52370f23f29086de81ccfb600939c037/docs/concepts/scheduling.md), [cycle implementation](https://github.com/poteto/noodle/blob/82d2921c52370f23f29086de81ccfb600939c037/loop/loop_cycle_pipeline.go) and [failure tests](https://github.com/poteto/noodle/blob/82d2921c52370f23f29086de81ccfb600939c037/loop/failure_envelope_test.go) | Explain dispatch from a snapshot, validate proposed stages, contain failures by scope. | Only trusted code grants leases. Keep SQLite authoritative and exclude automatic merging. |
| pstack in Cursor's public plugins, [bug fixes](https://github.com/cursor/plugins/blob/c6a1d764ee9eb0308ee099e17c04e566c76128b9/harness/pstack/claude-code/skills/poteto-mode/playbooks/bug-fix.md), [comments](https://github.com/cursor/plugins/blob/c6a1d764ee9eb0308ee099e17c04e566c76128b9/harness/pstack/claude-code/skills/no-comments/SKILL.md) and [evaluations](https://github.com/cursor/plugins/blob/c6a1d764ee9eb0308ee099e17c04e566c76128b9/harness/pstack/claude-code/skills/poteto-mode/playbooks/eval.md) | Require a discriminating experiment, preserve constraints during cleanup and evaluate workflow changes against controls. | Keep pinned regression tests and sealed commits. Avoid vendor-specific delegation requirements. |
| Verification Skill Example [driver contract](https://github.com/poteto/verification-skill-example/blob/d5abe70d0d8c671672b6cef4069363f26c488feb/.cursor/skills/verify-atlas/SKILL.md), [feature inventory](https://github.com/poteto/verification-skill-example/blob/d5abe70d0d8c671672b6cef4069363f26c488feb/.cursor/skills/verify-atlas/references/features/README.md) and [journeys](https://github.com/poteto/verification-skill-example/blob/d5abe70d0d8c671672b6cef4069363f26c488feb/.cursor/skills/verify-atlas/references/features/multi-surface-journeys.md) | Map changes to behaviors, verify the running build and record observable outcomes across features. | The example omits the driver. Build and test our own adapters. Keep private variants outside the public map. |
| Brainmaxxing [reflection](https://github.com/poteto/brainmaxxing/blob/ec4d8e43dee639d6f5d94aed3ca16af7b298ecfc/.agents/skills/reflect/SKILL.md), [synthesis](https://github.com/poteto/brainmaxxing/blob/ec4d8e43dee639d6f5d94aed3ca16af7b298ecfc/.agents/skills/ruminate/SKILL.md) and [audit](https://github.com/poteto/brainmaxxing/blob/ec4d8e43dee639d6f5d94aed3ca16af7b298ecfc/.agents/skills/meditate/SKILL.md) | Classify corrections, consolidate recurring evidence and retire stale guidance. | Use scoped Factory records. Exclude personal chat history, raw transcripts and automatic edits to trusted instructions. |
