"""Read only T3 Code Nightly's numeric usage caches, never the underlying transcripts.

The T3 scanner interns models and sessions separately. Antigravity v1 interns
both in one table and stores candidates that need resolving across databases.
File paths and provider IDs are local join keys only, never part of the output.
"""

from __future__ import annotations

import hashlib
import json
import math
import os
import re
import stat
from collections import Counter
from pathlib import Path

_SCAN_VERSION = 19
_SCAN = f"usage-scan-cache-v{_SCAN_VERSION}.json"
_MISSING_SCAN = (
    f"T3 usage scan v{_SCAN_VERSION} is missing. "
    "Refresh T3 Usage or update Factory for your T3 version."
)
_AG = "usage-antigravity-cache-v1.json"
_SUMMARY = "usage-summary-cache-v1.json"
_MAX_BYTES = 128 * 1024 * 1024
_MAX_ROWS = 500_000
_EXPORT = "factory-usage-v1"
_PROVIDERS = {"codex", "claude", "antigravity"}
_SPEED = ("standard", "fast", "ultrafast")
_TOKENS = (
    "uncached_input_tokens", "cached_input_tokens", "cache_creation_tokens",
    "output_tokens", "reasoning_tokens",
)


class ScanError(ValueError):
    """Fixed messages only. Cache contents and filesystem details stay private."""


def _require(condition):
    if not condition:
        raise ValueError("Invalid or unsupported T3 usage cache data")


def _cache(state_dir, name, version, *, optional=False):
    # Never follow a link to another file or read a FIFO as cache data.
    path = state_dir / name
    try:
        meta = path.lstat()
    except FileNotFoundError:
        if optional:
            return None
        if name == _SCAN:
            raise ScanError(_MISSING_SCAN) from None
        raise ValueError("Selected T3 usage cache is missing") from None
    except OSError:
        raise ValueError("Cannot inspect T3 usage cache") from None
    _require(stat.S_ISREG(meta.st_mode) and 0 < meta.st_size <= _MAX_BYTES)
    try:
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        with os.fdopen(os.open(path, flags), "rb") as stream:
            if not os.path.samestat(meta, os.fstat(stream.fileno())):
                raise ValueError
            raw = stream.read(meta.st_size + 1)
            if len(raw) != meta.st_size:
                raise ValueError
        data = json.loads(raw)
    except (OSError, ValueError, RecursionError):
        raise ValueError("Cannot read T3 usage cache") from None
    if not isinstance(data, dict) or type(data.get("version")) is not int or data["version"] != version:
        if name == _SCAN:
            raise ScanError(f"Unsupported T3 usage scan format. Factory requires v{_SCAN_VERSION}.")
        raise ValueError("Invalid or unsupported T3 usage cache data")
    return data


def _path(raw):
    _require(isinstance(raw, str) and len(raw) <= 8192 and raw.isprintable())
    path = Path(raw)
    _require(path.is_absolute() and ".." not in path.parts and path.parent != path)
    return path


