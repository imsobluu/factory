# Factory Architecture & Workspace Specification

`factory` is a single-binary Rust Software Factory designed for both **zero-daemon local execution** and **multi-machine Coordinator/Worker fleets** across intermittently online macOS, Linux, and Windows machines.

## 1. Fleet Context

- **Always-on Coordinator + Worker:** Linux `arm64` host running `factory server` + `factory worker`.
- **Intermittent Workstation Workers:** macOS `arm64`, Linux `x86_64` (including WSL2), and Windows `x86_64` machines that sleep and reconnect cleanly via pull-based leases.

Because fleet nodes are cross-OS and sleep intermittently, the architecture requires:
1. **Single static Rust binary** (`factory`) with zero runtime dependencies.
2. **Pull-based workers + TTL heartbeat leases** (no local PID assumptions).
3. **Transport-agnostic HTTP/SSE/WS** Coordinator ↔ Worker protocol with bearer auth (works over LAN, Tailscale, SSH tunnels, reverse proxies, or T3 linked environments).
4. **Capability-tag routing** (`os:macos`, `os:linux`, `os:windows`, `arch:arm64`, `rust`, `node`, `python`, `playwright`, `heavy-rust`).

## 2. Acyclic Cargo Workspace Layout

```text
Cargo.toml
crates/
  factory-core/     # Domain models, enums, Blueprint DAG definitions, config loader, traits, schemas (NO heavy IO)
  factory-store/    # Durable StateStore (bundled rusqlite WAL + TTL leases, content-addressed turns/artifacts/findings/dedupe)
  factory-sandbox/  # Fail-closed OS sandboxes (macOS Seatbelt, Linux bwrap, Windows restricted/job), CoW hydration, process-group reaping
  factory-proxy/    # Host/Coordinator Axum LLM + Scoped MCP Gateway (zero sandbox API keys, exact token/USD metering, budget caps)
  factory-verify/   # Tree-SHA sealing, expanded anti-tamper, gitleaks, stack runner, external holdouts, cross-model JSON review, SHA-pinned land
  factory-worker/   # Blueprint DAG executor (bugfix repro-first, feature, security, gc, compact) + local/remote worker loop
  factory-server/   # Coordinator Axum server: job queue, capability router, lease reaper, intake webhooks, hunt/compact triggers, embedded Proof UI
  factory-cli/      # Unified clap CLI binary (`factory`) — embedded local mode + remote server/worker mode
apps/web/           # Operator Console (React + Vite, built assets embedded into factory-server)
config/
  gitleaks-public.toml
  gitleaks-private.toml
```

### Dependency Rules (Strictly Acyclic)
- `factory-core` depends ONLY on lightweight serialization/utility crates (`serde`, `serde_json`, `toml`, `thiserror`, `chrono`, `uuid`, `sha2`, `globset`).
- `factory-store` depends on `factory-core` + `rusqlite` (with `bundled` feature).
- `factory-sandbox` depends on `factory-core` + `tokio`.
- `factory-proxy` depends on `factory-core` + `factory-store` + `axum` + `reqwest` + `tokio`.
- `factory-verify` depends on `factory-core` + `factory-store` + `factory-sandbox` + `tokio`.
- `factory-worker` depends on `factory-core` + `factory-store` + `factory-sandbox` + `factory-proxy` + `factory-verify` + `reqwest` + `tokio`.
- `factory-server` depends on `factory-core` + `factory-store` + `factory-proxy` + `axum` + `tokio`.
- `factory-cli` composes the server, worker, verification, sandbox, store and core crates with `clap`.

## 3. Core Domain Contracts (`factory-core`)

### Blueprints (`BlueprintKind`)
- `Bugfix`: `Hydrate -> Repro (agent writes failing test; deterministic gate asserts FAIL on base_sha) -> Implement (fresh context) -> Verify -> Holdout -> Seal -> Review -> Commit/DraftPr`
- `Feature`: `Hydrate -> Implement (Feature Map aware) -> Verify -> Holdout -> Seal -> Review -> Commit/DraftPr`
- `Security`: `Hydrate -> ExploitPoc (agent writes failing PoC; deterministic gate asserts FAIL on base_sha) -> Patch (fresh context) -> Verify -> Holdout -> Seal -> Review -> Commit/DraftPr`
- `Gc`: `Hydrate -> DriftScan -> MinimalFix -> Verify -> Seal -> Review -> Commit/DraftPr`
- `Compact`: `AnalyzeRecurringFindings -> GenerateLinterRule -> Verify -> Seal -> Review -> Commit/DraftPr`

