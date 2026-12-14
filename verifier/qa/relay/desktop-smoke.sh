#!/bin/sh
set -eu
project=$(cd "$(dirname "$0")/../../.." && pwd)
qa="$project/verifier/qa"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
fixtures="$root/holdouts/relay"
mkdir -p "$fixtures/relay"
cp "$qa/engine.mjs" "$fixtures/"
cp "$qa/relay/desktop-profile.json" "$qa/relay/desktop.mjs" "$fixtures/relay/"
cp "$2/relay-ui" "$2/relay-ui.json" "$fixtures/"
cat > "$fixtures/qa.sh" <<'SCRIPT'
#!/bin/sh
set -eu
exec node "$(dirname "$0")/relay/desktop.mjs" 2>"$FACTORY_EVIDENCE_DIR/error.log"
SCRIPT
chmod 700 "$fixtures/qa.sh"
sed '/^\[repos.factory\]/,$d' "$project/factory.toml" > "$root/factory.toml"
cat > "$root/factory.local.toml" <<CONF
[factory]
holdouts_dir = "$root/holdouts"
[repos.relay]
path = "$1"
host = "github"
public = false
default_branch = "main"
build_class = "heavy-rust"
required_tags = ["node"]
risk_tier = "t2"
ui_globs = []
security_globs = []
CONF
node "$qa/campaign.mjs" --root "$root" --repo relay --profile "$qa/relay/desktop-profile.json" > "$root/result.json" || { find "$root/runs" -name "*.log" -exec cat {} \; ; exit 1; }
node -e 'const report=require(process.argv[1]); if(report.status!=="clean" || report.attempts.length!==2 || report.exploration.outcomes.length!==4) process.exit(1); console.log(report.base,report.status,report.exploration.plan.items)' "$root/result.json"
