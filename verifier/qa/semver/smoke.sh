#!/bin/sh
set -eu
project=$(cd "$(dirname "$0")/../../.." && pwd)
qa="$project/verifier/qa"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
checkout="$root/checkout"
mkdir -p "$checkout" "$root/holdouts/semver/semver"
cp -RL "$(npm root -g)/npm/node_modules/semver/." "$checkout/"
git -C "$checkout" init -q -b main
git -C "$checkout" add -f .
git -C "$checkout" commit -qm "Installed node-semver"
git -C "$checkout" remote add origin "$checkout"
cp "$qa/engine.mjs" "$root/holdouts/semver/"
cp "$qa/semver/profile.json" "$qa/semver/check.mjs" "$root/holdouts/semver/semver/"
cat > "$root/holdouts/semver/qa.sh" <<'SCRIPT'
#!/bin/sh
set -eu
exec node "$(dirname "$0")/semver/check.mjs" 2>"$FACTORY_EVIDENCE_DIR/error.log"
SCRIPT
chmod 700 "$root/holdouts/semver/qa.sh"
sed '/^\[repos.factory\]/,$d' "$project/factory.toml" > "$root/factory.toml"
cat > "$root/factory.local.toml" <<CONF
[factory]
holdouts_dir = "$root/holdouts"
[repos.semver]
path = "$checkout"
host = "github"
public = false
default_branch = "main"
build_class = "heavy-rust"
required_tags = ["node"]
risk_tier = "t2"
ui_globs = []
security_globs = []
CONF
node "$qa/campaign.mjs" --root "$root" --repo semver --profile "$qa/semver/profile.json" > "$root/result.json" || { find "$root/runs" -name "*.log" -exec cat {} \; ; exit 1; }
node -e 'const report=require(process.argv[1]); if(report.status!=="clean" || report.attempts.length!==2 || report.exploration.outcomes.length!==4) process.exit(1); console.log(report.base,report.status,report.exploration.plan.items)' "$root/result.json"