### Risk Tiers (`RiskTier`)
- `T0`: Low-risk maintenance/GC/docs (eligible for future policy auto-merge once trust earned; default still never auto-merges).
- `T1`: Standard feature/bugfix — Proof-Packet review + explicit `factory land`.
- `T2`: Security-critical, auth, finance, DB migrations, or factory/policy files — mandatory deep human review + explicit `factory land`.

### Run Status & Phase (`RunStatus`, `RunPhase`)
- `RunStatus`: `Queued`, `Running`, `Pass`, `Block`, `FailVerify`, `FailRepro`, `FailTreeMutated`, `FailBranchDrift`, `NoChanges`, `InfraError`, `Interrupted`, `Error`, `BudgetExceeded`.
- `RunPhase`: `Queued`, `WorktreeReady`, `Hydrating`, `Reproducing`, `Building`, `Verifying`, `Repairing`, `Holdout`, `Reviewing`, `ReviewFixing`, `Sealing`, `Committed`, `PrOpened`, `Done`, `Failed`.

### Proof Packet (`ProofPacket`)

The optional `verification_attempts` array retains per-candidate results. Each attempt has an ID, versioned plan, SHA-256 digest of the serialized plan, gate outcomes keyed by gate ID and publication blockers. Plan identity includes run, pinned base, candidate tree, policy digest and required gate set. Missing attempts are historical only. Draft completion requires passing evidence, matching summaries, commit and request URL. Risk may increase during verification. See the [pilot protocol](docs/verified-delivery.md) for signed cases and exit handling.

Serialized as `proof-packet.json` and served by `/api/v1/runs/:run_id/proof`:
- `run_id`, `repo`, `blueprint`, `risk_tier`, `status`, `branch`, `base_sha`, `verified_tree_sha`, `commit_sha`, `pr_url`
- `repro`: `{ required: bool, base_failed: Option<bool>, patched_passed: Option<bool>, test_command: Option<String>, excerpt: Option<String> }`
- `verify`: `{ ok: bool, mode: String, tamper_ok: bool, secrets_ok: bool, steps: Vec<StepSummary> }`
- `holdout`: `{ ok: bool, skipped: bool, infra_error: bool, status: String, duration_ms: u64, symptom_summary: Option<String>, evidence: Vec<EvidenceItem> }`
- `review`: `{ ok: bool, results: Vec<ReviewerSummary> }`
- `cost`: `{ total_usd: f64, input_tokens: u64, output_tokens: u64, budget_usd: Option<f64> }`
- `diff_stat`: `String`

## 4. Hard Invariants (NEVER Regress)