def _summary_roots(state_dir, *, require_complete=False):
    """Use the latest scan's exact roots, including profiles with zero events."""
    data = _cache(state_dir, _SUMMARY, 1, optional=True)
    if data is None:
        return None
    entries = data.get("entries")
    _require(isinstance(entries, list))
    if not entries:
        return None
    summaries = []
    for entry in entries:
        _require(isinstance(entry, dict) and isinstance(entry.get("summary"), dict))
        summary = entry["summary"]
        _require(isinstance(summary.get("readAt"), str) and isinstance(summary.get("sources"), list))
        summaries.append(summary)
    roots = set()
    for source in max(summaries, key=lambda s: s["readAt"])["sources"]:
        _require(isinstance(source, dict) and isinstance(source.get("fingerprint"), dict))
        fp = source["fingerprint"]
        _require(isinstance(fp.get("provider"), str))
        if fp["provider"] not in _PROVIDERS:
            continue
        if require_complete and (source.get("status") not in ("ok", "missing") or source.get("refreshing")):
            raise ScanError("T3 usage scan is incomplete. Refresh Usage before syncing.")
        if source.get("status") in ("ok", "partial"):
            root = _path(fp.get("resolvedHomePath"))
            if _EXPORT not in root.parts:
                roots.add((fp["provider"], root))
    if require_complete and "scanCacheSize" in data and any(p != "antigravity" for p, _ in roots):
        # Nightly writes the scan and summary independently. Avoid replacing
        # existing days with another scan mid-refresh.
        try:
            meta = (state_dir / _SCAN).lstat()
        except FileNotFoundError:
            raise ScanError(_MISSING_SCAN) from None
        except OSError:
            raise ScanError("Cannot inspect the T3 usage scan. Check local file permissions.") from None
        stamp = data.get("scanCacheMtimeMs")
        if (meta.st_size != data["scanCacheSize"] or type(stamp) not in (int, float)
                or not abs(stamp - meta.st_mtime_ns / 1_000_000) <= 1):
            raise ScanError("T3 usage summary is out of date. Refresh Usage before syncing.")
    return roots


def discover_roots(state_dir: Path, *, require_complete: bool = False) -> list[tuple[str, Path]]:
    """Return local scan directories for explicit mapping, without opening any."""
    roots = _summary_roots(state_dir, require_complete=require_complete)
    if roots is not None:
        return sorted(roots)
    if require_complete:
        raise ScanError("T3 usage summary is missing. Refresh Usage before syncing.")
    roots = set()
    scan = _cache(state_dir, _SCAN, _SCAN_VERSION, optional=True)
    if scan is not None:
        _require(isinstance(scan.get("sources", {}), dict) and isinstance(scan.get("files"), dict))
        for key, info in scan.get("sources", {}).items():
            provider = key.partition("\0")[0]
            if provider in ("claude", "codex"):
                _require(isinstance(info, dict))
                roots.add((provider, _path(info.get("dir"))))
        for raw, info in scan["files"].items():
            _require(isinstance(info, dict))
            provider = info.get("p")
            if provider in ("codex", "claude"):
                path = _path(raw)
                if any(p == provider and path.is_relative_to(r) for p, r in roots):
                    continue
                name = "sessions" if provider == "codex" else "projects"
                root = next((r for r in path.parents if r.name == name), None)
                if root:
                    roots.add((provider, root))
    ag = _cache(state_dir, _AG, 1, optional=True)
    if ag is not None:
        _require(isinstance(ag.get("databases"), dict))
        for raw in ag["databases"]:
            path = _path(raw)
            if _EXPORT in path.parts:
                continue
            root = next((r for r in path.parents if r.name == "conversations"), path.parent)
            roots.add(("antigravity", root))
    return sorted((p, r) for p, r in roots if _EXPORT not in r.parts)


def _mapped_roots(state_dir, roots):
    active = _summary_roots(state_dir)
    mapped = {}
    for instance, (provider, raw) in roots.items():
        if provider not in _PROVIDERS or not re.fullmatch(r"[A-Za-z0-9_.-]{1,64}", instance):
            raise ValueError("Invalid T3 provider or instance ID")
        root = _path(str(raw.expanduser().resolve()))
        if _EXPORT in root.parts or (active is not None and (provider, root) not in active):
            raise ValueError("T3 usage source is not in the latest accessible scan roots")
        by_root = mapped.setdefault(provider, {})
        if any(root.is_relative_to(r) or r.is_relative_to(root) for r in by_root):
            raise ValueError("Overlapping T3 usage roots would assign usage ambiguously")
        by_root[root] = instance
    return mapped


