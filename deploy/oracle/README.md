# Deploying the Factory Coordinator on Oracle Cloud Always Free

This package runs `factory server` (Coordinator HTTP/SSE API, SQLite WAL state, evidence artifact store, and embedded Proof-Packet Operator Console UI) on an **Oracle Cloud Infrastructure (OCI) Always Free Ampere A1 ARM64 VM** ($0/month).

Workers (macOS, Linux, WSL2, and native Windows) pull jobs over outbound HTTPS — no inbound ports or VPN tunnels are required on your laptops.

---

## 1. Provision the Oracle Cloud VM

1. Create an OCI account in a region close to your workers (e.g., **Singapore**).
2. Create a Compute Instance:
   * **Image:** Ubuntu 24.04 Minimal or Standard (`aarch64` / ARM64)
   * **Shape:** `VM.Standard.A1.Flex` — **2 OCPUs, 12 GB RAM** (fits 24/7 inside the Always Free 1,500 OCPU-hr / 9,000 GB-hr monthly allocation; or 1 OCPU / 6 GB if you want headroom for a second VM).
   * **Boot Volume:** 50–100 GB (Always Free includes 200 GB total block storage).
   * **SSH Key:** Upload your public key.
3. **Capacity tip:** If OCI reports *"Out of host capacity"* for `VM.Standard.A1.Flex`, upgrading the account to Pay-As-You-Go unlocks capacity while continuing to bill **$0** as long as your usage stays within Always Free limits.

---

## 2. Bootstrap the Coordinator on the VM

SSH into your Oracle VM, clone `factory`, and run the bootstrap script:

```bash
git clone https://github.com/imsobluu/factory.git ~/factory
cd ~/factory
chmod +x deploy/oracle/bootstrap.sh
./deploy/oracle/bootstrap.sh
```

`bootstrap.sh` installs Docker (if absent), creates a UID-`10001` persistent `./data` directory (`state/factory.db`, `runs/`, `factory.toml`), and generates a 64-char random `FACTORY_SERVER_TOKEN` in `deploy/oracle/.env` (`chmod 600`).

---

## 3. Expose HTTPS (Choose One)

### Option A — Caddy (Automatic Let's Encrypt HTTPS)

1. Point a DNS `A` record (e.g., `factory.example.com`) to the VM's public IPv4.
2. In the OCI Console → **VCN → Security Lists → Ingress Rules**, allow TCP `80` and `443` from `0.0.0.0/0`.
3. On Ubuntu OCI images, also allow ports `80` and `443` in the host `iptables` (OCI ships with a default `REJECT` rule in `INPUT`):
   ```bash
   sudo iptables -I INPUT 6 -m state --state NEW -p tcp --dport 80 -j ACCEPT
   sudo iptables -I INPUT 6 -m state --state NEW -p tcp --dport 443 -j ACCEPT
   sudo netfilter-persistent save
   ```
4. Set `FACTORY_DOMAIN=factory.example.com` in `deploy/oracle/.env` and start:
   ```bash
   cd ~/factory/deploy/oracle
   docker compose --profile caddy up -d
   ```

### Option B — Cloudflare Tunnel (Zero Open Inbound Ports)

1. In Cloudflare Zero Trust → **Networks → Tunnels**, create a tunnel and map your public hostname (e.g., `factory.example.com`) to service `http://coordinator:8787`.
2. Paste the tunnel token into `CLOUDFLARE_TUNNEL_TOKEN` in `deploy/oracle/.env` and start:
   ```bash
   cd ~/factory/deploy/oracle
   docker compose --profile tunnel up -d
   ```

---

## 4. Verify the Coordinator

On the VM:

```bash
curl -fsS http://127.0.0.1:8787/api/v1/health
```

From any machine (replace with your domain and the token from `deploy/oracle/.env`):

```bash
export FACTORY_SERVER="https://factory.example.com"
export FACTORY_SERVER_TOKEN="<token-from-oracle-.env>"

curl -fsS "$FACTORY_SERVER/api/v1/health"
factory status --server "$FACTORY_SERVER"
```

