# Factory

A single-binary Rust software factory for running AI coding agents in isolated worktrees, verifying changes behind fail-closed sandboxes and external holdouts, and assembling auditable **Proof Packets**.

The [current release goal](docs/software-factory-plan.md) is one authorized issue, one verified draft and a human merge decision.

Factory runs zero-daemon locally, serves a live Coordinator HTTP/SSE API with an embedded Operator Console, or dispatches capability-tagged jobs across macOS, Linux, and Windows pull workers.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/console-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/console-light.svg">
    <img src="docs/screenshots/console-dark.svg" alt="Factory Operator & Proof-Packet Console" width="100%">
  </picture>
</p>

<table>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/proof-packet.svg" alt="Proof Packet Inspector" width="100%"><br>
      <sub><b>1-Page Proof Packet</b> — repro gate before/after, tamper &amp; secret checks, holdout evidence, reviewer verdicts, and sealed tree SHA</sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/fleet-workers.svg" alt="Fleet Devices and Capability Routing" width="100%"><br>
      <sub><b>Fleet &amp; Capability Routing</b> — live OS/arch workers, TTL heartbeat leases, and automatic re-queuing for sleeping laptops</sub>
    </td>
  </tr>
  <tr>
    <td align="center" width="50%">
      <img src="docs/screenshots/compaction.svg" alt="Inverse-Pyramid Compaction Panel" width="100%"><br>
      <sub><b>Inverse-Pyramid Compaction</b> — recurring reviewer <code>BLOCK</code> findings promoted into static repo linter PRs via <code>factory compact</code></sub>
    </td>
    <td align="center" width="50%">
      <img src="docs/screenshots/enqueue-drawer.svg" alt="Blueprint Enqueue Drawer" width="100%"><br>
      <sub><b>Typed Blueprints</b> — <code>bugfix</code> (repro-first), <code>feature</code>, <code>security</code>, <code>gc</code>, and <code>compact</code> workflows with monotonic risk tiers</sub>
    </td>
  </tr>
</table>

## Highlights

- **Typed Blueprints with repro-first enforcement**: `bugfix` and `security` Blueprints verify a regression assertion **fails** on the pinned `base_sha` before dispatching a fresh-context fix turn; `feature`, `gc`, and `compact` follow dedicated DAG steps with bounded repair and review-fix retries.
- **Fail-closed OS sandboxing** uses macOS Seatbelt, Linux bubblewrap, or Windows AppContainer with Job Object process-tree cleanup. Strict mode requires native isolation and a policy the platform can enforce.
- **Host-side zero-secret LLM & MCP proxy**: Strips provider API keys from sandboxes, injects provider keys only at the coordinator, allowlists exact inference endpoints with redirects disabled, enforces atomic in-flight `max_budget_usd` reservations across Codex and Claude, and scopes MCP tools per Blueprint (default `<= 15`).
- **Sealed trees & expanded anti-tamper guard**: Seals the verified Git tree SHA across verify, holdout, review, staging, and commit (`commit-tree` + `HEAD^{tree}` check), while protecting `scripts/verify.sh`, `.gitleaks.*`, `.claude/**`, `.codex/**`, `.mcp.json`, linter/compiler configs, and `package.json` test/lifecycle scripts from builder weakening.
- **External holdouts & cross-model review**: Runs read-denied external holdouts (`0`/`77`/`3` exit protocol) with sanitized `FACTORY_SYMPTOM_FILE` repair feedback and safe evidence streaming, followed by stateless parallel cross-model JSON-Schema reviewers (`codex` <-> `claude`).
- **Pull-based multi-machine fleet**: Coordinator HTTP/SSE server + pull workers with SQLite WAL TTL heartbeat leases (`worker_id` + `expires_at`), capability-tag matching (`os:*`, `arch:*`, `rust`, `node`, `python`, `playwright`, `docker`), cross-attempt budget continuity, and webhook intake deduplication (`sentry`, `coolify`, `github`, `gitlab`, `generic`).
- **Non-destructive Git & GitLab safety**: Commits locally by default, opens draft PRs/MRs only when `--draft-pr` is passed, never auto-merges outside explicit SHA-pinned `factory land`, and never invokes `gh` on GitLab repositories.

## Quickstart

### Prerequisites

- **Rust**: `1.99+` (workspace uses Rust 2024 edition)
- **Required host tools**: `git`, `gitleaks`, `codex` / `claude`, `node`
- **Optional tools**: `gh` (GitHub), `glab` (GitLab), `sccache`, `uv`, `pnpm`

### Desktop App

