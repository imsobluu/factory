# Architecture

`factory` is a single-binary Rust workspace that executes typed AI engineering Blueprints in isolated Git worktrees, enforces fail-closed OS sandboxing and host-side API proxying, verifies output via sealed trees and external holdouts, and exposes a Coordinator HTTP/SSE control plane with an embedded Proof-Packet Operator Console.

For detailed schemas, endpoint specifications, and configuration contracts, see [`SPEC.md`](SPEC.md).

## System Execution & Fleet Topology

```mermaid
flowchart TD
    subgraph Intake["1. Intake & Control"]
        CLI["factory CLI (Local or --server)"]
        UI["Embedded Proof-Packet UI (apps/web/)"]
        Hooks["Webhooks (Sentry / Coolify / GitHub / GitLab)"]
    end

    subgraph Coord["2. Coordinator & Durable Store"]
        Server["factory-server (Axum HTTP + SSE + Bearer Auth)"]
        Store["factory-store (Bundled SQLite WAL + TTL Leases)"]
        Reaper["Background TTL Lease Reaper"]
    end

    subgraph Exec["3. Worker & Blueprint Engine (Local or Pull-Worker)"]
        Worker["factory-worker (Bugfix / Feature / Security / Gc / Compact)"]
        Proxy["factory-proxy (Zero-Secret LLM Router + <=15-Tool MCP)"]
        Sandbox["factory-sandbox (macOS Seatbelt / Linux bwrap / Windows Fail-Closed)"]
    end

    subgraph Gate["4. Sealed Verification & Landing"]
        Verify["factory-verify (Anti-Tamper, Redacted Gitleaks, Polyglot Stacks)"]
        Holdout["Sandboxed External Holdout (0/77/3 + FACTORY_SYMPTOM_FILE)"]
        Review["Stateless Cross-Model JSON Review (codex <-> claude)"]
        Land["Explicit SHA-Pinned Landing (gh / glab)"]
    end

    CLI --> Server
    CLI -. "Zero-daemon local mode" .-> Worker
    UI <--> Server
    Hooks --> Server
    Server <--> Store
    Reaper <--> Store
    Worker <-->|"Register / Heartbeat / Claim / Turns / Complete"| Server
    Worker <--> Proxy
    Worker --> Sandbox
    Sandbox <-->|"ProxyOnly Loopback + Nonce"| Proxy
    Worker --> Verify
    Verify --> Holdout
    Holdout --> Review
    Review -->|"Sealed Tree Commit / Optional --draft-pr"| Land
```

## Acyclic Crate Dependency Graph

```mermaid
flowchart LR
    CLI["factory-cli"]
    Server["factory-server"]
    Worker["factory-worker"]
    Verify["factory-verify"]
    Proxy["factory-proxy"]
    Sandbox["factory-sandbox"]
    Store["factory-store"]
    Core["factory-core"]
    UI["apps/web (embedded bundle)"]

    CLI --> Server
    CLI --> Worker
    CLI --> Verify
    CLI --> Sandbox
    CLI --> Store
    CLI --> Core
    Server --> Proxy
    Server --> Store
    Server --> Core
    Server --> UI
    Worker --> Verify
    Worker --> Proxy
    Worker --> Sandbox
    Worker --> Store
    Worker --> Core
    Verify --> Sandbox
    Verify --> Store
    Verify --> Core
    Proxy --> Store
    Proxy --> Core
    Sandbox --> Core
    Store --> Core
```

## Core Subsystems

### 1. Domain Contracts & Blueprints (`crates/factory-core`)
- Loads `factory.toml` with deep-merged `factory.local.toml` overrides and resolves repository targets by explicit name, canonical Git root, managed worktree layout, or `remote_pattern`.
- Defines exhaustive enums (`BlueprintKind`, `BlueprintStep`, `RunStatus`, `RunPhase`, `RiskTier`, `SandboxMode`, `ReviewRole`, `ReviewVerdict`) and typed contracts (`StateStore`, `SandboxBackend`, `ProofPacket`, `FeatureMap`).
- Parses structured reviewer responses strictly against `review.schema.json` (rejecting Claude `is_error = true` envelopes and forcing `BLOCK` whenever any `BLOCK` finding is present).

### 2. Durable SQLite WAL Store (`crates/factory-store`)
- Bundled `rusqlite` in WAL mode (`busy_timeout = 5000`, `foreign_keys = ON`, schema version guard).
- Tracks `runs`, `run_events`, `turns`, `findings`, content-addressed `artifacts`, `check_cache` (for clean `gitleaks` commit history passes), `workers`, `intake_dedupe`, and TTL `leases` (`worker_id`, `token`, `expires_at`).
- Performs job claiming (`claim_next_run`) and run completion (`complete_run_with_turns`) atomically inside `BEGIN IMMEDIATE` transactions with lease fencing so stale or reaped workers cannot mutate completed runs.

