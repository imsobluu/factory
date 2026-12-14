# Verified delivery pilot

Use one trusted repository first. Keep automatic publishing disabled until independent verification has been exercised against a disposable remote. No new service starts at installation. Existing webhooks continue to create local-only work.

## Start with deterministic verification

Commit a reviewed `.factory-policy.json` on the target repository's trusted base. Rules are optional until the file exists. A candidate cannot opt itself out. For a repository using TypeScript and React, start with a small scope.

```json
{
  "version": 1,
  "sources": ["src/**/*.ts", "src/**/*.tsx"],
  "effect_adapters": [
    {
      "path": "src/adapters/connection.ts",
      "owner": "web",
      "reason": "Synchronizes the external connection lifetime",
      "expires": "2027-06-01"
    }
  ],
  "protected_tests": ["tests/contracts/**"],
  "forbidden_imports": ["database", "internal-api"],
  "mutations": [
    {
      "id": "quantity-boundary",
      "path": "src/price.js",
      "from": "n >= 10",
      "to": "n > 10",
      "command": "node"
    }
  ]
}
```

```sh
factory audit shop --base origin/main
factory verify shop --base origin/main
factory gate shop --base origin/main
```

Audit reads the selected commit. It reports stale flow patterns, unmapped source files in journey-enabled projects, expired guidance, invalid adapters and existing source violations. Verify inspects the changed files in the candidate tree. Omitting its base selects HEAD, useful for uncommitted edits. Use an immutable trusted base SHA in CI. Gate adds external evaluation and independent review.

The parser checks entire changed JS or TS files matching the source globs. It rejects comments, explicit any, empty catch bodies, common focused or skipped test calls, exact prohibited imports and React effect imports or namespace references. Unresolved namespace use is conservative. Dynamic loading and arbitrary indirect data flow are outside the analysis. Scope files with legally required headers separately until the repository has a reviewed exception policy. Move meaningful constraints to assertions, types or tests before removing their comments. Existing files matched by protected test globs are immutable during candidate verification.

Mutation checks run when the declared file changes. Each runs a fresh unmodified control followed by a fresh copy containing one exact replacement. Missing or ambiguous text, broken controls and unrecognized failure modes block the check. Supported commands are `node` (Node test runner), `cargo` (offline tests) and `pytest`. Fixtures must run offline in a fresh checkout. A surviving mutant requires a better behavioral test. Start with a single important boundary.

## Discover and queue work

The following commands run on the coordinator machine against its local Factory root. They share its SQLite queue and require a registered pull worker to consume new jobs.

```sh
factory dispatch shop --label factory-approved --max-budget-usd 2
factory qa shop
factory qa shop --every 1h --enqueue --max-budget-usd 2
```

Dispatch examines up to 100 open issues from the configured forge and queues at most one new labeled report with a body. Its issue IDs share webhook deduplication. The operator chooses the repository and label. Use a label controlled by maintainers. The dispatcher does not independently verify who applied it. The local QA loop runs in the foreground. Stop it to stop scheduling. One sweep occupies the coordinator's QA slot for up to 20 minutes. Incomplete reservations expire. Each enqueue cap applies per run, not per day.

Provide an external executable `<holdouts_dir>/shop/qa.sh`. Factory runs it under strict sandboxing against two fresh read-only worktrees of the same commit. Use the application's normal interface, deterministic seed data and explicit assertions. Keep QA separate from private final cases. Write a stable sanitized symptom on assertion failure. Use exit 3 for unavailable dependencies and exit 77 for unavailable coverage. Neither queues a repair. The following fixture detects a missing page.

```sh
#!/bin/sh
set -eu
if [ ! -s "$FACTORY_REPO_DIR/public/checkout.html" ]; then
  printf '%s\n' 'Checkout page missing from the public build' > "$FACTORY_SYMPTOM_FILE"
  exit 1
fi
```

Different observations are recorded as flaky. Identical failures are deduplicated by repository and symptom. Confirming the finding and enqueueing its repair share a transaction. Without `--enqueue`, QA only records findings. Manual `--base` selection is available for discovery but cannot authorize an automatic draft.

Pass `--plan-json '<json>'` to `factory qa <repo> --json` to supply a bounded JSON object (up to 16 KiB) as `FACTORY_QA_PLAN` to both isolated replays. Discovery varies across sweeps while reproduction stays deterministic.