Download the installer for your platform from [GitHub Releases](https://github.com/imsobluu/factory/releases). See the [desktop installation guide](docs/desktop-release.md) for checksums, Homebrew Cask, and updates.

### Install & Run Locally

```sh
cargo install --locked --path crates/factory-cli
export FACTORY_ROOT="$PWD"

factory doctor
factory status
factory run factory "Add a smoke check for config parsing" --blueprint feature --dry-run
```

Repository config and defaults live in [`factory.toml`](factory.toml); put machine-specific paths and overrides in gitignored `factory.local.toml`. External holdouts live outside target repositories under `[factory].holdouts_dir` (default `~/.local/share/factory/holdouts`).

Before running a builder or reviewer, start `factory server` and open **Settings → Providers** in its console. Connect each account there. Local commands use the connections saved under the same `FACTORY_ROOT`. Fleet workers request credentials from their coordinator. Budget-capped runs require managed API key connections with the proxy enabled. Install the provider binaries on workers for execution. Host CLI logins and environment API keys are ignored.

```sh
# Scaffold verify.sh, external holdout stub (exit 77), and feature-map.json
factory init <repo> --dry-run
factory init <repo>

# Run locally and inspect the Proof Packet
factory run <repo> "Fix null handling on empty payload" --blueprint bugfix --max-budget-usd 2.00
factory runs <repo>
factory proof <run-id>

# SHA-pinned landing (only after explicit human approval)
factory land <repo> <pr-or-mr-number> --ready
```

### Coordinator Server & Fleet Workers

Set a shared `FACTORY_SERVER_TOKEN` across the coordinator, clients, and workers:

```sh
# 1. Start Coordinator + embedded Proof-Packet Console (http://127.0.0.1:8787)
export FACTORY_SERVER_TOKEN="replace-with-strong-secret"
factory server --bind 127.0.0.1:8787

# 2. Connect workers over LAN, private mesh, or authenticated TLS/SSH tunnel
factory worker --server http://127.0.0.1:8787 --worker-id macbook-pro

# 3. Enqueue and monitor remotely
factory run <repo> "Tighten rate limiter" --server http://127.0.0.1:8787
factory status --server http://127.0.0.1:8787
```

For local monitoring, start the worker with `--health-bind 127.0.0.1:8788` or
set `FACTORY_WORKER_HEALTH_BIND=127.0.0.1:8788`. The optional listener accepts
only loopback addresses. `GET /health` requires no token and returns 200 after
registration and a successful heartbeat within the coordinator's lease TTL.
It returns 503 before the first successful heartbeat, after a heartbeat fails,
or when the last successful heartbeat expires.

| Worker Host | Strict Isolation Support |
| :--- | :--- |
| **macOS** | Native Seatbelt (`sandbox-exec`), including loopback proxy-only egress and APFS CoW (`cp -cR`) hydration |
| **Linux** | Native `bubblewrap` (`bwrap`) with empty-root mounts and `cp --reflink=auto` (proxy-only egress currently fails closed; use `[proxy].enabled = false` or WSL2/host rules until netns bridge is added) |
| **Windows** | Native AppContainer and Job Object. Denied networking and outbound internet are supported. Loopback-only and proxy-only policies fail closed. |

### Key Commands & Blueprints

| Command | Purpose |
| :--- | :--- |
| `factory qa` / `dispatch` | Replay external QA or queue a labeled issue on the local coordinator |
| `factory audit` / `evaluate` | Audit protected policy and compare matched recorded runs |
| `factory doctor` / `status` | Verify tools, sandbox, holdouts, repos, and fleet worker presence |
| `factory run <repo> [task]` | Execute a typed Blueprint (`bugfix`, `feature`, `security`, `gc`, `compact`) locally or via `--server` |
| `factory resume <run-id>` | Resume an interrupted or failed local run from its SQLite checkpoint without re-hydrating modified worktrees |
| `factory fleet <tasks.json>` | Run parallel local tasks with weighted `heavy_build_slots` / `light_build_slots` throttling |
| `factory proof <run-id>` | Print the 1-page Proof Packet summary (or `--json`) |
| `factory verify` / `holdout` / `gate` | Run standalone deterministic checks, sandboxed holdout, or cross-model review gate |
| `factory watch` / `hunt` / `compact` | Ingest deduped webhooks, launch proactive drift/security hunts, or promote recurring `BLOCK` findings into static linter PRs |
| `factory land <repo> <num>` | Verify CI and merge pinned to exact remote head SHA via `gh` or `glab` |

### Environment Variables

| Variable | Description |
| :--- | :--- |
| `FACTORY_ROOT` | Override factory workspace root containing `factory.toml` |
| `FACTORY_SERVER` | Default Coordinator base URL for remote CLI commands |
| `FACTORY_SERVER_TOKEN` | Bearer token protecting Coordinator `/api/v1/*` routes and worker RPCs |
| `FACTORY_HOLDOUTS_DIR` | Override external holdouts directory |

## Use it with your agent

[`AGENTS.md`](AGENTS.md), [`ARCHITECTURE.md`](ARCHITECTURE.md), and [`SPEC.md`](SPEC.md) document the acyclic crate graph, verification gate, HTTP/SSE contract, and security invariants:

> Read `AGENTS.md` and `ARCHITECTURE.md`, implement `<change>` within the appropriate crate boundary, add regression tests, and verify with `./scripts/verify.sh`.

## Data Storage & Verification

Runtime state is kept gitignored under the factory root:

- `state/factory.db` — Coordinator / local bundled SQLite WAL database (`runs`, `run_events`, `turns`, `findings`, `artifacts`, `check_cache`, `leases`, `workers`, `intake_dedupe`)
- `state/worker.db` — Separate pull-worker local SQLite database on shared coordinator+worker hosts
- `runs/<repo>-<run-id>/` — Proof Packets (`proof-packet.json`, `report.md`, `report.json`), turn logs, and `evidence/`
- `worktrees/<repo>/<run-id>/` — Ephemeral isolated Git worktrees

```sh
pnpm --dir apps/web typecheck
pnpm --dir apps/web build
node --check apps/web/dist/assets/app.js
node --test apps/web/test/smoke.test.mjs
./scripts/verify.sh
```

## Documentation

[Verified delivery pilot](docs/verified-delivery.md) · [Software Factory implementation plan](docs/software-factory-plan.md) · [Architecture](ARCHITECTURE.md) · [Specification](SPEC.md) · [Agent Guide](AGENTS.md) · [Contributing](CONTRIBUTING.md)
