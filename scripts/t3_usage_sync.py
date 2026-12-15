#!/usr/bin/env python3
"""Sync T3 Nightly usage caches and native Factory activity once. Default is a dry run."""

import argparse
import hashlib
import http.client
import ipaddress
import json
import os
import platform
import re
import stat
import sys
import time
import uuid
from collections import defaultdict
from pathlib import Path
from urllib.parse import urlsplit

if __package__:
    from . import t3_usage_export as outbound, t3_usage_import as inbound, t3_usage_matching as matching
else:
    import t3_usage_export as outbound, t3_usage_import as inbound, t3_usage_matching as matching


API = "/api/v1/usage/sync"
DAY_MS = 86_400_000
MAX_BYTES = 32 * 1024 * 1024
MAX_EVENTS = 50_000


class SyncError(Exception):
    """Only fixed, non-sensitive diagnostic messages may reach the terminal."""


def _sha(data):
    return hashlib.sha256(data).hexdigest()


def _source(state):
    host_id = state.parent / "usage-host-id"
    try:
        meta = host_id.lstat()
    except FileNotFoundError:
        return _sha((platform.node() + "\0" + str(state.resolve())).encode())
    if not stat.S_ISREG(meta.st_mode) or not 0 < meta.st_size <= 4096:
        raise SyncError("Invalid usage host identity.")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(host_id, flags), "rb") as stream:
        if not os.path.samestat(meta, os.fstat(stream.fileno())):
            raise SyncError("Invalid usage host identity.")
        identity = stream.read(4097)
    if len(identity) != meta.st_size or not identity.strip():
        raise SyncError("Invalid usage host identity.")
    return _sha(identity.strip())


def _endpoint(url):
    # Accept only a server origin. In particular, no userinfo, query, fragment
    # or alternative encodings of the destination are allowed.
    if not url or not re.fullmatch(r"https?://(?:\[[0-9A-Fa-f:]+\]|[A-Za-z0-9.-]+)(?::[0-9]+)?/?", url):
        raise SyncError("Set a Factory HTTPS or loopback HTTP server origin.")
    try:
        parsed = urlsplit(url)
        host, port = parsed.hostname, parsed.port
        if not host or not host.strip(".") or port == 0:
            raise ValueError
        if parsed.scheme == "https":
            return http.client.HTTPSConnection, host, port
        if host == "localhost":
            host = "127.0.0.1"
        if ipaddress.ip_address(host).is_loopback:
            return http.client.HTTPConnection, host, port
    except ValueError:
        pass
    raise SyncError("Set a Factory HTTPS or loopback HTTP server origin.")