### Onboard a project for exploratory QA

Factory's exploration engine is project-agnostic and requires no changes to Factory source code. To onboard a repository:

1. Write a JSON profile mapping each capability to its bounded input domain (`description`, `min`, `max`, `edges`, `variants`, `steps`, `failures`, plus optional `path` and `signals` for white-box planning).
2. Install an external `<holdouts_dir>/<repo>/qa.sh` that validates `FACTORY_QA_PLAN`, executes each planned workflow against `$FACTORY_REPO_DIR`, writes `{ "exploration": { "plan", "outcomes" } }` to `$FACTORY_EVIDENCE_DIR/qa.json`, and exits `1` with sanitized lines in `$FACTORY_SYMPTOM_FILE` on failure (or `3` on setup errors).
3. Run the campaign controller from the host:

```sh
node verifier/qa/campaign.mjs --root "$PWD" --repo shop --profile /path/to/shop-profile.json
node verifier/qa/campaign.mjs --root "$PWD" --repo shop --profile /path/to/shop-profile.json --models /path/to/shop
```

The [campaign runner](../verifier/qa/campaign.mjs) rotates up to six previously failing inputs by replay count, then favors underused capabilities and novel transitions. It falls back to earlier inputs when sampling finds nothing new. A zero `novel` count queues a coverage review. Increment a capability's integer `version` (default 1) before changing its semantics or narrowing its domain. Reports for retired versions stay on disk and leave active regression memory. Treat the seed as generator metadata and keep each workflow independent of its neighbors.

With `--models`, Codex proposes a black-box experiment. Factory runs it twice, then Antigravity receives the observed result and bounded branch excerpts, numbers and operations from the tested commit. The final plan includes the pilot and runs twice on that same commit. Inconsistent results suppress findings. The [planner](../verifier/qa/planner.mjs) allows one request per provider. Missing or invalid replies leave deterministic exploration available. Review `planning` for fallback reasons.

Run `node verifier/qa/proposals.mjs ROOT REPO list` to inspect pending suggestions. Replace `list` with `approve ID` or `dismiss ID` to record a single owner decision. Approval records a design request only. To enable it, implement and independently review a bounded adapter, its tests and versioned profile, then deploy the trusted files outside the checkout. Model output never supplies executable code.

Run `verifier/qa/semver/smoke.sh` with the Factory CLI, Git, npm and Node 24 installed to exercise the actual node-semver CLI bundled with npm in a temporary repository. The script checks version increments against an independent arithmetic model.

For automated intake only T0 and T1 repositories qualify. Adding `--draft-pr` explicitly authorizes draft delivery for those selected jobs. QA also requires `--enqueue`. Draft authorization expires one hour after each enqueue. The worker rechecks the label, open state and title/body digest for dispatched forge issues. A change that triggers security review raises risk and blocks automated delivery. Use ordinary supervised runs for sensitive changes. Never grant the builder forge credentials.

### Install a versioned QA adapter

Use Node 24 and a separately maintained, owner-reviewed adapter repository. Pin a full Git commit from a trusted channel. Factory reads the objects at that revision, ignoring local modifications and Git replacements. Its [installer](../verifier/qa/package.mjs) assembles a fresh release with host modules in `operator`, only declared probe files plus the validation engine in `holdout`, and the revision in `receipt.json`. Install outside candidate worktrees. Review host modules before executing them. The installer does not run package hooks.

The package supplies `adapter.json` with `api` equal to 1, a lowercase `name`, a three-part numeric `version`, and a `fixtures` array of filenames including executable `qa.sh`. Place modules under `qa/<name>/`. Root-level `*.test.mjs` tests import the assembled modules from `./operator/`. Keep one directory per release for rollback.

```sh
node verifier/qa/package.mjs "$ADAPTER" "$REVISION" "$RELEASE"
node --test "$RELEASE"/*.test.mjs
```

For model-authored experiments, a capability may provide `program.operations` mapping names to lists of argument rules. Each argument is a fixed choice, a bounded text string or a safe integer. Specify `program.checks` and provide validated `examples`. Programs have 2–12 instructions, a maximum of 768 bytes, at least one non-check operation and a final check. The adapter implements each operation and an independent reference model. Both host and holdout validate before execution. The generator also recombines previously observed programs. New executable primitives need a reviewed adapter release.

