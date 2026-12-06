#!/usr/bin/env bash
set -euo pipefail

# Idempotent setup for Oracle Cloud Always Free (Ubuntu 24.04 ARM64 / Ampere A1).
# Usage:
#   ./bootstrap.sh [--with-linux-worker]

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
DATA_DIR="$SCRIPT_DIR/data"
ENV_FILE="$SCRIPT_DIR/.env"
WITH_WORKER=0

for arg in "$@"; do
  case "$arg" in
    --with-linux-worker) WITH_WORKER=1 ;;
    -h|--help)
      echo "Usage: $0 [--with-linux-worker]"
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 2
      ;;
  esac
done

echo "==> Checking Docker & Compose plugin"
if ! command -v docker >/dev/null 2>&1; then
  sudo apt-get update
  sudo apt-get install -y ca-certificates curl gnupg
  curl -fsSL https://get.docker.com | sudo sh
  sudo usermod -aG docker "$USER" || true
  echo "    Installed Docker. If 'docker compose' asks for permissions, log out/in or run with sudo."
fi

if [ "$WITH_WORKER" -eq 1 ]; then
  echo "==> Installing Linux strict-sandbox worker prerequisites (bubblewrap, git, ripgrep)"
  sudo apt-get update
  sudo apt-get install -y bubblewrap git ripgrep build-essential pkg-config
  echo "    Note: also install gitleaks, rustup, and codex/claude CLIs if running jobs on this VM."
fi

echo "==> Preparing persistent Coordinator data directory ($DATA_DIR)"
mkdir -p "$DATA_DIR/state" "$DATA_DIR/runs"
if [ ! -f "$DATA_DIR/factory.toml" ]; then
  cp "$REPO_ROOT/factory.toml" "$DATA_DIR/factory.toml"
  echo "    Copied factory.toml -> $DATA_DIR/factory.toml"
else
  echo "    Keeping existing $DATA_DIR/factory.toml"
fi

# Match non-root UID/GID 10001 inside the Coordinator container.
sudo chown -R 10001:10001 "$DATA_DIR"
sudo chmod 700 "$DATA_DIR" "$DATA_DIR/state" "$DATA_DIR/runs"

if [ ! -f "$ENV_FILE" ]; then
  echo "==> Generating $ENV_FILE with a random FACTORY_SERVER_TOKEN"
  TOKEN="$(openssl rand -hex 32)"
  umask 077
  cat > "$ENV_FILE" <<EOF
FACTORY_SERVER_TOKEN=${TOKEN}
FACTORY_DOMAIN=factory.example.com
CLOUDFLARE_TUNNEL_TOKEN=
RUST_LOG=info
EOF
  chmod 600 "$ENV_FILE"
  echo "    Wrote $ENV_FILE (mode 600). Edit FACTORY_DOMAIN or CLOUDFLARE_TUNNEL_TOKEN before starting."
else
  echo "==> Keeping existing $ENV_FILE"
fi

cat <<'NEXT'

Bootstrap complete. Next steps:

  Option A — Automatic HTTPS via Caddy (requires a DNS A record -> VM public IP + OCI ports 80/443 open):
    1. Edit deploy/oracle/.env and set FACTORY_DOMAIN=factory.yourdomain.com
    2. Open TCP 80 and 443 in the OCI VCN Security List AND host firewall (iptables/ufw)
    3. Run:
         cd deploy/oracle
         docker compose --profile caddy up -d

  Option B — Zero inbound ports via Cloudflare Tunnel:
    1. Create a Cloudflare Tunnel pointing your hostname to http://coordinator:8787
    2. Edit deploy/oracle/.env and set CLOUDFLARE_TUNNEL_TOKEN=...
    3. Run:
         cd deploy/oracle
         docker compose --profile tunnel up -d

  Verify locally on the VM:
    curl -fsS http://127.0.0.1:8787/api/v1/health

NEXT