1. **Non-destructive by default:** Never push or open PR/MR unless `--draft-pr` is explicitly set. Never auto-merge during `run`/`fleet`/`gate`/`watch`/`hunt`; landing happens only via explicit `factory land`. Never invoke `gh` on repos with `host = "gitlab"`.
2. **Fail-closed sandboxing:** On macOS use deny-default-write Seatbelt (`sandbox-exec`), on Linux use `bwrap` (`bubblewrap`), on Windows enforce restricted Job Object / explicit policy. NEVER silently fall back to unsandboxed execution when `sandbox_mode = "strict"` (error out unless `--unsafe-no-sandbox` is passed).
3. **Zero ambient secrets in sandboxes:** Strip host tokens (`GH_TOKEN`, `GITLAB_TOKEN`, `SSH_AUTH_SOCK`, `*_SECRET*`, `*_TOKEN`, `*_API_KEY`, `*_PASSWORD`, `*_PRIVATE_KEY`). Deny reads on `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.config/{gh,glab-cli,gcloud}`, `~/.kube`, holdouts, `factory/{state,runs}`, and sibling repo `.env*`/`.secrets*`/`credentials/`. Deny reads on host provider profiles and writes on `.git`, `gitCommonDir` and the live factory root.
4. **Host-side Proxy:** When `proxy.enabled = true`, bind a local `axum` proxy on `127.0.0.1:<ephemeral>`, give the sandbox only a per-run nonce token + `OPENAI_BASE_URL` / `ANTHROPIC_BASE_URL`, inject real upstream keys *only* at the coordinator relay, record exact usage/USD to SQLite for *every* builder and reviewer turn, enforce `max_budget_usd` across both Codex and Claude, and restrict sandbox network egress when proxy mode is active.
5. **Expanded anti-tamper + tree sealing:** Before verify, check `scripts/verify.sh` AND protected repo check configs (`tsconfig.json`, `ruff.toml`, `clippy.toml`, `.gitleaks.toml`, `.gitleaksignore`, `package.json` verify/test/lint/typecheck scripts) against `base_sha` unless `--allow-config-edit` is explicitly set. Seal git tree SHA via temporary `GIT_INDEX_FILE` + `git write-tree` before verify, confirm unchanged after verify+holdout, before commit, after `git add -A`, and at `HEAD^{tree}` after commit.
6. **Secret scanning:** Always run `gitleaks` with `--redact --no-banner --no-color --ignore-gitleaks-allow --gitleaks-ignore-path /dev/null` using trusted repo/global policies, cache clean commit history scans in SQLite `check_cache`, and block forbidden extensions (`.db`, `.sqlite*`, `.log`, `.pem`, `.p12`, `.pfx`, `.key`, `.mobileprovision`, `.env.*` except `.env.{example,sample,template}`).
7. **External holdouts + sanitized symptoms:** External holdouts live outside target repos and are read-denied to builders. The holdout sandbox can read its own repository’s fixtures and write the candidate, its evidence and temporary files, with loopback-only networking. Exit codes: `0` = PASS, `77` = SKIPPED stub, `3` = INFRA_ERROR, other non-zero = FAIL. Pass `FACTORY_REPO_NAME`, `FACTORY_REPO_DIR`, `FACTORY_ROOT`, `FACTORY_EVIDENCE_DIR`, `FACTORY_SYMPTOM_FILE`, `FACTORY_PORT_BASE`, and (for discovery `--plan-json`) `FACTORY_QA_PLAN`. If `FACTORY_SYMPTOM_FILE` exists on failure, feed *only* that sanitized file (not raw holdout stdout/internals) into repair prompts.
8. **Stateless cross-model review gate:** Read-only (`codex exec -s read-only --output-schema` / `claude -p --setting-sources user --restricted --tools "Read,Grep,Glob" --strict-mcp-config --json-schema`), opposite CLI from builder when `cross_model_diversity = true`, reject malformed JSON and Claude `is_error = true` envelopes (zero regex fallback in structured mode), force `BLOCK` if any finding has `severity = "BLOCK"`.
9. **Process-group safety & hydration:** Spawn subprocesses in detached process groups and reap the full group (`SIGTERM -> SIGKILL`) on timeout/cancel. Never APFS-clone Python `.venv` (recreate via `uv sync --frozen --offline`). Use `cp -cR` on macOS APFS and `cp --reflink=auto` on Linux.
10. **Safe landing:** `factory land` pins exact remote head SHA (`--match-head-commit` / `--sha`), verifies remote `MERGED` confirmation before deleting clean local worktrees/branches, and fast-forwards the local default branch.

## 5. Coordinator HTTP / SSE API Contract (`factory-server` <-> `apps/web/` & `factory-worker`)

All `/api/v1/*` routes return JSON. Optional bearer auth (`FACTORY_SERVER_TOKEN`) protects mutating/worker endpoints when bound non-locally.