### Relay exploration

Install the private Relay adapter as above. Copy the contents of its `holdout` into the dedicated external Relay QA fixture directory. Keep the entire `operator` directory together on the host. Run the following in a trusted checkout.

```sh
cargo build --manifest-path "$RELAY/desktop/Cargo.toml" --locked --offline -p relay-core --bin relay-cli
install -m 700 "$RELAY/desktop/target/debug/relay-cli" "$FIXTURES/relay-cli"
node "$RELEASE"/operator/relay/rust.mjs "$RELAY" "$FIXTURES/relay-cli" > "$FIXTURES/relay-cli.json"
```

Set `RELAY` to a reviewed clean checkout and `FIXTURES` to its external QA directory. Run the setup commands on each QA host. Only approve a binary built from that exact revision. Both replays check the executable, workspace manifest, lockfile and complete core source against the private manifest. A changed build requires fresh approval. Keep the same approved binary and manifest alongside any independent host probe that uses this transport. Use a separately pinned Linux image containing `/usr/local/bin/relay-cli` for isolated verification. Put that image’s source and binary hashes in the verifier configuration under `rust`, with only the non-Rust inputs in `files`. The controller checks the sealed Rust inputs and the guest binary before testing. Keep private tests outside the image and the candidate.

```sh
factory qa relay --json
node "$RELEASE"/operator/relay/report.mjs --root "$PWD"
node "$RELEASE"/operator/relay/report.mjs --root "$PWD" --models "$RELAY"
```

The first command emits the pinned commit, verdict and both replay manifests without raw symptoms. The second runs a fresh exploratory sweep with the fixed regressions plus coverage-guided workflows, verifies both evidence digests, records per-workflow fingerprints and audits the coverage map. Adding `--models "$RELAY"` enables the two-stage experiment above. Reports live under `state/qa/relay`. Match each attempt ID to `runs/<attempt>/evidence/qa.json`. The probe drives the Rust CLI with synthetic loopback data and simulated storage. It checks chunk boundaries, interruption and retry, checksum failure, overwrite refusal, destination length and restored history, followed by generated multi-step transfer and history workflows when `FACTORY_QA_PLAN` is set. Each replay has a 24-action ceiling for fixed checks (100 when exploratory plans are supplied). A failing long name triggers a binary search for the first rejected byte length.

The reporter defaults to local findings. For an authorized private GitHub project, pass `--publish OWNER/relay` to the host reporter with authenticated GitHub CLI access. Run only one publishing controller per repository. The reporter checks the current main commit, matches generated issues by exact workflow and failure marker, matches fixed cases by marker or title, and limits Factory to five new issues per rolling 24 hours across all sweeps. A sweep can use all remaining slots. Later sweeps reconsider held findings only if both replays still reproduce them. Only catalog text and validated replay metadata enter issues. It never labels issues for automatic fixes, closes them, enqueues a repair or merges changes.

For recurring operation, invoke the reporter from a trusted scheduler with `--scheduled`. It claims one local slot per six-hour UTC window. Disable the scheduler to pause discovery. Remove the publish option to keep discovery local. If publication is interrupted, inspect the issue tracker and `publication.json` before clearing a stale `publisher.lock`. A pending intent blocks new writes until the matching marker appears or an operator verifies that no issue was created and reconciles the ledger. Rerun the sweep after a merge and review the new evidence before closing any issue.

Scheduled publishing requires `--models`. On Oracle render [the drop-in](../deploy/oracle/assessment.conf.in) with the service account home and private repository replacing `@HOME@` and `@REPO@`. Install it as `factory-relay-qa.service.d/assessment.conf`, reload systemd and inspect `systemctl show factory-relay-qa.service -p ExecStart` for both `--models` and `--assess`.

### Recurring desktop exploration

The private adapter includes the build, desktop profile, native driver, Linux container and per-user scheduler installers. Follow its README for the approved baseline and rollout. Each platform runs every six hours with fresh webviews and retains its own evidence. An unavailable device needs investigation and cannot supply a pass. Desktop sweeps remain separate from signed delivery, issue publication and qualification.

### Assess the next action