class Factory:
    def __init__(self, url):
        self.connection, self.host, self.port = _endpoint(url)
        self.token = os.environ.get("FACTORY_SERVER_TOKEN", "")
        if not re.fullmatch(r"[!-~]{1,8192}", self.token):
            raise SyncError("Set FACTORY_SERVER_TOKEN in the environment.")

    def request(self, suffix, body=None):
        # http.client neither follows redirects nor uses environment proxies.
        connection = self.connection(self.host, self.port, timeout=30)
        try:
            headers = {"Authorization": "Bearer " + self.token, "Accept": "application/json"}
            if body is not None:
                headers["Content-Type"] = "application/json"
            connection.request("GET" if body is None else "POST", API + suffix, body, headers)
            response = connection.getresponse()
            if response.status != 200:
                raise SyncError("Factory rejected the usage sync request.")
            raw = response.read(MAX_BYTES + 1)
            if len(raw) > MAX_BYTES or response.length:
                raise SyncError("Incomplete or oversized Factory response.")
            data = json.loads(raw)
            if not isinstance(data, dict):
                raise SyncError("Invalid Factory response.")
            return data
        finally:
            connection.close()

    def manifest(self, source):
        data = self.request("?source=" + source)
        days = data.get("days")
        if (type(data.get("version")) is not int or data["version"] != 1
                or not isinstance(days, dict) or not isinstance(data.get("instances"), list)
                or not all(re.fullmatch(r"[0-9]+", day) and isinstance(digest, str)
                           and outbound.ID.fullmatch(digest) for day, digest in days.items())):
            raise SyncError("Invalid Factory usage manifest.")
        instances = {}
        for item in data["instances"]:
            instance, provider = item["id"], item["provider"]
            if (not isinstance(instance, str) or not instance or instance in instances
                    or not isinstance(provider, str)):
                raise SyncError("Invalid Factory account list.")
            instances[instance] = provider
        self.profiles = None
        if "profile_mapping" in data:
            if data["profile_mapping"] != 1 or not isinstance(data.get("profiles"), list):
                raise SyncError("Unsupported usage mapping protocol.")
            self.profiles = data["profiles"]
            self.identity_keys = data["identity_keys"]
        return days, instances

    def native(self, instances):
        events, seen = [], set()
        suffix = "/native"
        while True:
            page = self.request(suffix)
            if (not isinstance(page.get("events"), list) or "next" not in page
                    or len(events) + len(page["events"]) > 500_000):
                raise SyncError("Incomplete or oversized native usage snapshot.")
            for row in page["events"]:
                if (row.get("origin") != "factory" or row.get("provider") not in outbound.EXTENSIONS
                        or instances.get(row.get("instance_id")) != row["provider"]):
                    raise SyncError("Unexpected native usage record.")
                events.append(row)
            cursor = page["next"]
            if cursor is None:
                return events
            if (not page["events"] or not isinstance(cursor, str)
                    or str(uuid.UUID(cursor)) != cursor or cursor in seen):
                raise SyncError("Invalid native usage pagination.")
            seen.add(cursor)
            suffix = "/native?after=" + cursor


def _mappings(roots, instances, bindings):
    assigned, destinations = {}, {}
    for binding in bindings:
        instance, _, raw = binding.partition("=")
        root = (instances.get(instance), Path(raw).expanduser())
        if root not in roots or instance in destinations or root in assigned:
            raise SyncError("Bind each known Factory instance to one distinct active T3 scan root.")
        assigned[root] = instance
        destinations[instance] = root

    # T3 scans each root once. Reuse the same destination across accounts
    # unless the user has explicitly bound distinct roots for that provider.
    defaults = {}
    managed = [root for root in roots if os.path.lexists(root[1] / outbound.DIRECTORY)]
    for provider, path in managed + roots:
        defaults.setdefault(provider, (provider, path))
    for instance, provider in instances.items():
        if provider in defaults:
            destinations.setdefault(instance, defaults[provider])
    return assigned, _with_retired(managed, destinations)


def _with_retired(managed, destinations):
    # Include former destinations so an explicit remap or disconnection can
    # retire stale projections, but only after a complete snapshot is verified.
    for i, root in enumerate(managed):
        if root not in destinations.values():
            destinations[f"retired:{i}"] = root
    return destinations


