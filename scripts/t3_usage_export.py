"""Project Factory's native usage into isolated, scanner-readable T3 sidecars."""

import datetime
import hashlib
import json
import math
import os
import re
import secrets
import sqlite3
import stat
import tempfile
from collections import defaultdict
from contextlib import ExitStack, closing
from pathlib import Path


DIRECTORY = "factory-usage-v1"
PREFIX = DIRECTORY + "-"
MARKER = ".owner.json"
ID = re.compile(r"[0-9a-f]{64}")
MODEL = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.:+/ ()-]{0,159}")
EXTENSIONS = {"codex": "jsonl", "claude": "jsonl", "antigravity": "db"}
MAX_SAFE = 2**53 - 1


def _usage(row):
    """Validate only the fields exported. Never forward an entire input object."""
    def count(key):
        n = row.get(key)
        if type(n) is not int or not 0 <= n <= MAX_SAFE:
            raise ValueError("Invalid Factory usage count")
        return n

    timestamp = count("timestamp_ms")
    model = row.get("model")
    speed = row.get("speed")
    usd = row.get("reported_cost_usd")
    inputs = count("uncached_input_tokens")
    read = count("cached_input_tokens")
    write = count("cache_creation_tokens")
    hour = count("cache_creation_1h_tokens")
    output = count("output_tokens")
    reasoning = count("reasoning_tokens")
    if not (
        0 < timestamp < 253402300800000
        and isinstance(model, str) and MODEL.fullmatch(model)
        and not model.lower().startswith(("sk-", "gho_", "ya29.", "bearer "))
        and speed in ("standard", "fast", "ultrafast")
        and (usd is None or type(usd) in (int, float) and 0 <= usd <= MAX_SAFE and math.isfinite(usd))
        and inputs + read + write + output <= MAX_SAFE
        and hour <= write and reasoning <= output
        and all(isinstance(row.get(k), str) and ID.fullmatch(row[k]) for k in ("session_id", "event_id"))
    ):
        raise ValueError("Invalid Factory usage metadata")
    return (timestamp, PREFIX + row["event_id"], model, speed, inputs, read, write, hour,
            output, reasoning, usd)


def _json(value):
    return (json.dumps(value, separators=(",", ":"), sort_keys=True, allow_nan=False) + "\n").encode()


def _jsonl(provider, session, events):
    lines = []
    for ms, event, model, speed, inputs, read, write, hour, output, reasoning, usd in events:
        stamp = datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).isoformat(timespec="milliseconds")
        if provider == "codex":
            # One response ID per turn. Nightly reads the ledger directly, without
            # differencing cumulative token_count events or guessing the service tier.
            if not lines:
                lines.append(_json(dict(type="session_meta", timestamp=stamp, payload=dict(id=session))))
            lines.append(_json(dict(type="turn_context", timestamp=stamp,
                                    payload=dict(model=model, turn_id=event))))
            lines.append(_json(dict(type="event_msg", timestamp=stamp, payload=dict(
                type="thread_settings_applied", thread_settings=dict(service_tier=speed)))))
            usage = dict(input_tokens=inputs + read + write, cached_input_tokens=read,
                         cache_write_input_tokens=write, output_tokens=output, reasoning_output_tokens=reasoning)
            lines.append(_json(dict(type="token_usage_record", timestamp=stamp,
                                    payload=dict(response_id=event, usage=usage))))
        else:
            # Claude's input_tokens excludes both cache categories.
            usage = dict(input_tokens=inputs, cache_read_input_tokens=read, cache_creation_input_tokens=write,
                         cache_creation=dict(ephemeral_1h_input_tokens=hour), output_tokens=output,
                         speed="fast" if speed == "fast" else "standard")
            record = dict(type="assistant", timestamp=stamp, sessionId=session, requestId=event,
                          message=dict(id=event, model=model, usage=usage))
            if usd is not None:
                record["costUSD"] = usd
            lines.append(_json(record))
    return b"".join(lines)


def _varint(n):
    buf = bytearray()
    while n >= 128:
        buf.append((n & 127) | 128)
        n >>= 7
    buf.append(n)
    return bytes(buf)


def _field(tag, value):
    if isinstance(value, int):
        return _varint(tag << 3) + _varint(value)
    return _varint((tag << 3) | 2) + _varint(len(value)) + value