Use `node "$RELEASE"/operator/relay/report.mjs --root "$PWD" --assess-only OWNER/relay` for a fresh sweep with read-only GitHub access. On an authorized publisher add `--assess` alongside `--publish OWNER/relay`. The reporter checks the live default tip before and after routing. It derives paths from the trusted catalog. Only one matching issue marker qualifies. Fixed-case title matches require manual triage. A generated issue requires the original capability version, variant, value and ordered actions to pass on both replays. A different failure on that input leaves the original unresolved. Legacy category-only markers need manual triage.

Inspect `assessments` in the saved report for the issue, risk, signed cases and next action. These records never start agents. An open related Factory pull request waits for human review. A post-merge result requires a merge into main whose commit is in the tested history. After updating approved binaries, run a new sweep and check the specific invariant on both attempts before closing the issue.

## Supervise one GitHub bugfix

Review the issue and select the files yourself. Run from an embedded Factory installation with the repository registered and the default branch available on the forge. Preview the request first.

```sh
factory run example "Correct saved history" --issue 14 --issue-label factory-supervised \
  --issue-path ui/history.js --issue-path test/history.test.js --dry-run
```

Replace `--dry-run` with `--draft-pr` to authorize one execution. Each invocation fetches the current issue anew. The label alone grants no permission. The operator supplies exact paths and the worker checks the issue number, URL, title, body, open state, required label and one-hour deadline before work, before push and again before creating the draft. Removing the label blocks subsequent publication checks. If the issue changes after a push, inspect the remote branch before retrying.

This mode preserves the repository risk tier, forces regression-first implementation and full review, and requires strict sandboxing. Only additions and edits of ordinary non-executable files within the selected paths qualify. Security-sensitive paths require the additional approval below. The worker checks the sealed tree again on publication and recovery. Existing protected-file rules and external verification still apply. A human reviews and merges the draft. Automated dispatch retains its separate risk, budget and signed-journey requirements.

### Approve a protected Rust change

For a T2 GitHub repository with signed coverage, review the issue, its label and the current default commit. Choose one existing Rust source under `src` followed by one new Rust test under `tests`. Run the assessment locally with those exact paths.

```sh
factory assess relay --base "$BASE" --issue "$ISSUE" --label factory-supervised \
  --path "$SOURCE" --path "$TEST"
```

Check the route, required cases and paths. Only after an operator approves the scope, set `DIGEST` to the returned `approval`. This digest identifies the reviewed inputs. It is public data and grants no access by itself. Keep controller access restricted to trusted operators.

```sh
factory run relay "Fix the reported defect and add a regression" \
  --issue "$ISSUE" --issue-label factory-supervised --issue-path "$SOURCE" --issue-path "$TEST" \
  --approve-scope "$DIGEST" --builder codex --reviewer-cli antigravity \
  --max-repairs 1 --max-review-fixes 1 --draft-pr --dry-run
```

Remove only `--dry-run` to start the authorized run. The controller claims each digest once under `state/supervision`. Inspect the recorded run ID on interruption. Resume that run only after reviewing its evidence and any new binary approvals. Changing the title, body, base or file list invalidates the digest. Both the source edit and the new regression must be in the sealed tree. The one-hour deadline applies to resumed runs too. Keep the [device approvals](relay-devices.md) and Linux image pinned to reviewed inputs. An unapproved candidate cannot pass the external checks.

## Configure independent verification

Automated drafts require signed journeys. Manual draft runs require an actual passing external holdout even without a journey catalog. A skipped holdout can still support a local diagnostic run. Inspect the latest verification attempt before using results. All required gates must pass on the same plan and tree.

Use one existing feature map, either JSON or TOML. A minimal JSON map is shown below.

```json
{"flows":[{"name":"Checkout","paths":["src/**"],"checks":["orders"]}]}
```

Add these fields to the version 1 policy, replacing the placeholder with 64 hexadecimal characters encoding the verifier's raw Ed25519 public key.

```json
{
  "suite": "orders-v1",
  "verifier_key": "<public-key-hex>",
  "required": ["orders"],
  "journeys": [
    {
      "id": "orders",
      "flow": "Checkout",
      "entries": ["button"],
      "variants": ["retry", "cancel"],
      "profiles": ["browser"],
      "depends_on": []
    }
  ]
}
```