Open `https://factory.example.com/` in your browser and paste your `FACTORY_SERVER_TOKEN` into the Operator Console token prompt.

---

## 5. Install and run workers

Download the matching binary and `SHA256SUMS` from the same [Factory release](https://github.com/imsobluu/factory/releases). Verify the matching entry before installing. Use `shasum -a 256 <file>` on macOS or Linux and `Get-FileHash -Algorithm SHA256 <file>` on Windows.

| Host | Asset |
| --- | --- |
| macOS arm64 | `factory-aarch64-apple-darwin` |
| Linux x86_64 and WSL2 x64 | `factory-x86_64-unknown-linux-gnu` |
| Linux arm64, including Oracle Ampere | `factory-aarch64-unknown-linux-gnu` |
| Native Windows x64 | `factory-x86_64-pc-windows-msvc.exe` |

Install it as `factory` or `factory.exe` in a directory owned by the worker account. On Unix, use `install -m 0755 <asset> <install-directory>/factory`. Use one installation path per supervised worker and give each worker a stable, unique ID. Set `FACTORY_ROOT`, `FACTORY_SERVER`, and `FACTORY_SERVER_TOKEN` in the service account's environment. Workers use HTTPS or a literal loopback address for updates. Each worker keeps its own local repository checkouts and Factory configuration.

The worker checks for a release before claiming its next job. It verifies the SHA256 checksum, replaces its executable, and exits successfully so its supervisor can restart it. With the worker stopped, run `factory upgrade --server https://factory.example.com` to install the Coordinator's current release directly.

- **Linux and WSL2.** Install `bubblewrap` and keep the existing strict sandbox prerequisites. Start `factory worker --worker-id <id>` with systemd using the installed binary's absolute path, `Restart=always`, and `RestartSec=2`. In WSL2, enable systemd and run the service in the distro.
- **macOS.** Run the same command under a LaunchAgent with the absolute binary path in `ProgramArguments` and `KeepAlive` set to true.
- **Native Windows.** Create a Scheduled Task that runs whether the worker account is logged on or not. Trigger it at startup, allow one instance, and disable the execution time limit. Set its program to `powershell.exe` and its arguments to `-NoProfile -File C:\Factory\worker-loop.ps1 -Factory C:\Factory\factory.exe -WorkerId windows-worker`. Install the [worker supervisor](../windows/worker-loop.ps1) at that path. It relaunches the worker after an upgrade and restores the previous executable if the swap was interrupted. Native Windows jobs use the existing strict AppContainer sandbox.

## 6. Enable automatic Coordinator updates

The release workflow publishes per-commit binaries and an ARM64 Coordinator image. A push to `main` advances the GHCR `main` channel. Pushing a `v*` tag publishes a named release and a commit-addressed image.

Start the release image using the Caddy or Tunnel command above. For an existing Coordinator that predates draining, wait for active jobs to finish before this one-time change. Keep the same Compose project and `deploy/oracle/data` directory. The updater compares local image IDs after polling the registry. When the ID changes, it pauses new claims, lets active leases finish, and checks `/api/v1/health` after recreating the Coordinator. If the candidate fails, it restores the previous image with the same SQLite WAL and evidence directory. A rejected image stays skipped until the channel changes or an operator removes `rollout/rejected-image`.

Install `jq` and the systemd units once. The supplied service uses a root-controlled checkout at `/opt/factory`. Adjust `ExecStart` before installing the unit if your deployment is elsewhere. For a private package, configure GHCR pull access for the systemd service account before enabling the timer. [GitHub Container Registry authentication](https://docs.github.com/en/packages/working-with-a-github-packages-registry/working-with-the-container-registry)

```bash
sudo apt-get install -y curl jq
cd /opt/factory/deploy/oracle
sudo install -m 0644 factory-coordinator-update.service factory-coordinator-update.timer /etc/systemd/system/
sudo systemctl enable --now factory-coordinator-update.timer
sudo journalctl -u factory-coordinator-update.service
```

To back up the SQLite database safely while the Coordinator runs:

```bash
sqlite3 /opt/factory/deploy/oracle/data/state/factory.db ".backup '/tmp/factory-backup.db'"
```
