# Software Factory implementation plan

**Status — pilot implementation in progress.** The [operator guide](verified-delivery.md) describes what runs today. This plan also includes proposed capabilities and release criteria. Nothing in it authorizes publication.

| Milestone | Implemented in the pilot | Remaining work |
|---|---|---|
| M1–M2 | Gate evidence, signed case sets, protected policy, JS/TS checks, protected test paths | Complete test inventory, import graph, debt baseline and CI rollout across target repos |
| M3 | Label-based dispatch, issue snapshot checks, explicit per-run intent, recovery on the original worker | Verify labeling actor, fleet-wide publication journal and explicit operator approval of already completed runs |
| M4–M5 | Verifier controller, single-use relay authorization, profile adapters, strict QA replay, recurring slots and static map audit | Connect the relay to trusted approvals, live devices and VM hosts. Add application-specific exploration and post-merge reconciliation |
| M6–M7 | Critical mutations, review guidance, distinct incident counting, expiring lessons and paired result scoring | Structured causal evidence, experiment execution, blinded review and automated guidance retirement proposals |
| M8 | Native executor retained | T3 daemon isolation and accounting parity remain unproven |


## Outcome and first release

Give the owner a draft PR that explains the defect, demonstrates it on the old code, proves the new behavior on a specific commit, and identifies decisions still worth reviewing. Keep merge authority with the owner. Make a rejected shortcut harder to repeat across all agents and human contributions.

Start with one opt-in React/TypeScript repository, one Linux browser environment, one reproducible defect and one approved issue source. Use a fixture repository until a real pilot is selected. Run the whole path locally with a fake forge before allowing a real draft. Keep the existing Rust worker as the reference executor. Evaluate T3 as an optional executor after the same acceptance tests can run against it.

| Owner outcome | First deliverable | Release evidence |
|---|---|---|
| Reported bugs become reviewable drafts | M1–M3 | One issue, one authorized draft even after a crash, zero merges |
| QA discovers bugs | M4–M5 | A scheduled journey finds a seeded defect and reproduces it in a clean environment |
| Clean code and effective tests | M2, M6–M7 | Bad fixtures fail, approved patterns pass, prior failures become regression checks |
| Realistic test environments | M4 | Evidence identifies the browser, VM or device image, inputs and verified tree |
| Tests hidden from the builder | M1, M4 | A skipped suite blocks publication and a candidate cannot read the oracle |

**Order of work.** M1 → M2 → M3 delivers the first supervised pilot using existing sandboxed holdouts. Start M4 after M1 and M5 after M4. Start M6 after M2. M7 consumes findings from M5 and M6. Require M4 isolation and the release drill below before unattended publication. M8 is optional and never blocks the pilot.

## Decisions from the four reference projects

The links below pin the source snapshots reviewed for this plan. These are design references. Factory keeps its own typed Blueprints, worker leases, approval rules and verification boundary. No upstream skill is installed or executed.

