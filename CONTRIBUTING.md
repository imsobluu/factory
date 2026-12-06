# Contributing to Factory

Thanks for contributing to Factory!

## Before Opening a Pull Request

- **Issues first for large changes**: Open an issue or design note before adding a new crate, changing the SQLite schema, altering sandbox policy semantics, or modifying the Coordinator HTTP/SSE contract.
- **Small fixes welcome**: Bug fixes, regression tests, and targeted refactors can go straight to a PR.
- **AI-assisted contributions**: Coding agents are welcome—read [`AGENTS.md`](AGENTS.md), [`ARCHITECTURE.md`](ARCHITECTURE.md), and [`SPEC.md`](SPEC.md) first so changes preserve acyclic crate boundaries, fail-closed sandboxing, zero-secret proxying, and tree-SHA sealing. Keep PR descriptions accurate to what was actually verified (including which platforms were tested live vs. unit-tested).

## Prerequisites

- **Rust**: `1.99+` (with `rustfmt` and `clippy`)
- **Required tools**: `git`, `gitleaks`, `node` (for `ui/app.js` syntax verification)
- **Optional tools**: `codex`, `claude`, `gh`, `glab`, `sccache`, `uv`, `pnpm`

## Local Development Workflow

```sh
# 1. Fast iteration while developing
cargo check --workspace
cargo test -p <crate>
node --check ui/app.js

# 2. Full verification gate (required before opening a PR)
./scripts/verify.sh
node --check ui/app.js

# 3. Smoke-check the unified binary
cargo run -q -p factory-cli -- doctor
cargo run -q -p factory-cli -- status
```

`./scripts/verify.sh` enforces redacted staged `gitleaks`, `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the full `cargo test --workspace` suite (including live macOS Seatbelt, proxy metering/budget, anti-tamper, and real Coordinator<->Pull-Worker end-to-end tests).

## Guidelines

- **Keep crate dependencies acyclic**: Never introduce database, HTTP, or async runtime dependencies into `factory-core`, and never couple `factory-server` and `factory-worker` directly.
- **No `.unwrap()` or `.expect()` in production paths**: Return typed `thiserror` errors and use exhaustive enums over stringly-typed status checks.
- **Fail closed on security boundaries**: Any sandbox, proxy, anti-tamper, evidence-serving, or lease-fencing failure must deny execution or reject mutation rather than silently downgrading.
- **Keep UI zero-build and XSS-safe**: Maintain pure HTML/CSS/ES2022 under `ui/` with DOM node construction only (no `innerHTML` or CDN dependencies).
- **Keep secrets and runtime state out of Git**: Never commit `target/`, `runs/`, `worktrees/`, `state/`, `factory.local.toml`, `.env`, or real credentials.
