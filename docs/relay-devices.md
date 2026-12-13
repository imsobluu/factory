# Relay desktop verification

The [local verifier](../verifier/local.mjs) reserves one Mac and one Windows laptop for the mandatory `journey/native/ui/roundtrip/pair` check. Run `factory holdout relay` on the verifier Mac. A successful run requires the Linux checks and both native devices. Running the ordinary Rust suite exercises loopback only.

## Approve a desktop build

These machines execute native code as the signed-in user. Keep the verifier, approved digests, Cargo caches and run directories private and outside builder worktrees. Only approve independently reviewed desktop source, including dependencies, build scripts and tests. A change outside the desktop tree can reuse an existing approval.

From the Factory checkout, set `RELAY` to the trusted Relay checkout and `REV` to the reviewed commit. For an unpublished candidate, use its full sealed tree ID directly.

```sh
TREE=$(git -C "$RELAY" rev-parse "$REV^{tree}")
node verifier/desktop-package.mjs "$RELAY" "$TREE"
```

The [package tool](../verifier/desktop-package.mjs) hashes all regular files under desktop except the Mac packaging script. Passing a third argument writes a new private bundle for offline cache preparation. Never commit this bundle. Verify the hash independently and add it to the `approved` array on each machine. Restart the verifier and connector after configuration changes. Remove superseded approvals.

## Configure the pair

Use Node 24, Rust with locked dependencies cached for the native target, and the desktop prerequisites on both hosts. Both need an interactive login, a working Tailscale connection and either a shared private LAN or a Relay build with native Tailscale support. Deploy the [connector](../verifier/pair.mjs), [native builder](../verifier/native.mjs) and [device runner](../verifier/device.mjs) together. Set these fields under `devices` in the Mac verifier configuration and at the top level of the Windows connector configuration.

| Field | Value |
| --- | --- |
| `local`, `peer` | Fixed local and remote Tailscale IPv4 addresses, reversed on the other host |
| `broker`, `port` | Two distinct free TCP ports on the Mac for scheduling and fingerprint comparison |
| `lan` | Mac only. The private Wi-Fi address for LAN testing or the exact local Tailscale address for remote testing |
| `work`, `target` | Absolute dedicated private scratch and Cargo output directories on that host |
| `approved` | Array of approved SHA-256 package digests |

Use `node pair.mjs config.json desktop.json` from the connector directory to warm the cache and exercise the private webview with a reviewed bundle. Start `node pair.mjs config.json` on Windows. A per-user Startup shortcut can run this command at sign-in. Close its console to stop it and remove its shortcut from the user's Startup folder to disable automatic launch.

## Evidence and recovery

For remote testing, set the Mac’s `lan` field to the same address as `local`. Both native builds must recognize each other as online Tailscale peers. Record which route the test used. A Tailscale result covers remote transfers only.

The worker connects outbound every five seconds. The verifier opens its broker only for an active reservation and accepts the configured Tailscale peer. Both hosts check the package before extracting it. Each builds offline, checks the file picker, Landscape controls and Devices dialog in an isolated Tauri window, then runs the native encrypted transfer test with temporary identities in both directions. The file picker check examines the control without opening a system file dialog. The transfer test uses protocol callbacks for consent.

Each attempt binds the challenge nonce, sealed tree and package digest into the transfer receipt. The verifier saves both executable hashes, UI hashes and the matching receipt in its private `devices/<nonce>.json`. The signed artifact digest combines the original Linux artifact digest with the SHA-256 of these exact evidence bytes. A receipt alone cannot authorize a change.

If the worker is busy or unavailable, check both logins, addresses, disk space and approved hashes. A missing connection fails after 30 seconds. The pair has 180 seconds to complete. Retry with a fresh challenge. For a quarantined slot, stop both jobs, confirm no active lease or process remains, and inspect scratch directories before removing its stale lock. See [verification and recovery](verified-delivery.md).