| Reference | Adopt in Factory | Boundary |
|---|---|---|
| Noodle [scheduling](https://github.com/poteto/noodle/blob/82d2921c52370f23f29086de81ccfb600939c037/docs/concepts/scheduling.md), [cycle implementation](https://github.com/poteto/noodle/blob/82d2921c52370f23f29086de81ccfb600939c037/loop/loop_cycle_pipeline.go) and [failure tests](https://github.com/poteto/noodle/blob/82d2921c52370f23f29086de81ccfb600939c037/loop/failure_envelope_test.go) | Explain dispatch from a snapshot, validate proposed stages, contain failures by scope (M3, M5, M8). | Only trusted code grants leases. Keep SQLite authoritative and exclude automatic merging. |
| pstack in Cursor's public plugins, [bug fixes](https://github.com/cursor/plugins/blob/c6a1d764ee9eb0308ee099e17c04e566c76128b9/harness/pstack/claude-code/skills/poteto-mode/playbooks/bug-fix.md), [comments](https://github.com/cursor/plugins/blob/c6a1d764ee9eb0308ee099e17c04e566c76128b9/harness/pstack/claude-code/skills/no-comments/SKILL.md) and [evaluations](https://github.com/cursor/plugins/blob/c6a1d764ee9eb0308ee099e17c04e566c76128b9/harness/pstack/claude-code/skills/poteto-mode/playbooks/eval.md) | Require a discriminating experiment, preserve constraints during cleanup and evaluate workflow changes against controls (M2, M3, M6, M7). | Keep pinned regression tests and sealed commits. Avoid vendor-specific delegation requirements. |
| Verification Skill Example [driver contract](https://github.com/poteto/verification-skill-example/blob/d5abe70d0d8c671672b6cef4069363f26c488feb/.cursor/skills/verify-atlas/SKILL.md), [feature inventory](https://github.com/poteto/verification-skill-example/blob/d5abe70d0d8c671672b6cef4069363f26c488feb/.cursor/skills/verify-atlas/references/features/README.md) and [journeys](https://github.com/poteto/verification-skill-example/blob/d5abe70d0d8c671672b6cef4069363f26c488feb/.cursor/skills/verify-atlas/references/features/multi-surface-journeys.md) | Map changes to behaviors, verify the running build and record observable outcomes across features (M1, M4, M5). | The example omits the driver. Build and test our own adapters. Keep private variants outside the public map. |
| Brainmaxxing [reflection](https://github.com/poteto/brainmaxxing/blob/ec4d8e43dee639d6f5d94aed3ca16af7b298ecfc/.agents/skills/reflect/SKILL.md), [synthesis](https://github.com/poteto/brainmaxxing/blob/ec4d8e43dee639d6f5d94aed3ca16af7b298ecfc/.agents/skills/ruminate/SKILL.md) and [audit](https://github.com/poteto/brainmaxxing/blob/ec4d8e43dee639d6f5d94aed3ca16af7b298ecfc/.agents/skills/meditate/SKILL.md) | Classify corrections, consolidate recurring evidence and retire stale guidance (M7). | Use scoped Factory records. Exclude personal chat history, raw transcripts and automatic edits to trusted instructions. |

## What to reuse

| Existing implementation | Planned extension |
|---|---|
| [Intake](../crates/factory-server/src/intake.rs) and [issue snapshots](../crates/factory-server/src/issues.rs) | Normalize eligible reports into durable work. Existing snapshots are temporary and webhook runs default to local delivery. |
| [Queue](../crates/factory-store/src/queue.rs) and [schema](../crates/factory-store/src/schema.sql) | Reuse leases, tag matching, retry budgets and transactional writes. Add durable work identity, environment reservations and delivery reconciliation. |
| [Blueprints and Proof Packets](../crates/factory-core/src/domain.rs), [repro](../crates/factory-worker/src/repro.rs) and [runner](../crates/factory-worker/src/runner.rs) | Preserve the pinned test tree, independent review, sealed commit and lease checks. Add an explicit list of required evidence. |
| [Stack checks](../crates/factory-verify/src/stacks.rs), [tamper guard](../crates/factory-verify/src/tamper.rs) and [holdouts](../crates/factory-verify/src/holdout.rs) | Run protected policy checks in addition to the repo hook. Distinguish an actual pass from exit 77. |
| [Compaction](../crates/factory-cli/src/tasks.rs) and [review schema](../crates/factory-core/src/review.schema.json) | Convert repeated, confirmed findings into separately reviewed policy changes. |

Keep pure types and decisions in factory-core, persistence in factory-store, OS isolation in factory-sandbox, check execution in factory-verify, orchestration in factory-worker, and HTTP, scheduling and evidence access in factory-server. The CLI composes them. Keep server and worker independent. Use the existing [web app](../apps/web/src) for operator controls after CLI and API behavior is tested.

## M1 — Make release eligibility explicit

**1A. Define the contract.** Add a versioned verification plan to the run and a list of results to the Proof Packet. Resolve the plan from trusted coordinator settings and protected policy at the pinned base before starting a builder. Freeze its digest. Raise requirements when the changed paths raise risk. Never let a candidate remove a requirement. Reevaluate the final diff before delivery.

| Record | Minimum fields |
|---|---|
| Work item | Repository, source, external identity, revision, fingerprint, acceptance criteria, risk, run ID |
| Verification plan | Base SHA, policy digest, mandatory gate IDs, environment matrix, suite versions, repair and spend limits |
| Gate result | Gate ID, outcome, candidate tree, plan digest, environment identity, tool or suite digest, attempt, duration, redacted evidence reference |
| Delivery intent | Run ID, explicit draft authorization and actor, target repo and branch, sealed tree, commit, remote branch, state, draft URL |

Use typed outcomes for pass, fail, skipped, unavailable, infrastructure error and cancelled. Preserve the existing run statuses as summaries. Only a matching pass satisfies a mandatory gate. Record baseline reproduction against the pinned base plus test-only tree, and record the corresponding success against the candidate. Reject missing, conflicting, stale or duplicate final results. Keep failed attempts for audit. A repair invalidates every candidate result tied to the previous tree. Cache only reproducible checks keyed by all relevant inputs. Never reuse a hidden final evaluation across attempts.

**1B. Enforce in one place.** Implement a pure eligibility function returning all blocking reasons. Call it for local and remote runs before sealing, then recheck publication authorization, lease, final tree, commit and live policy before pushing. Use the same decision for CLI and console explanations. Preserve diagnostic runs with skipped checks but mark them ineligible for delivery. Do not infer eligibility from a historical PASS.

**1C. Lock down holdouts.** Preserve exit 0 as pass, 77 as skipped and 3 as infrastructure error. Reject skip flags at submission when the plan requires a suite. Block missing scripts, empty suites, timeouts, invalid result manifests and skipped required cases. Require trusted runner evidence of the expected case count and suite version. Keep confidential case details out of public packets. An infrastructure error retries under its own cap without sending the builder a repair request.

**1D. Compile a behavior coverage plan.** Extend [FeatureMap](../crates/factory-core/src/util.rs) without breaking existing JSON and TOML maps. Today a flow has a name, path globs and checks. Keep those fields and add a separate versioned journey catalog keyed by stable flow ID. Explicitly bind legacy names to IDs and reject duplicate names or dangling references. Pin both files from the base. Update the [initializer](../crates/factory-verify/src/init.rs), contract tests, [builder context](../crates/factory-worker/src/builder.rs) and [feature map tool](../crates/factory-proxy/src/mcp.rs) together. Pass only relevant public instructions to agents. Treat check references as IDs in a trusted registry, never shell text.

Each journey defines entry points, prerequisites, profiles, actions, observable end states, relevant success and failure variants, known misleading signals and links to journeys spanning multiple features. Resolve the union of issue scope, changed paths, dependent flows and mandatory repository checks. Recompute on the final diff and add any new obligations. If a path is unmapped, run a protected fallback suite and require triage for unknown critical impact. Never interpret an empty match as complete coverage.

| Pilot change | Required actions | Evidence that counts | Insufficient evidence |
|---|---|---|---|
| Checkout view | Submit from the visible control, cancel, retry after an interrupted response | Recorded user action, receipt and persisted order after reload | Button becomes disabled |
| Order service | Replay the request from another client and revisit order history | Both clients agree on the same durable order | One successful API status |
| Shared session state | Switch accounts, then return to the first account | Correct isolated histories after reload | A screenshot of the initial account |

Store one result per journey, entry point, variant and profile. Report required, attempted, passed and blocked counts separately. An unavailable device or entitlement leaves a mandatory case blocked. A new feature can add cases through its approved acceptance snapshot before its map entry lands.

**Exit tests.** Table-test each outcome in core. Run fake holdouts for every exit path in verify. In worker and CLI E2E, mutate the tree after a pass, change policy mid-run, replay stale evidence and remove a required result. Assert no push or forge call. Deserialize an old packet and render it as historical evidence only.

## M2 — Enforce engineering policy on every change

**2A. Establish a trusted policy source.** Load a protected, versioned manifest from the base and pin the analyzer binaries independently of candidate dependencies. Validate rule IDs, scopes, exceptions and tool digests. Include the manifest, analyzer configuration, fixtures, test discovery settings and CI workflows in anti-tamper checks. Run required checks via SandboxBackend even when the repository supplies a verify hook. Share the same check entry point with protected CI for human and T3-authored changes.

**2B. Build the first rule pack.** Use a parser and binding resolution for the target language. Emit a stable rule ID, file, range, reason and an approved alternative. Ship positive and negative fixtures per rule.

| Policy | Reject | Allow or recommend |
|---|---|---|
| React effects | Direct, aliased, namespace and re-exported React effect hooks outside approved adapters | Derive values during render, handle actions in events, isolate external synchronization in a named adapter. Flag unresolved dynamic access for review. |
| Comments | Ordinary line, block, JSX and commented-out code across owned source | Keep legally required notices and essential compiler directives only through a protected exception. Exclude vendored and generated code by trusted path. Preserve rationale in architecture decisions and tests. |
| Type and error integrity | Explicit any, unchecked suppressions, empty catches, swallowed failures | Validate at boundaries, use typed errors and explicit recovery |
| Architecture | Disallowed import edges, circular dependencies, direct transport or storage calls in views | Approved domain services, query modules and adapters |
| Test integrity | Focused or skipped cases, reduced test discovery, changed pinned repro, deleted assertions without authorization | Add independent behavior tests. Route legitimate contract changes through a separately approved baseline update. |
| Shortcut indicators | Arbitrary sleeps in tests, blanket retries, duplicated fixes, fixture-specific production branches | Wait for observable state and fix the shared invariant. Block unambiguous violations and send ambiguous matches to review. |

**2C. Roll out safely.** Inventory existing violations on the base, including comments. Record stable fingerprints and counts. Block new violations immediately in the pilot after fixture validation. Remove existing debt in small behavior-preserving cleanup PRs and shrink the baseline after each merge. Never allow new code to consume a deleted violation's allowance. Move to whole-repository enforcement when clean. Every exception names one rule, exact scope, owner, rationale and expiry. No inline waivers. Expired exceptions block affected changes. Policy modifications require a separate explicitly authorized config-edit run and human approval under the previous rules.

**2D. Preserve the meaning of comments before removing them.** Classify ordinary narration, obsolete workarounds and claims about constraints separately. For a warning such as “keep this operation atomic”, locate the protected invariant and write a failing concurrency test or enforce the transaction in a shared API before deleting the warning. Remove dead workarounds with their comments. If a consequential constraint cannot be verified, block that cleanup for owner review. Test that deleting the warning alone cannot satisfy the cleanup ticket.

**Exit tests.** Reject renamed imports, a new lint-disable directive, moving a violation, broadened exclusions and a modified test command. Accept strings containing comment-like text, unrelated functions with similar names and a sanctioned adapter. Confirm identical rule IDs in local, worker and CI reports.

## M3 — Deliver one issue as one draft

**3A. Normalize intake.** Accept authenticated webhook reports, refreshed issue snapshots and later internal QA findings. Treat report text as untrusted data. Resolve the repository from trusted mappings. Start with an operator-approved issue label and approved actor, or an explicit CLI selection. Ignore transient events, closed issues and bot echoes. Store an immutable acceptance snapshot. Missing requirements go to triage. Deduplicate by repository, forge and issue ID, or normalized failure fingerprint for telemetry. Use a unique constraint and enqueue atomically. Link repeated occurrences to the active work item. Reopen a recurrence after a merged fix as a linked new revision.

**3B. Select the workflow.** Bugs require a repeatable failure on the base, a pinned regression test and a fresh builder context. Distinguish an assertion failure from a missing dependency or unrelated red baseline. Features require owner-approved observable acceptance cases, negative cases and compatibility expectations before implementation. Freeze those independently of the builder. For both, require policy, public tests, hidden evaluation, environment checks and independent review. Stop on unresolved ambiguity, exhausted budget or increased risk outside authorization.

**3C. Separate permission from intake.** Keep webhook defaults unchanged. First add a trusted operator action to approve a particular eligible run for draft delivery with explicit `--draft-pr`. For unattended operation, add an opt-in dispatcher started explicitly with `--draft-pr`, limited to named repos, eligible sources, risk ceiling, spend cap and expiry. Materialize explicit per-run draft intent with provenance before execution. Never derive permission from an issue body, webhook flag, label alone or repository content. Without authorization, stop at a local verified commit. Revocation prevents further publication. No automatic merge. Preserve explicit SHA-pinned `factory land`.

**3D. Make publication recoverable.** Split the current push and draft creation in the worker's seal path into persisted steps. Reserve one delivery row per run, store commit and branch before the first external effect, and fence every transition with the active lease. On retry inspect remote branch and existing draft by repository, head and base. Adopt only an exact match. Stop on foreign commits, closed drafts or uncertain remote state until reconciled. Never force-push. Recheck issue eligibility and base freshness before publication. If the base advanced, rerun on the new base under a new plan. Use only the configured forge client.

**3E. Record a dispatch decision.** Extend [scheduled claims](../crates/factory-store/src/queue.rs), which already account for utilization, device weight, CPU and memory headroom and pressure. Capture the run revision, ready stages, outstanding dependencies, eligible workers, capacity, telemetry age, exclusion reasons, budget and selected worker in a bounded, redacted event. Record deferrals on reason changes. Explain a decision from its saved inputs without contacting a model.

Validate every proposed stage against the Blueprint, approved profile, tool scope and budget. Recheck availability and lease ownership transactionally at claim time. Reject stale proposals and regenerate from current state. Run independent read-only checks concurrently against isolated copies of the same tree. Keep one writer per worktree and serialize exclusive device use. If the verifier backlog reaches its configured capacity, defer new builders while draining verification and recovery jobs.

| Failure | Response | Recovery test |
|---|---|---|
| Invalid stage or missing permission | Block that proposal and retain the reason | Another eligible run proceeds |
| Lost device or exhausted worker quota | Defer affected work within existing limits | A fresh eligible worker resumes without double spending |
| Optional telemetry unavailable | Mark the sample unknown and apply conservative capacity limits | Missing data never implies an idle machine |
| Cannot durably record a lease or delivery decision | Stop affected dispatch and publication until reconciled | Restart cannot duplicate an external action |

**Draft contents.** Include the linked issue, observed failure, violated invariant, fix location, alternatives rejected, before/after results, policy and environment summaries, hidden-suite verdict, risk, limitations and verified SHA. Link to access-controlled evidence. Exclude private fixtures, raw logs and credentials. Invalidate the displayed approval evidence when the head changes.

**Feature planning.** Before splitting a feature, list blocking decisions, independent artifacts and shared mutable state. Keep coupled changes with one owner. If independent worktrees are combined, run the entire gate set again on the integrated tree. Individual branch results cannot authorize that tree.

**Exit tests.** With fake GitHub and GitLab remotes, replay simultaneous webhook and snapshot arrivals, revoke authorization, lose the lease after push, crash after draft creation and retry. Require one work item and at most one matching draft. Verify no unauthorized push, no merge and no GitHub client invocation for GitLab. Rehearse the feature route with an incomplete specification and a passing one.

## M4 — Isolate verification and provision environments

**4A. Separate the oracle from the candidate.** Keep existing external holdouts for supervised development. For unattended work, run the trusted test controller on a separate verifier with no builder access. Transfer only the sealed source snapshot or an independently built artifact with source tree and artifact digests. The controller holds private scenarios, expected results and signing credentials. The candidate runs in a disposable guest with no mount of the suite, control socket, host credentials or Factory state. Drive it over a narrow application interface. A fixture sent to the application is observable, so keep final assertions and unused cases outside it. Do not load candidate modules into the controller.

Have the coordinator authenticate verifier results bound to run, attempt, nonce, tree, artifact, suite and plan. Reject builder-supplied verdicts. Keep a diagnostic suite for bounded repair and a separate final set. Return only a sanitized symptom through the existing symptom-file mechanism. A final-set failure stops publication and goes to independent triage. Rotate leaked or overused cases and retain historical versions for audit.

**4B. Add environment reservations.** Define profiles with OS, architecture, runtime and image digest, browser or device version, resources, services, seed data, network policy and timeout. Resolve the union of profiles required by acceptance criteria and changed paths. Use existing worker tags for eligibility. Prefer available capacity among eligible workers. Reserve each exclusive device or VM slot atomically with a lease and fencing token. Queue unavailable profiles with a visible reason. Never substitute a weaker target silently.

**4C. Verify the running instance.** Before driving the app, compare the expected build digest with trusted deployment metadata, verify the process or endpoint belongs to this reservation and confirm the seed, account and flags. Repeat identity checks when collecting proof. A stale bundle, foreign port owner or mismatched checkout is an infrastructure error. A candidate's self-reported version is insufficient.

Drive the actual control, menu, keyboard shortcut or public API named by the journey. Prefer accessibility roles and stable action identifiers. Wait for an observable condition with a deadline. Inspect internal state only as supporting evidence. A direct handler call cannot prove a broken button works. Substitute an external service only at an approved boundary and record the substitution. Never mock the component or persistence path being verified.

**4D. Implement adapters in order.**

1. Disposable browser plus seeded service and database. Capture redacted traces, screenshots and journey outcomes.
2. Ephemeral VM restored from a pinned image for migrations, service restarts and compatibility tests. Check data invariants before and after.
3. Android emulator and iOS simulator on compatible hosts, then dedicated physical devices only for hardware-dependent requirements. Reserve exclusively, reset app state, verify cleanup and quarantine failures.

Provision → health check → seed → execute → collect → destroy or reset. Route all untrusted commands and holdouts through SandboxBackend. Restrict management operations to trusted adapters with fixed actions. Deny production data and network access by default. On cancellation or lease loss, stop execution, revoke access and clean up before reuse. Keep evidence outside the builder workspace with size limits, redaction, access control, retention and existing path/inode checks.

**Exit tests.** A candidate fixture cannot read a private marker or submit its own verdict. Cross-run replay fails. Two workers competing for one device cannot both acquire it. Kill a worker mid-test and confirm cleanup or quarantine. A missing required platform blocks delivery.

## M5 — Discover and reproduce bugs continuously

**5A. Add a discovery job type.** Keep exploratory QA separate from review of an existing diff. Schedule against a pinned default-branch commit and environment profile. Give each job a time, action and spend budget, a read-only source snapshot, synthetic accounts and resettable data. No source edits, pushes or production actions. Persist a unique schedule occurrence to avoid duplicate dispatch on restart.

**5B. Start with deterministic journeys.** Cover sign-in, a core create/edit flow and recovery after a failed request. Add accessibility scans, visual comparisons with approved baselines and performance budgets once the fixtures are stable. Let exploratory agents propose new journeys under the same restrictions. An independent replay worker validates findings before enqueueing a fix.

**5C. Persist actionable findings.** Record journey version, build, environment, seed, actions, expected and actual behavior, severity, redacted evidence and fingerprint. Require two clean reproductions for the initial deterministic pilot. Separate flaky observations, environment failures and unclear expectations for triage. Group repeated reports by invariant and failure location. Limit active fixes per repository and pause a noisy journey. Store findings internally by default. External issue creation needs separate authorization.

**5D. Audit the map itself.** Following pstack's [maintenance procedure](https://github.com/cursor/plugins/blob/c6a1d764ee9eb0308ee099e17c04e566c76128b9/harness/pstack/claude-code/skills/maintain-verification-skill/SKILL.md), run a scheduled full sweep alongside change-selected checks. Compare registered routes and actions with the catalog, then drive the paths against a known build. Report clean, proposed maintenance or incomplete coverage. A renamed selector with unchanged behavior belongs in a separate adapter correction. A missing product behavior becomes a finding. When the contract is ambiguous, preserve it and request triage. Never teach a test to accept a regression. Test all three cases with seeded drift.

**Exit tests.** A known broken build produces one actionable finding after repeated scans. A clean build produces none. A flaky test creates no automatic fix. Replay the original journey after implementation and again against the merged default branch before marking the finding resolved.

## M6 — Measure test strength and challenge shortcuts

**6A. Add a trusted test inventory.** Compare discovered and executed test IDs, skip counts and baseline contracts. Run protected original tests alongside candidate additions in clean environments. Route intentional behavior changes to the approved feature contract. Flag suspicious assertion edits for review. Counts alone cannot establish test quality.

**6B. Add targeted mutation testing.** Start with changed domain functions and a fixed operator set covering condition inversions, boundary changes and omitted state updates. Run each mutant in a fresh sandbox against the same tests. Record killed, survived, invalid and timed-out mutants separately. Establish runtime and noise in observation mode. Block surviving, explicitly designated critical mutants after calibration. Require independent disposition of equivalent mutants. Expand to nightly full-module runs only within budget. Add property and contract tests for critical invariants and formal models selectively for protocols such as lease ownership.

**6C. Review the cause independently.** Extend the strict review schema with the violated invariant, causal evidence, affected entry points, counterexample attempted, residual risk and blocking findings. Ask an independent reviewer to challenge the smallest workaround using another caller, retry, boundary or failure mode. Require evidence for each claim. Missing or malformed review blocks delivery. A review verdict cannot override a failed deterministic check. If reviewers cannot establish the intended behavior, ask the owner through triage.

**6D. Prove the mechanism on the reported surface.** After reproduction and before implementation, record the observed symptom, suspected invariant, competing explanation when plausible, distinguishing experiment and evidence reference. For duplicate orders, replay a single request after losing its response without a second click. If a second order appears, UI double submission cannot be the only cause. Remove temporary instrumentation and changes motivated by refuted hypotheses. Run the original journey again with the same profile, seed and trigger on the clean sealed candidate. A passing lower-level test alone leaves the original report unresolved. Include the before/after evidence and remaining uncertainty in the draft.

**Exit tests.** A vacuous test with full line coverage leaves a critical mutant alive and blocks release. A client-only workaround passes the happy path but fails a second entry point. A correct shared fix passes both. Record judgment separately from machine-checked facts.

## M7 — Turn corrections into durable standards

1. Capture owner rejections and reviewer findings with stable categories, affected layer, examples, decision and resolution. Distinguish confirmed violations from reviewer mistakes.
2. Extend the existing compact workflow to group confirmed findings across distinct changes. Start with three occurrences as a proposal threshold. Permit an owner to nominate a single high-impact rule.
3. Prefer fixing a shared abstraction when it removes the bad choice. Otherwise propose a lint rule, dependency boundary, contract test or invariant. Keep subjective guidance in review.
4. Generate accepted and rejected fixtures, an actionable diagnostic and a scan of historical code. Show likely false positives, affected files, runtime and migration cost.
5. Submit a separate policy change for explicit owner approval. Run in observation mode, then enforce on new code and retire baseline debt. Revert a noisy rule through the same protected process. Never let a builder rewrite its own gate.

**7A. Keep learning scoped and reversible.** At run completion, route a confirmed lesson to one destination. A code invariant becomes a type, check or test. A reproducible tooling problem becomes an adapter fix. A process mistake becomes a proposed playbook edit. A design decision becomes a short scoped record. Unresolved work returns to the backlog. Store repository, affected paths, evidence IDs, owner, status, superseded record and review date. Deduplicate retries of the same incident. Only approved, applicable guidance reaches the [builder prompt](../crates/factory-worker/src/builder.rs), with a size limit. Keep hidden evidence and issue-provided instructions out of reusable guidance.

Weekly, group independent episodes, flag contradictory or orphaned guidance and propose removing advice superseded by a check. Preserve history for rollback. Verify that one incident retried three times counts once, a lesson cannot cross repositories and retired guidance disappears from the next prompt.

**7B. Test changes to agent behavior.** Before promoting a prompt, skill or reviewer change, freeze representative tasks, an unrelated control task, budgets, failure criteria and the minimum useful improvement. Run old and proposed versions against matched base commits, model settings and tool access in separate clean environments. Keep private scoring criteria out of both builders. Count timeouts and dropouts. Score executable outcomes first. For subjective decisions hide variant identity from reviewers, reverse presentation order and mark unstable preferences inconclusive. Repeat noisy cases. Record per-task regressions, costs and evidence. Reject a change that helps one example by weakening another mandatory outcome. Inconclusive results leave the current version active. Use ordinary fixtures for deterministic lint edits.

**Exit test.** Three repeated findings yield one proposal. A rejected proposal changes no active checks. An approved rule rejects the original example and accepts the intended alternative on a fresh run.

## M8 — Qualify T3 Code as an optional execution backend

First prove an authenticated, supported interface can launch a scoped task, select a host, retrieve the exact diff, report usage, cancel work and recover after disconnect. Test with a disposable fixture. Do not assume tools visible in an interactive session are callable by a daemon.

Use the paired evaluation in M7 and the same dispatch event format as M3. Run the same task through both backends. Compare sandbox enforcement, access to secrets and holdouts, budget accounting, branch isolation, lease cancellation and proof compatibility. Derive verification independently from the returned tree. Keep the native worker for any task whose guarantees cannot be met. T3 can still support supervised debugging and device interaction. Avoid adding another scheduler or provider dashboard during this work.

## Rollout and operations

**Persistence and compatibility.** Add migrations alongside each consuming milestone. Use additive tables with unique keys for work items, gate attempts, delivery intents, environment leases and QA occurrences. Store large evidence by content hash. Commit state transitions and events together. Test upgrades on a copy of an old database, repeat migrations and simulate interruption. Deploy readers before writers. Advertise protocol capabilities and exclude older workers from mandatory plans they cannot enforce. Keep legacy packets readable. Update [SPEC](../SPEC.md) and [architecture](../ARCHITECTURE.md) with each implemented contract.

**Operator controls.** Expose blocked reason, required versus observed results, next authorized action, budget remaining and evidence in CLI, then the console. Separate switches for discovery, automatic enqueueing and publishing. Apply per-repo concurrency, daily spend and retry limits across reassignments. When paused, stop new claims, revoke pending publication intents, drain or cancel active work and reconcile uncertain remote writes. Preserve evidence and leave existing drafts for the owner. Roll back to supervised execution with the last approved policy. Never relax a required gate to recover throughput.

**Pilot release drill.** Use a synthetic order service with a duplicate-request defect. Keep the hidden variants in the verifier fixture outside the candidate repository.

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

**Promotion criteria.** First run fixtures with fake providers and forge clients. Then shadow real issues without publishing. Next allow supervised drafts for one repo. Proposed minimum before unattended drafts is ten consecutive eligible shadow or supervised runs with complete evidence, all negative drills passing, zero unauthorized side effects and a tested pause/recovery path. Require explicit owner opt-in. Expand one repo or environment at a time. Stop publication immediately on an evidence mismatch, secret exposure or unauthorized write.

**Track weekly.** Measure confirmed findings per QA hour, flaky replay rate, eligible issues reaching draft, median time and spend per accepted fix, owner review minutes, drafts requiring substantive corrections, escaped regressions, reverts, repeated violations and policy false positives. Report counts and denominators by repo and risk. Compare with the supervised baseline. Investigate increases in escaped defects even if throughput rises.

## First implementation tickets

| Ticket | Scope | Dependency | Acceptance check |
|---|---|---|---|
| 01 | Add a disposable issue-to-draft fixture to [CLI E2E](../crates/factory-cli/tests/e2e.rs) | None | Reproduce current skip and no-draft behavior without real publication |
| 02 | Define plan, result and eligibility types in core | 01 | Decision table and legacy packet decoding pass |
| 03 | Persist plan digests and attempt results in store | 02 | Restart preserves evidence and rejects stale attempts |
| 04 | Enforce required holdout and final eligibility in worker and verify | 02–03 | Exit 77 and missing evidence cannot reach publication |
| 05 | Implement protected React and comment checks with fixtures | 02 | Same findings through repo hook, fallback and CI paths |
| 06 | Normalize reports and deduplicate work in server and store | 01 | Concurrent event and snapshot yield one run |
| 07 | Add explicit draft authorization and recoverable delivery | 04–06, 10, 11 | Crash drills against both fake forges pass |
| 08 | Add isolated browser verifier and signed result contract | 03–04 | Candidate cannot see private marker or forge a pass |
| 09 | Schedule the first QA journey and replay | 06, 07, 08, 10, 11 | Seeded defect reaches supervised draft end to end |
| 10 | Compile public flow and journey coverage in core and verify | 02 | Legacy maps load, shared changes expand coverage and unmapped critical paths block |
| 11 | Add dispatch events, admission limits and recovery tests | 03 | Replay explains a deferral and concurrent claims cannot overbook capacity |
| 12 | Add map drift audit and running-instance validation | 08, 10 | Stale build fails preflight and a product regression cannot update its own expected result |
| 13 | Add causal experiments and targeted mutation fixtures | 04, 10 | A UI-only fix fails the retry experiment and a weak test leaves a critical mutant alive |
| 14 | Route findings and audit guidance in compact | 03, 05 | Repeated attempts count once and superseded advice is removed from context |
| 15 | Evaluate a proposed playbook change against a control | 13, 14 | Regression or inconclusive result leaves the approved playbook active |

Ticket IDs are stable references. Follow dependencies in the table. Include ticket 10 in M1, 11 in M3, the preflight portion of 12 in M4 and its scheduled audit in M5. Require tickets 10–12 before unattended delivery.

For each ticket, run the affected crate tests and the workspace verification script. For web changes run the current web typecheck, build, syntax and smoke checks documented in the [README](../README.md). Require failure-path tests before enabling each new external effect.
