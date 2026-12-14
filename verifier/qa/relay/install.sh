#!/bin/sh
set -eu
qa=$(cd "$(dirname "$0")/.." && pwd)
fixtures=${1:?Relay holdout directory required}
test -f "$fixtures/relay-cli"
test -f "$fixtures/relay-cli.json"
mkdir -p "$fixtures/relay"
cp "$qa/engine.mjs" "$fixtures/"
for module in catalog explore history relay-profile rust workflows; do
  cp "$qa/relay/$module.mjs" "$fixtures/relay/"
done
install -m 700 "$qa/relay/qa.sh" "$fixtures/qa.sh"
if [ -n "${2:-}" ]; then
  mkdir -p "$2/relay"
  cp "$qa"/*.mjs "$2/"
  for module in catalog improve pipeline relay-profile report; do
    cp "$qa/relay/$module.mjs" "$2/relay/"
  done
fi