def _step(event):
    # Nightly reads only these protobuf fields from steps.metadata.
    ms, identifier, model, _, inputs, read, write, _, output, reasoning, _ = event
    timestamp = _field(1, ms // 1000) + _field(2, (ms % 1000) * 1_000_000)
    usage = (_field(2, inputs) + _field(3, output) + _field(4, write) + _field(5, read)
             + _field(9, reasoning) + _field(11, identifier.encode()))
    return _field(8, timestamp) + _field(9, usage) + _field(24, _field(12, model.encode()))


def _antigravity(events):
    # Never open a provider database for writing, even for a single transaction.
    # A fresh SQLite image also keeps private data out of free pages and journals.
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "projection"
        with closing(sqlite3.connect(path)) as db:
            db.execute("CREATE TABLE steps(idx INTEGER PRIMARY KEY, metadata BLOB NOT NULL)")
            db.executemany("INSERT INTO steps VALUES (?, ?)", enumerate(_step(event) for event in events))
            db.commit()
        return path.read_bytes()


def _open_dir(stack, name, parent=None):
    fd = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
    stack.callback(os.close, fd)
    return fd


def _root(stack, path, dry_run):
    import fcntl
    if not path.is_absolute() or ".." in path.parts or DIRECTORY in path.parts:
        raise ValueError("Expected an absolute, non-nested usage scan root")
    # Walk from / by descriptor so even symlinks in parent components fail closed.
    fd = _open_dir(stack, path.anchor)
    for component in path.parts[1:]:
        fd = _open_dir(stack, component, fd)
    fcntl.flock(fd, fcntl.LOCK_NB | (fcntl.LOCK_SH if dry_run else fcntl.LOCK_EX))
    return fd


def _read(fd, name, marker=False):
    with os.fdopen(os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd), "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_uid != os.getuid():
            raise ValueError("Unsafe file in usage export")
        if marker:
            return json.load(stream)
        digest = hashlib.sha256()
        for chunk in iter(lambda: stream.read(65536), b""):
            digest.update(chunk)
        return digest.hexdigest()


def _inspect(stack, root, provider):
    try:
        fd = _open_dir(stack, DIRECTORY, root)
    except FileNotFoundError:
        return None, {}
    info = os.fstat(fd)
    if info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError("Usage export directory must be private and owned by this user")
    owner = _read(fd, MARKER, marker=True)
    if not (isinstance(owner, dict) and owner.get("format") == DIRECTORY
            and owner.get("provider") == provider and isinstance(owner.get("files"), dict)):
        raise ValueError("Unrecognized usage export directory")
    actual = {}
    for name in os.listdir(fd):
        if name == MARKER:
            continue
        hashes = owner["files"].get(name)
        if (not re.fullmatch(PREFIX + r"[0-9a-f]{64}\." + EXTENSIONS[provider], name)
                or not isinstance(hashes, list) or len(hashes) not in (1, 2)):
            raise ValueError("Unexpected or modified file in usage export")
        digest = _read(fd, name)
        if digest not in hashes:
            raise ValueError("Unexpected or modified file in usage export")
        actual[name] = digest
    return fd, actual


def _atomic(fd, name, data):
    temp = ".tmp-" + secrets.token_hex(16)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
    file = os.open(temp, flags, 0o600, dir_fd=fd)
    try:
        with os.fdopen(file, "wb") as stream:
            stream.write(data)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temp, name, src_dir_fd=fd, dst_dir_fd=fd)
    finally:
        try:
            os.unlink(temp, dir_fd=fd)
        except FileNotFoundError:
            pass


def _apply(stack, root, provider, fd, actual, expected, changed, removed):
    if fd is None:
        os.mkdir(DIRECTORY, 0o700, dir_fd=root)
        fd = _open_dir(stack, DIRECTORY, root)

    def mark(files):
        _atomic(fd, MARKER, _json(dict(format=DIRECTORY, provider=provider, files=files)))

    # A failed update may leave either version. Accept only those exact hashes
    # on retry, never overwrite an unknown file or prune a native transcript.
    pending = {name: [digest] for name, digest in actual.items()}
    for name in changed:
        pending.setdefault(name, []).append(expected[name])
    mark(pending)
    for name, data in changed.items():
        _atomic(fd, name, data)
    for name in removed:
        os.unlink(name, dir_fd=fd)
    mark({name: [digest] for name, digest in expected.items()})


def sync_exports(rows, roots, *, dry_run=True):
    """Reconcile a complete native snapshot with explicitly mapped scan roots."""
    if os.name != "posix":
        raise RuntimeError("Secure usage export requires POSIX directory descriptors")
    destinations = {}
    for provider, path in roots.values():
        if provider not in EXTENSIONS or destinations.setdefault(Path(path), provider) != provider:
            raise ValueError("Cannot share a scan root across different providers")
    groups = defaultdict(lambda: defaultdict(list))
    seen = {}
    counts = dict(events=0, skipped=0, duplicates=0, created=0, updated=0, removed=0, unchanged=0)
    for row in rows:
        if row.get("origin") != "factory":
            raise ValueError("Only native Factory usage can be exported")
        target = roots.get(row.get("instance_id"))
        if target is None:
            counts["skipped"] += 1
            continue
        provider, path = target
        if row.get("provider") != provider:
            raise ValueError("Usage instance does not match the mapped provider")
        event = _usage(row)
        session = PREFIX + row["session_id"]
        key = row["event_id"]
        if key in seen:
            if seen[key] != (provider, session, event):
                raise ValueError("Conflicting copies of a Factory usage event")
            counts["duplicates"] += 1
            continue
        seen[key] = (provider, session, event)
        groups[Path(path)][session].append(event)
        counts["events"] += 1

    with ExitStack() as stack:
        plans = []
        for path, provider in sorted(destinations.items()):
            if any(parent in destinations for parent in path.parents):
                raise ValueError("Usage scan roots cannot overlap")
            root = _root(stack, path, dry_run)
            fd, actual = _inspect(stack, root, provider)
            expected = {}
            changed = {}
            for session, events in groups[path].items():
                events.sort()
                name = session + "." + EXTENSIONS[provider]
                data = _antigravity(events) if provider == "antigravity" else _jsonl(provider, session, events)
                expected[name] = hashlib.sha256(data).hexdigest()
                if actual.get(name) == expected[name]:
                    counts["unchanged"] += 1
                    continue
                changed[name] = data
                counts["updated" if name in actual else "created"] += 1
            removed = actual.keys() - expected.keys()
            counts["removed"] += len(removed)
            if changed or removed:
                plans.append((root, provider, fd, actual, expected, changed, removed))
        if not dry_run:
            for plan in plans:
                _apply(stack, *plan)
    return counts