def earliest_complete_ms(state_dir: Path, roots: dict[str, tuple[str, Path]]) -> int:
    """Inclusive lower bound of the common successful scan, before rounding to days.

    Antigravity v1 caches complete databases. The T3 scanner only advances
    coverage after a successful walk, and when older files are pruned.
    """
    mapped = _mapped_roots(state_dir, roots)
    if not mapped.keys() & {"codex", "claude"}:
        return 0
    coverage = _cache(state_dir, _SCAN, _SCAN_VERSION).get("coveredSince")
    if not isinstance(coverage, dict):
        raise ValueError("T3 cache has no usage coverage. Refresh Usage before syncing.")
    start = 0
    for provider in ("codex", "claude"):
        for root in mapped.get(provider, {}):
            boundary = coverage.get(f"{provider}\0{root}")
            if boundary is None:
                raise ValueError("T3 usage coverage is incomplete. Refresh Usage before syncing.")
            start = max(start, _uint(boundary, 253402300799999))
    return start


def _owner(by_root, raw):
    path = _path(raw)
    if _EXPORT not in path.parts and not path.name.startswith(_EXPORT + "-"):
        return next((by_root[r] for r in path.parents if r in by_root), None)


def _uint(value, maximum=10**12):
    _require(type(value) is int and 0 <= value <= maximum)
    return value


def _at(strings, index):
    result = strings[_uint(index, len(strings) - 1)]
    _require(isinstance(result, str) and len(result) <= 4096)
    return result


def _model(name):
    _require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.:+/ ()-]{0,255}", name))
    _require(not name.lower().startswith(("sk-", "gho_", "ghp_", "ya29.", "bearer ", "aiza")))
    _require(".." not in name and "//" not in name and name == name.strip())
    return name


def _hash(*parts):
    return hashlib.sha256(json.dumps(parts, separators=(",", ":")).encode()).hexdigest()


def _event(provider, instance, row, session, raw, seen):
    time = _uint(row[0], 253402300799999)
    key = row[8]
    _require(key is None or (isinstance(key, str) and len(key) <= 4096))
    if session.startswith(_EXPORT + "-") or (key and _EXPORT + "-" in key):
        return None
    session_id = _hash(provider, "session", session) if session else _hash(provider, "file", raw)
    if key is None:
        # A tail may move into the main array. Count independent unkeyed calls
        # across both arrays while identifying identical copies in other files.
        seen[session_id, time] += 1
        event_id = _hash(provider, "unkeyed", session_id, time, seen[session_id, time])
    else:
        event_id = _hash(provider, "native", key)
    counts = dict(zip(_TOKENS, map(_uint, row[3:8])))
    _require(time > 0 and counts["reasoning_tokens"] <= counts["output_tokens"])
    return dict(
        event_id=event_id, provider=provider, instance_id=instance,
        timestamp_ms=time, session_id=session_id, rate_model=None,
        cache_creation_1h_tokens=0, speed="standard", reported_cost_usd=None,
        model_calls=1, **counts,
    )


def _merge(target, other):
    """Nightly combines partial copies by componentwise maxima, never addition."""
    for field in (*_TOKENS, "cache_creation_1h_tokens", "model_calls"):
        target[field] = max(target[field], other[field])
    cost = other["reported_cost_usd"]
    if cost is not None:
        target["reported_cost_usd"] = max(target["reported_cost_usd"] or 0, cost)


def _scan_events(data, mapped):
    models, sessions, files = data.get("models"), data.get("sessions"), data.get("files")
    _require(isinstance(models, list) and isinstance(sessions, list) and isinstance(files, dict))
    count = 0
    for raw in sorted(files):
        info = files[raw]
        _require(isinstance(info, dict) and isinstance(info.get("p"), str))
        provider = info["p"]
        if provider not in mapped or provider not in ("codex", "claude"):
            continue
        instance = _owner(mapped[provider], raw)
        if instance is None:
            continue
        seen = Counter()
        for field in ("r", "t"):
            rows = info.get(field)
            _require(isinstance(rows, list))
            count += len(rows)
            _require(count <= _MAX_ROWS)
            for row in rows:
                _require(isinstance(row, list) and 11 <= len(row) <= 15)
                model = _at(models, row[1])
                if provider == "claude" and model == "<synthetic>":
                    continue
                event = _event(provider, instance, row, _at(sessions, row[2]), raw, seen)
                if event is None:
                    continue
                event["model"] = _model(model)
                cost = row[9]
                if cost is not None:
                    _require(type(cost) in (int, float) and 0 <= cost <= 10**9 and math.isfinite(cost))
                    event["reported_cost_usd"] = float(cost)
                event["speed"] = _SPEED[_uint(row[10], 2)]
                if len(row) > 11 and row[11] is not None:
                    event["rate_model"] = _model(_at(models, row[11]))
                if len(row) > 13:
                    event["cache_creation_1h_tokens"] = _uint(row[13], event["cache_creation_tokens"])
                if len(row) > 14:
                    event["model_calls"] = max(1, _uint(row[14], 1_000_000))
                yield event


