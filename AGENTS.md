# AGENTS.md

Guidance for AI coding agents working on `factory` (Rust workspace + embedded Operator Console). See [`ARCHITECTURE.md`](ARCHITECTURE.md) for system diagrams and [`SPEC.md`](SPEC.md) for API contracts and domain schemas.

## Commands

### Fast iteration (use while developing)
- **Fast workspace type-check:** `cargo check --workspace`
- **Targeted crate tests:** `cargo test -p factory-core` (or `-p factory-store`, `-p factory-sandbox`, `-p factory-proxy`, `-p factory-verify`, `-p factory-worker`, `-p factory-server`, `-p factory-cli`)
- **UI syntax check:** `node --check ui/app.js`

### Full verification gate (run before finishing a change)
```sh
./scripts/verify.sh
node --check ui/app.js
```

`./scripts/verify.sh` runs:
```sh
gitleaks git --staged --redact --no-banner --no-color --ignore-gitleaks-allow --gitleaks-ignore-path /dev/null -c .gitleaks.toml .
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- **PREFER** `cargo check --workspace` and single-crate `cargo test -p <crate>` while iterating.
- **AVOID** `cargo build --release` or `cargo install` during routine iteration; run only when packaging or refreshing `/Users/dev/.cargo/bin/factory`.
- **ALWAYS** run `./scripts/verify.sh` (and `node --check ui/app.js` when editing `ui/`) before declaring work complete.

## Workspace Layout & Acyclic Crate Boundaries

Rust 2024 workspace (`rust-version = "1.99"`) compiling to a single `factory` binary:

- `crates/factory-core` — Pure domain models, Blueprint DAG definitions, `factory.toml` + `factory.local.toml` config loader, Proof Packet and review schemas, traits (`StateStore`, `SandboxBackend`). **No DB, HTTP, or async runtime dependencies.**
- `crates/factory-store` — Bundled SQLite WAL (`rusqlite`) implementing `StateStore` with TTL heartbeat leases, atomic `complete_run_with_turns`, content-addressed artifacts, turns, findings, check cache, workers, and intake deduplication. Depends on: `factory-core`.
- `crates/factory-sandbox` — Fail-closed OS sandboxing (macOS Seatbelt, Linux `bwrap`, Windows fail-closed policy), env credential scrubbing, sandboxed offline CoW hydration (`cp -cR` / `cp --reflink=auto` / `uv sync`), and process-tree reaping (`process_group` + `setsid` descendant cleanup). Depends on: `factory-core`.
- `crates/factory-proxy` — Host/Coordinator Axum LLM reverse proxy & scoped MCP Toolshed (zero sandbox API keys, redirects disabled, strict inference endpoint allowlist, atomic in-flight budget reservations, exact Codex + Claude token/USD metering). Depends on: `factory-core`, `factory-store`.
- `crates/factory-verify` — Temp-index Git tree-SHA sealing, expanded anti-tamper guard, redacted/cached `gitleaks`, polyglot stack checks, sandboxed external holdouts (`0`/`77`/`3` + `FACTORY_SYMPTOM_FILE`), stateless cross-model JSON-Schema review gate, and SHA-pinned `gh`/`glab` landing. Depends on: `factory-core`, `factory-store`, `factory-sandbox`.
- `crates/factory-worker` — Typed Blueprint DAG runner (`bugfix` repro-first, `feature`, `security`, `gc`, `compact`), proxy-backed builder turns, Proof-Packet assembly, and pull-worker daemon with incremental turn reporting and cross-attempt budget continuity. Depends on: `factory-core`, `factory-store`, `factory-sandbox`, `factory-proxy`, `factory-verify`.
- `crates/factory-server` — Coordinator Axum HTTP/SSE server, bearer auth, capability-tag scheduler, background TTL lease reaper, symlink/inode-hardened evidence streaming, deduped intake webhooks, and embedded `ui/` assets. Depends on: `factory-core`, `factory-store`, `factory-proxy`.
- `crates/factory-cli` — Unified `clap` binary (`factory`) supporting both zero-daemon local execution and remote Coordinator/Worker mode, plus real server<->worker E2E integration tests. Composes all workspace crates.
- `ui/` — Self-contained zero-build Operator & Proof-Packet Console (`index.html`, `styles.css`, `app.js`) embedded into `factory-server` via `include_str!`.

Keep crate dependencies strictly acyclic. **NEVER** import `axum`, `reqwest`, or `rusqlite` into `factory-core`, and **NEVER** couple `factory-server` and `factory-worker` directly.

## Hard Invariants

### 1. Fail-Closed Sandboxing
- **NEVER** silently downgrade to unsandboxed execution when `sandbox_mode = "strict"`. Unsandboxed runs require an explicit per-run `--unsafe-no-sandbox` flag (`SandboxMode::for_run(true)`) and are forbidden over the remote Coordinator API.
- **ALWAYS** execute builder turns, dependency installs (`uv sync`, `pnpm install`), stack checks, and external holdouts through `SandboxBackend`.
- **NEVER** re-run hydration on resumed or builder-modified worktrees.
- **NEVER** expose host `~/.cargo/credentials*`, `~/.cargo/config*`, `~/.rustup/settings.toml`, `~/.ssh`, `~/.aws`, `~/.config/{gh,glab-cli}`, holdouts, or `state/`/`runs/` to builder sandboxes.

### 2. Zero-Secret Proxy & Budget Enforcement
- **ALWAYS** keep real provider API keys on the host/coordinator; sandboxes receive only a per-run nonce token and localhost proxy URL.
- **NEVER** follow upstream HTTP redirects in `factory-proxy` (`redirect::Policy::none()`) and **NEVER** forward host keys to non-allowlisted provider endpoints.
- **ALWAYS** reserve budget atomically before forwarding concurrent inference requests and flush completed worker turns incrementally so lease reassignment preserves spend caps.

### 3. Anti-Tamper, Tree Sealing & Review Integrity
- **ALWAYS** check `scripts/verify.sh`, `.gitleaks.*`, `.claude/**`, `.codex/**`, `.mcp.json`, linter/compiler configs, and `package.json` test/lifecycle scripts against `base_sha` unless `--allow-config-edit` is explicitly passed.
- **ALWAYS** seal the Git tree via temporary `GIT_INDEX_FILE` + `git write-tree`, verify equality across verify/holdout/review/stage/`HEAD^{tree}`, and create commits from the sealed tree object.
- **ALWAYS** pass only sanitized `FACTORY_SYMPTOM_FILE` contents (never raw holdout internals) into builder repair prompts.
- **ALWAYS** pass `--setting-sources user` to Claude reviewers and enforce strict JSON-Schema review parsing with zero regex fallback.

### 4. Non-Destructive Git & Host Boundaries
- **NEVER** push or open a PR/MR unless `--draft-pr` is explicitly set.
- **NEVER** auto-merge outside explicit `factory land` (which pins exact remote head SHA and confirms remote `MERGED` before deleting clean local worktrees).
- **NEVER** invoke `gh` on repositories with `host = "gitlab"`.

### 5. Compile-Time Safety & UI Security
- **NEVER** introduce `.unwrap()`, `.expect()`, or `panic!` in non-test production Rust code; use exhaustive enums and typed `thiserror` errors.
- **NEVER** introduce `innerHTML`, `outerHTML`, `document.write`, `eval`, or unsanitized external URLs in `ui/app.js`.
- **ALWAYS** validate every path component with `symlink_metadata` (and Unix inode equality) in evidence file serving.

## Repo Hygiene & Anti-Leakage

Before committing, run `./scripts/verify.sh` and check staged changes for stray secrets, runtime artifacts, or personal paths in examples/docs:

```sh
git diff --cached | grep -nE 'gho_|sk-|sk-ant-|Bearer |AIza|ya29\.|FACTORY_SERVER_TOKEN=' || true
```

Keep out of commits:
- `target/`, `runs/`, `worktrees/`, `state/`, `factory.local.toml`, `.env`, `.env.*` (except `.env.example`), and any real API keys or tokens.
- Personal machine paths in public docs/examples (use `/Users/dev/...` or `/app/...` in generic documentation).
