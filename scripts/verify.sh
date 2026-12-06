#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
if [ "${FACTORY_SECRETS_VERIFIED:-}" != 1 ]; then
    gitleaks git --staged --redact --no-banner --no-color --ignore-gitleaks-allow --gitleaks-ignore-path /dev/null -c .gitleaks.toml .
fi
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