# Nightly's fallback IDs, used only when the cache lacks a concrete model or hint.
_AG_MODELS = {
    246: "gemini-2.5-pro", 312: "gemini-2.5-flash", 313: "gemini-2.5-flash-thinking",
    329: "gemini-2.5-flash-thinking", 330: "gemini-2.5-flash-lite",
    281: "claude-sonnet-4", 282: "claude-sonnet-4", 290: "claude-opus-4", 291: "claude-opus-4",
    333: "claude-sonnet-4-5", 334: "claude-sonnet-4-5", 340: "claude-haiku-4-5",
    341: "claude-haiku-4-5", 342: "gpt-oss-120b-medium", 1026: "claude-opus-4-6",
    1035: "claude-sonnet-4-6", 1016: "gemini-3.1-pro", 1036: "gemini-3.1-pro",
    1037: "gemini-3.1-pro", 1018: "gemini-3-flash-preview", 1084: "gemini-3-flash-preview",
    1047: "gemini-3-flash-preview", 1020: "gemini-3.5-flash-medium",
    1021: "gemini-3.1-flash-image", 1050: "gemini-3.1-flash-lite",
    1071: "gemini-3.6-flash-high", 1072: "gemini-3.6-flash-medium", 1073: "gemini-3.6-flash-low",
    1132: "gemini-3.5-flash-high", 1133: "gemini-3.5-flash-high",
    1187: "gemini-3.5-flash-extra-low", 1196: "gemini-3.6-flash", 1266: "gemini-3.6-flash",
    1298: "gemini-3.7-flash-high", 1299: "gemini-3.7-flash-medium", 1300: "gemini-3.7-flash-low",
    1301: "gemini-3.7-flash-tiered", 1318: "gemini-3.8-flash-high",
    1319: "gemini-3.8-flash-medium", 1320: "gemini-3.8-flash-low",
    1322: "gemini-3.8-flash-tiered", 1402: "claude-opus-5-5",
    1417: "gemini-4-argon", 1418: "gemini-4-argon", 1419: "gemini-4-argon",
    1427: "gemini-4-carbon", 1437: "gemini-4-carbon", 1525: "gemini-4-hydrogen",
    1526: "gemini-4-hydrogen", 1527: "gemini-4-hydrogen", 1532: "gemini-4-neon",
    1533: "gemini-4-neon", 1537: "gemini-pro-orchestrator-neon",
    1667: "gemini-pro-orchestrator", 1669: "gemini-4-hydrogen-orchestrator",
    1681: "gemini-pro-orchestrator-argon",
}


def _ag_rate(name):
    if re.fullmatch(r"gemini-3-flash-(?:agent(?:-[ab])?|[ab])", name):
        return "gemini-3.5-flash"
    base = re.sub(r"-(?:extra-low|low|medium|high|tiered|control|thinking|agent|orchestrator|trial|n|r)$", "", name)
    return {
        "gemini-3.7-flash-safety-le": "gemini-3.7-flash",
        "gemini-pro-orchestrator-neon": "gemini-4-neon",
        "gemini-pro-orchestrator-argon": "gemini-4-argon",
        "gemini-pro-orchestrator-g1-pro": "gemini-4-argon",
        "gemini-pro-orchestrator": "gemini-4-carbon",
    }.get(name, "gemini-3-flash-preview" if base == "gemini-3-flash" else base)