A case ID has the form `journey/orders/button/retry/browser`. Every flow must have a journey. Mandatory journeys run even for unmapped changes. A matching path adds the linked journeys and their dependencies. Repairs retain prior required cases within the run. The maximum is 256 cases. Replace raw test descriptions with opaque public IDs when the behavior is confidential.

The trusted `run.sh` bridge receives `FACTORY_CHALLENGE` as an exact JSON string. Send it through an authorized local relay to an independent controller. Put the resulting body in `FACTORY_EVIDENCE_DIR/attestation.json` and the raw 64-byte signature in `attestation.sig`. Exit zero only after success. Treat missing or invalid responses as infrastructure errors. Keep keys, private tests and provisioning credentials outside both the candidate and holdout sandbox. Never sign an answer supplied by the candidate. Signed final failures do not feed repair prompts.

Copy [holdout.mjs](../verifier/holdout.mjs), [relay.mjs](../verifier/relay.mjs) and [controller.mjs](../verifier/controller.mjs) into the trusted external fixture directory without any tests or credentials. Use a current Node runtime with built-in fetch. For a relay reachable on the holdout's loopback interface, the bridge can use this script.

```sh
#!/bin/sh
exec node "$(dirname "$0")/holdout.mjs" 14667
```

On the verifier host, register the [relay handler](../verifier/relay.mjs) with a private HTTP listener. Keep it isolated from builders. Use an authenticated tunnel if the listener lives on another host. Check loopback reachability from the sandbox before enabling delivery. An isolated network namespace can have its own loopback interface.

```js
const authorizeOnce = authorizeAttempt({ stateDir: approvalDirectory, lookup })
const listener = handler({ authorizeOnce, suite, privateKey, stateDir: slotDirectory })
```

Supply a trusted `lookup(runId)` that verifies the active lease and repository and returns the independently approved `{ attemptId, expiresAt, plan, cases, suite }`. Use a globally unique attempt ID, Unix milliseconds for expiry and the same sorted case IDs as the plan. Never derive approval from the request body. All replicas must share durable storage with exclusive file creation. Each approval is consumed before evaluation, even on failure. A retry needs a new approval. The listener returns only signed success or a generic error.

The [controller module](../verifier/controller.mjs) exports `verify(raw, { suite, privateKey, stateDir, timeoutMs })`. It returns two buffers named `body` and `signature`. Run it on the verifier side with the original bytes, a trusted Node Ed25519 KeyObject and a private persistent lock directory. The controller depends on independently provisioned services.

- `suite.version` identifies the approved test suite. `suite.resolveArtifact(tree)` must resolve the tree through a trusted build service and return the matching tree and artifact SHA-256. Bind resolution to the authorized repository and run in your relay.
- `suite.tests` maps public case IDs to private asynchronous checks. Return true only after the intended user action and final outcome are observed. Tests receive a guest handle and cancellation signal.
- `suite.profiles` maps profile IDs to [managed browser, device or generic guest adapters](../verifier/profiles.mjs). Supply a trusted host with acquire, inspect, seed, release and isClean operations. The inspector returns nonce, tree, image digest, artifact digest and readiness independently of application code. Bind the guest to the requested image and restrict network access to test services.
- Browser adapters accept a compatible Playwright browser type and an isolated remote browser endpoint. Device adapters accept a WebDriver session factory and trusted host-provided options. Use the generic profile to connect a VM guest client.
- A timeout or failed reset leaves a lock. Confirm guest shutdown, remove residual data and verify that no active lease owns the slot before clearing it. Controllers sharing a slot must share lock storage.

For Relay, see [native device setup and approval](relay-devices.md). The local controller supports a Linux container host and a reserved macOS and Windows pair. Other applications supply their own trusted profiles and private checks.

## Inspect and recover

```sh
factory proof <run-id> --json
factory resume <run-id>
```

The worker writes a separate attempt record under the run directory, then includes completed attempts in the Proof Packet. The console inspector shows gate failures. Old packets deserialize without authorizing publication. A local delivery journal allows resume on the same worker to adopt a matching open draft. A changed base, conflicting branch, closed request or uncertain creation outcome stops delivery. Check the forge before taking further action. Never delete a journal to retry an uncertain write. Cross-machine journal transfer is not implemented. Merge remains an explicit owner decision.

## Review recurring Relay incidents

Use Node 24 on the trusted host. Run the adapter report generator after a QA sweep. It reads local evidence and the local Factory database. It never calls a model, publishes an issue, alters a check or adds text to a prompt.