### 3. Fail-Closed Isolation & Hydration (`crates/factory-sandbox`)
- **macOS (`MacOsSeatbeltBackend`):** Deny-default-write Seatbelt profile with path-depth rule sorting, `.env*` secret masking (including `.envrc`, allowing only `.env.{example,sample,template}`), Cargo credential/config protection, host provider profile isolation, and `ProxyOnly` loopback-only network egress.
- **Linux (`LinuxBwrapBackend`):** Starts from an empty root (no `--ro-bind / /`), mounts only minimal OS/toolchain directories and the active worktree, masks secrets, and fails closed if `bwrap` or requested network policy is unsupported.
- **Windows (`WindowsRestrictedBackend`):** Fails closed in `strict` mode (`SandboxError::Unavailable`) until a native restricted/AppContainer backend is wired.
- **Hydration & Process Control:** Clones `target/` and `node_modules/` via CoW (`cp -cR` on APFS, `cp --reflink=auto` on Linux), runs `uv sync --frozen --offline` and `pnpm install --frozen-lockfile --prefer-offline --ignore-scripts` strictly inside the sandbox with `SandboxNetwork::Denied` (never cloning Python `.venv`), throttles heavy/light builds with `BuildSemaphore`, and reaps process groups plus `setsid` descendants on timeout or cancellation.

### 4. Host-Side Zero-Secret Gateway (`crates/factory-proxy`)
- Binds `127.0.0.1:<ephemeral>` outside the sandbox and issues a per-run nonce token (`constant_time_eq` auth).
- Strips client auth, disables HTTP redirects (`redirect::Policy::none()`), enforces a strict inference method/path allowlist (`403` on `/v1/files`, `DELETE`, etc.), relays scoped requests to the coordinator for provider key injection, forces OpenAI streaming usage reporting (`stream_options.include_usage = true`), atomically reserves in-flight budget slices before forwarding, and meters exact token/USD usage for both OpenAI and Anthropic (including SSE streams).
- Serves a Blueprint-scoped JSON-RPC 2.0 MCP endpoint (`POST /mcp`) capped at `max_mcp_tools` (`<= 15`), rejecting disallowed tools with `-32003`.

### 5. Verification, Holdouts, Review & Landing (`crates/factory-verify`)
- **Tree-SHA Sealing:** Computes the candidate Git tree SHA via a temporary `GIT_INDEX_FILE` + `git write-tree` before verify, checks invariance after verify/holdout/review/stage/`HEAD^{tree}`, and builds commits from the sealed tree object.
- **Expanded Anti-Tamper Guard:** Compares `scripts/verify.sh`, `.gitleaks.*`, `.claude/**`, `.codex/**`, `.mcp.json`, linter/compiler configs, and `package.json` test/lint/typecheck/build + `pre*`/`post*` lifecycle scripts against `base_sha`.
- **Sandboxed External Holdouts:** Resolves `<holdouts_dir>/<repo>/run.sh` (rejecting in-repo scripts), executes inside `SandboxBackend` with loopback-only networking, handles `0` (PASS) / `77` (SKIP) / `3` (INFRA_ERROR) exit codes, collects non-symlink evidence, and feeds only sanitized `FACTORY_SYMPTOM_FILE` summaries into repair prompts.
- **Cross-Model Review & Landing:** Runs parallel read-only reviewers (with `--setting-sources user` for Claude) routing opposite CLIs (`codex` <-> `claude`), and lands PRs/MRs via explicit `factory land` pinned to the exact remote head SHA (`gh` on GitHub, `glab` on GitLab).

### 6. Blueprint Execution & Coordinator Server (`crates/factory-worker`, `crates/factory-server`, `apps/web/`)
- `factory-worker` drives fresh-context Blueprint phases (including mandatory base-fail repro verification for `bugfix` and `security`), skips hydration on resumed or modified worktrees, flushes turns incrementally to `POST /api/v1/runs/:id/turns`, and inherits prior acknowledged spend across lease reassignments.
- `factory-server` exposes `/api/v1/*` and `/api/v1/events/stream` SSE with bearer auth, security headers (`CSP`, `X-Frame-Options: DENY`, `nosniff`), symlink/inode-verified evidence streaming, deduped webhook intake (`POST /api/v1/intake/:source`), a background TTL lease reaper, and the web console built from `apps/web/`.

### 7. Managed provider connections
- **Settings → Providers** owns account selection, OAuth renewal and API keys. Each builder and reviewer uses an isolated OAuth session or a scoped relay grant. Local commands use a temporary loopback listener backed by the same connection store. A standalone review grant expires when its command ends.
- The coordinator polls enabled OAuth connections every five minutes, including idle accounts. Managed turns can supply newer quota windows. API key limits come from relay response headers.
- Usage joins transcript metrics to the recorded turn and its current provider connection. Removing a connection removes it from Usage while retaining run history and budget accounting.


## Verified delivery pilot

Local discovery and labeled issue dispatch use coordinator SQLite intake deduplication. A worker reads policy from the pinned base, analyzes candidate Git blobs and evaluates critical mutations in separate sandboxed checkouts. The [trusted verifier controller](verifier/controller.mjs) runs outside Factory's builder environment. A deployment-specific relay connects external holdouts to it. The worker validates the signed case set before recording publication evidence. The operator owns the [deployment and recovery workflow](docs/verified-delivery.md). The native worker remains the execution backend.

The coordinator stores a verified delivery intent per remote draft run in SQLite. Only a live lease can reserve the forge request. Replacement workers reconcile against the pushed commit and the forge before completing the run. Local supervised runs keep their file journal.

Factory owns the issue-to-draft lifecycle. Application repositories supply protected contracts. Separately reviewed adapters own application drivers, device provisioning and operating instructions. The local signing service accepts a trusted profile factory and checks the approved case set, ticket, baseline and verifier identity. Exploratory reports can inform intake but cannot authorize publication or substitute for a signed candidate result. See the [release scope and exit criteria](docs/software-factory-plan.md).