def _ag_events(data, by_root):
    strings, databases = data.get("strings"), data.get("databases")
    _require(isinstance(strings, list) and isinstance(databases, dict))
    selected, hints = [], {}
    count = 0
    for raw in sorted(databases):
        instance = _owner(by_root, raw)
        if instance is None:
            continue
        db = databases[raw]
        _require(isinstance(db, dict))
        if db.get("n") is True:
            continue
        _require(isinstance(db.get("m"), list) and isinstance(db.get("c"), list))
        count += len(db["c"])
        _require(count <= _MAX_ROWS)
        selected.append((instance, raw, db["c"]))
        for pair in db["m"]:
            _require(isinstance(pair, list) and len(pair) == 2)
            model_id = _uint(pair[0])
            hint = None if pair[1] is None else _model(_at(strings, pair[1]))
            prev = hints.setdefault(model_id, hint)
            if not prev or not hint or _ag_rate(prev) != _ag_rate(hint):
                hints[model_id] = None

    # One request can have several aliases. Resolve the whole connected group
    # before choosing the best timestamp and model, including late bridges.
    candidates, parents, aliases = [], [], {}

    def find(i):
        while parents[i] != i:
            parents[i] = parents[parents[i]]
            i = parents[i]
        return i

    for instance, raw, rows in selected:
        seen = Counter()
        for row in rows:
            _require(isinstance(row, list) and len(row) == 13)
            event = _event("antigravity", instance, row, _at(strings, row[2]), raw, seen)
            if event is None:
                continue
            keys = row[12]
            _require(isinstance(keys, list) and len(keys) <= 64)
            _require(all(isinstance(k, str) and 0 < len(k) <= 4096 for k in keys))
            if any(_EXPORT + "-" in k for k in keys):
                continue
            name = _at(strings, row[1])
            model_id, quality, time_quality = map(_uint, row[9:12])
            if quality != 4 or not name:
                hint = hints.get(model_id)
                if hint:
                    name, quality = hint, 3
                elif model_id not in hints and model_id in _AG_MODELS:
                    name, quality = _AG_MODELS[model_id], 2
            event["model"] = _model(name or (f"antigravity-model-{model_id}" if model_id else "antigravity-unknown"))
            i = len(candidates)
            candidates.append((event, quality, time_quality))
            parents.append(i)
            for key in keys:
                left, right = find(i), find(aliases.setdefault(key, i))
                parents[max(left, right)] = min(left, right)

    for i, (event, quality, time_quality) in enumerate(candidates):
        owner = find(i)
        if i == owner:
            continue
        target, best_model, best_time = candidates[owner]
        if quality > best_model:
            target["model"] = event["model"]
        if (time_quality, -event["timestamp_ms"]) > (best_time, -target["timestamp_ms"]):
            target["timestamp_ms"] = event["timestamp_ms"]
        _merge(target, event)
        candidates[owner] = (target, max(best_model, quality), max(best_time, time_quality))
    for i, (event, _, _) in enumerate(candidates):
        if parents[i] == i:
            base = _ag_rate(event["model"])
            if base != event["model"]:
                event["rate_model"] = _model(base)
            yield event


def read_usage(state_dir: Path, roots: dict[str, tuple[str, Path]], *, since_ms: int) -> list[dict]:
    """Read explicitly mapped profiles. A bad or absent selected cache fails the import."""
    _uint(since_ms, 2**53 - 1)
    mapped = _mapped_roots(state_dir, roots)
    events = {}

    def collect(rows):
        for event in rows:
            prev = events.setdefault(event["event_id"], event)
            if prev is not event:
                _merge(prev, event)

    if mapped.keys() & {"codex", "claude"}:
        collect(_scan_events(_cache(state_dir, _SCAN, _SCAN_VERSION), mapped))
    if "antigravity" in mapped:
        collect(_ag_events(_cache(state_dir, _AG, 1), mapped["antigravity"]))
    return sorted((r for r in events.values() if r["timestamp_ms"] >= since_ms),
                  key=lambda r: (r["timestamp_ms"], r["event_id"]))