def _plan(state, roots, assigned, days, now, inventory=None):
    first_day = now // DAY_MS - 92
    keys = {f"source-{i}": root for i, root in enumerate(roots)}
    # A pruned cache can start part of the way through a UTC day. Sending
    # that fragment would replace a complete day already on the coordinator.
    since = inbound.earliest_complete_ms(state, keys)
    first_day = max(first_day, (since + DAY_MS - 1) // DAY_MS)
    rows = inbound.read_usage(state, keys, since_ms=first_day * DAY_MS)
    if inbound.discover_roots(state, require_complete=True) != roots:
        raise SyncError("T3 scan roots changed during sync. Retry after the scan finishes.")
    grouped = defaultdict(list)
    for row in rows:
        if row["timestamp_ms"] <= now:
            root = keys[row["instance_id"]]
            if inventory is not None:
                inventory.annotate(root, row)
            else:
                row["instance_id"] = assigned.get(root)
            grouped[row["timestamp_ms"] // DAY_MS].append(row)

    # Missing local days can reflect cache eviction. Never send an empty
    # replacement, and validate all nonempty batches before the first POST.
    changes = []
    for day, batch in sorted(grouped.items()):
        if len(batch) > MAX_EVENTS:
            raise SyncError("A usage day exceeds the Factory event limit.")
        batch.sort(key=lambda r: (r["timestamp_ms"], r["event_id"]))
        body = json.dumps(batch, separators=(",", ":"), sort_keys=True, allow_nan=False).encode()
        if len(body) > MAX_BYTES:
            raise SyncError("A usage day exceeds the Factory request size limit.")
        if _sha(body) != days.get(str(day)):
            changes.append((day, body, len(batch)))
    return changes


def sync(server, state, bindings=(), *, apply=False, import_only=False, offline_status=False):
    client = Factory(server)
    state = state.expanduser()
    source = _source(state)
    roots = inbound.discover_roots(state, require_complete=True)
    if not roots or not all(path.is_dir() for _, path in roots):
        raise SyncError("Refresh the T3 Usage page to obtain a complete local scan.")
    days, instances = client.manifest(source)
    assigned, destinations = _mappings(roots, instances, bindings)
    inventory = None
    if client.profiles is not None:
        inventory = matching.Inventory(state, roots, instances, client.identity_keys,
                                       offline_status=offline_status)
        previous = {m["profile_id"] for m in client.profiles if m.get("session_matching")}
        if any(p["profile_id"] in previous and p["configured"] and not p["session_matching"]
               for p in inventory.profiles.values()):
            raise SyncError("The Codex session index is unavailable. Will retry on the next sync.")
    changes = _plan(state, roots, assigned, days, time.time_ns() // 1_000_000, inventory)
    counts = dict(applied=int(apply), days=len(changes), imports=sum(n for _, _, n in changes))
    if not import_only:
        events = client.native(instances)
    if inventory is not None:
        profiles = client.profiles
        if apply:
            # Register only after validating both inputs. Dry runs never send
            # an inventory, or any new profile names, to the coordinator.
            payload = inventory.payload(source, assigned)
            profiles = client.request("/profiles", json.dumps(payload).encode())["profiles"]
        if not import_only:
            destinations = inventory.destinations(source, instances, profiles, assigned, preview=not apply)
            managed = [root for root in roots if os.path.lexists(root[1] / outbound.DIRECTORY)]
            _with_retired(managed, destinations)
    if not import_only:
        counts.update(outbound.sync_exports(events, destinations))
    if apply:
        for day, body, count in changes:
            result = client.request(f"?source={source}&day={day}", body)
            if type(result.get("count")) is not int or result["count"] != count:
                raise SyncError("Factory did not acknowledge the complete usage day.")
        if not import_only:
            counts.update(outbound.sync_exports(events, destinations, dry_run=False))
    return counts


class _Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "Invalid usage sync arguments. See --help.\n")


def main(argv=None):
    parser = _Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--server", default=os.environ.get("FACTORY_SERVER_URL") or os.environ.get("FACTORY_SERVER"),
                        help="Factory origin (FACTORY_SERVER_URL or FACTORY_SERVER). Set FACTORY_SERVER_TOKEN separately.")
    parser.add_argument("--state-dir", type=Path, default=Path("~/.t3/userdata"),
                        help="Nightly cache directory (default ~/.t3/userdata)")
    parser.add_argument("--bind", action="append", default=[], metavar="INSTANCE_ID=/SCAN/ROOT",
                        help="Save a manual assignment on --apply. Repeat for distinct roots.")
    parser.add_argument("--offline-status", action="store_true",
                        help="Also check Claude's local login status offline on macOS")
    parser.add_argument("--import-only", action="store_true", help="Skip Factory to T3 export")
    parser.add_argument("--apply", action="store_true", help="Write changes after validating both snapshots")
    args = parser.parse_args(argv)
    try:
        counts = sync(args.server, args.state_dir, args.bind, apply=args.apply, import_only=args.import_only,
                      offline_status=args.offline_status)
    except (SyncError, inbound.ScanError) as error:
        print(error, file=sys.stderr)
        return 1
    except Exception:
        # Remote errors, filesystem diagnostics and parser exceptions can include
        # user-specific paths, account information or sensitive response data.
        print("Usage sync failed. Check the Factory connection and refresh T3 Usage.", file=sys.stderr)
        return 1
    print(json.dumps(counts, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