```sh
node "$RELEASE"/operator/relay/improve.mjs --root "$PWD"
```

Read `state/improvement/relay/latest.json`. The generator keeps dated snapshots alongside it. It verifies the two evidence files against each QA report, counts consecutive failures once across revisions and ignores flaky results. A passing observation on a different revision closes an episode. Three independent failures of the same contract produce one review proposal with reproduction steps, expected behavior and a diagnostic. A damaged replay fails generation and preserves the last valid snapshot. Keep the original reports and evidence together with their timestamps.

Local mode also groups completed Relay BLOCK findings by file, normalized title and issue identity, falling back to task text when no issue exists. To capture a rejection without a reviewer finding, add a row with `repo` set to `relay`, a completed `run` UUID, relative `path` and short `category` to the optional `corrections.json` array beside the report. Regenerate to obtain the incident ID. Owner and reviewer observations need confirmation before they count. Keep private test details out of corrections and resolutions.

Record owner decisions in a private `decisions.json` array beside the report. Replace the example incident with its ID from the report.

```json
[{
  "repo": "relay", "id": "decision-1", "incident": "replace-with-incident-id",
  "category": "filename", "decision": "confirm", "destination": "contract",
  "owner": "maintainer", "reviewOn": "2027-06-01",
  "resolution": "Exercise valid destination lengths through the shared receive path."
}]
```

Use `confirm` for verified findings, `dismiss` for false positives, `nominate` for an exceptional single incident and `retire` when a check covers it. Append a replacement decision with a new ID and `supersedes` set to the preceding decision ID. Choose one destination from `contract`, `adapter`, `playbook`, `design` or `backlog`. Backlog entries stay out of proposals. Inspect `reviewDue` for outstanding decisions. Review proposals separately, test accepted and rejected examples, audit the baseline and obtain owner approval before changing protected policy.

### Weekly Oracle report

Install the [service](../deploy/oracle/factory-relay-improvement@.service) and [timer](../deploy/oracle/factory-relay-improvement@.timer) in the system unit directory. The instance name is the non-root QA login under `/home`. Under its `.local/share/relay-qa` directory, provide Node 24 at `runtime/bin/node`, the installed adapter host modules in `operator`, and the QA root at `controller`. Create `controller/state/improvement/relay` with mode 0700 for that user. Reload systemd, start the service for a smoke test and enable the timer with `--now`. It runs Monday at 01:00 UTC with a persistent catch-up after downtime. Disable the timer with `--now` to pause. The service uses `--qa-only` and an isolated network. It can only see the mounted QA inputs, runtime, operator code and report directory under the home tree. It does not aggregate remote coordinator reviews.

## Improve guidance

Compaction counts a recurring finding once per distinct run. Review proposed policy changes separately. For lessons that cannot be enforced in code, add a `guidance` list to the protected policy. Each entry has an ID, blueprint, evidence run UUIDs, owner, expiry date, text and optional retired flag. The builder receives up to eight active matching entries of up to 512 bytes each. Retire advice after encoding it in a check. Replacements may name a retired lesson of the same blueprint in `supersedes`. Keep that history in the approved policy. Duplicate evidence, missing predecessors, forks and cycles fail validation.

Use `factory evaluate experiment.json` to compare recorded runs in the local database. Set `minimum_wins` to a positive integer and supply a `pairs` array. Each pair contains baseline and candidate run UUIDs and a boolean control flag. Include a target and an unrelated control. Use identical requests, routing, base and budgets in clean environments. No publication or unsafe execution is allowed. Missing or inconsistent verification attempts, unavailable gates, infrastructure errors and failed controls prevent qualification. Use different task text for controls and targets. Only a measured failure followed by a verified pass can earn a win. A regression rejects the proposal. A positive verdict permits human review only. Operators still have to prepare the two variants and run the experiment.

Run `node --test verifier/*.test.mjs` in addition to workspace verification. The [duplicate-order drill](../verifier/orders.test.mjs) starts a disposable loopback HTTP service. A debounced button passes the double-click check while direct retries and concurrent requests still duplicate orders. The corrected service must also reject conflicting payloads and accept distinct keys before signing. This public fixture demonstrates the mechanism. Keep production variants on the private verifier.