- `GET  /` — Embedded `apps/web/dist/index.html`
- `GET  /assets/styles.css` — Embedded `apps/web/dist/assets/styles.css`
- `GET  /assets/app.js` — Embedded `apps/web/dist/assets/app.js`
- `GET  /api/v1/health` — `{ ok, version, mode, uptime_sec, db_backend }`
- `GET  /api/v1/status` — `{ repos: [...], active_runs: N, queued_runs: N, workers_online: N }`
- `GET  /api/v1/providers` — List connection summaries from Settings without credentials.
- `GET  /api/v1/limits` — Return `provider_instances` with optional subscription windows or relay rates, plus active budgets and recent spend.
- `POST /api/v1/limits/refresh` — Refresh enabled OAuth connections directly on the coordinator.
- `GET  /api/v1/usage` — Report transcript usage for current connections. The optional `account` filter uses `<provider>:coord:<instance-id>`.
- `GET  /api/v1/workers` — List registered fleet devices & live worker heartbeats (`worker_id`, `label`, `os`, `arch`, `tags`, `status`: `online|stale|offline`, `active_run_id`, `last_heartbeat_at`, `t3_environment_id`)
- `POST /api/v1/workers/register` — Register/update worker capabilities
- `POST /api/v1/workers/:worker_id/heartbeat` — Renew worker presence + active run TTL lease
- `POST /api/v1/workers/:worker_id/claim` — Atomically claim next queued run matching worker tags & build slots
- `GET  /api/v1/runs?repo=&status=&limit=` — Paginated run list
- `POST /api/v1/runs/{run_id}/delivery` — Requires a current lease and draft authorization. Send `lease` and `action` with `"inspect"`, `{"prepare": <proof>}` or `{"request": {"commit": "<sha>"}}`. Returns the immutable proof and a one-way `requested` flag, or null before preparation. Conflicts, stale leases, paused automation and expired approvals fail closed.
- `POST /api/v1/runs` — Enqueue a new run (`repo`, `task`, `blueprint`, `issue`, `risk_tier`, `builder`, `draft_pr`, `required_tags`)
- `GET  /api/v1/runs/:run_id` — Full run record + events + turns + findings
- `GET  /api/v1/runs/:run_id/proof` — Structured `ProofPacket` JSON
- `GET  /api/v1/runs/:run_id/evidence/:filename` — Safe non-symlink evidence image/artifact streaming
- `POST /api/v1/runs/:run_id/turns` — Record a completed turn and findings under its lease. Exact replays return the current cumulative usage. A lost lease returns 409.
- `POST /api/v1/runs/:run_id/events` — Worker appends run event / checkpoint update
- `POST /api/v1/runs/:run_id/complete` — Worker submits final status, proof packet, turns, findings
- `POST /api/v1/runs/:run_id/cancel` — Request cancellation
- `GET  /api/v1/stats?repo=&days=30` — Pass rate, pass@1, avg repairs, cost breakdown, reviewer block rates, top recurring `BLOCK` findings (candidates for `factory compact` linter rules)
- `GET  /api/v1/findings?repo=&severity=BLOCK&limit=50` — Recurring structured findings for Inverse-Pyramid compaction
- `POST /api/v1/intake/:source` — Webhook ingestion (`sentry`, `coolify`, `github`, `gitlab`, `generic`): computes fingerprint, deduplicates against `intake_dedupe`, scores actionability, optionally queues a `Bugfix` run
- `GET  /api/v1/events/stream` — Server-Sent Events (SSE) live stream of run state changes, worker heartbeats, and intake events for the Operator UI

### Worker configuration catalog

The Coordinator checks `factory.toml` and `factory.local.toml` once per second
and adopts valid changes without restarting or clearing leases. Listener settings
take effect at process startup. Write updates with an atomic rename so readers
see a complete file.

`GET /api/v1/config` uses the Coordinator API's bearer authentication and
returns schema-versioned TOML from the shared `factory.toml`. Its quoted
`ETag` is the SHA-256 of the response bytes. A matching `If-None-Match` returns
`304`. Coordinator-local overrides are excluded.

Heartbeat responses advertise `config_sha256`. Claim responses carry
`X-Factory-Config-Sha256`, including on `204`. A worker may send its accepted
`config_sha256` with a claim. A stale digest returns `204` without acquiring a
lease.

Workers validate the digest and schema before applying their own
`factory.local.toml`, which they check on each poll. Repository definitions,
review settings, the default builder, and machine-local proxy, sandbox,
hydration, build-slot, and holdout settings come from the worker’s startup
configuration and local overrides. A repository must be configured locally
before the worker can execute its claims. Subsequent claims use the merged
catalog and updated registration. A worker absent from the effective fleet
registers with a concurrency limit of one. Active attempts keep their starting
configuration and continue renewing their leases. A failed refresh retains the
last accepted configuration and pauses new claims until a catalog can be applied.
