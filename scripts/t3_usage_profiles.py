"""Associate Nightly's configured providers with the roots in its usage scan.

Only settings and local directory names are used here. The settings contain no
verified sign-in identity. Never infer one from an editable display name.
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import stat
from collections import defaultdict
from pathlib import Path

_DRIVERS = {"codex": "codex", "claudeAgent": "claude", "antigravity": "antigravity"}
_NAMES = {"codex": "Codex", "claude": "Claude Code", "antigravity": "Antigravity"}
_MAX_SETTINGS = 4 * 1024 * 1024
_UNSAFE = re.compile(
    r"(?:^|[\s(])(?:sk-|gh[opusr]_|github_pat_|ya29\.|aiza|bearer\b|oauth_token|password\b)"
    r"|(?:^|[\s(])[a-z0-9_-]{32,}|\.{2}",
    re.IGNORECASE,
)


def _instances(state: Path) -> dict:
    path = state / "settings.json"
    try:
        meta = path.lstat()
    except FileNotFoundError:
        return {}
    except OSError:
        raise ValueError("Cannot inspect T3 settings") from None
    try:
        if not stat.S_ISREG(meta.st_mode) or not 0 < meta.st_size <= _MAX_SETTINGS:
            raise ValueError
        flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        with os.fdopen(os.open(path, flags), "rb") as stream:
            if not os.path.samestat(meta, os.fstat(stream.fileno())):
                raise ValueError
            data = stream.read(meta.st_size + 1)
        if len(data) != meta.st_size:
            raise ValueError
        settings = json.loads(data)
        instances = settings.get("providerInstances", {}) if isinstance(settings, dict) else None
        if not isinstance(instances, dict) or not all(isinstance(r, dict) for r in instances.values()):
            raise ValueError
        return instances
    except (OSError, ValueError, RecursionError):
        raise ValueError("Cannot read T3 provider settings") from None


def _name(raw, default):
    # Do not publish an address, path, provider key or credential as a label.
    if (not isinstance(raw, str) or not 0 < len(raw.strip()) <= 80 or not raw.isprintable()
            or not re.fullmatch(r"[\w .()+-]+", raw) or _UNSAFE.search(raw)):
        return default
    return raw.strip()


def _home(config, instance, provider):
    value = config.get("homePath", "")
    if not isinstance(value, str):
        return None
    value = value.strip()
    if not value and not (provider == "codex" and config.get("setupMode") == "managed"):
        key = "CODEX_HOME" if provider == "codex" else "CLAUDE_CONFIG_DIR"
        env = instance.get("environment", [])
        if not isinstance(env, list):
            return None
        for entry in env:
            if not isinstance(entry, dict) or entry.get("name") != key:
                continue
            if entry.get("sensitive") or not isinstance(entry.get("value"), str):
                return None
            value = entry["value"].strip()
    if not value:
        return Path.home() / ("." + provider)
    if not value.isprintable() or len(value) > 8192:
        return None
    path = Path(value)
    if value.startswith("~/"):
        path = Path.home() / value[2:]
    return path if path.is_absolute() and ".." not in path.parts else None


def _candidates(state, roots):
    for key, instance in _instances(state).items():
        driver = instance.get("driver")
        provider = _DRIVERS.get(driver) if isinstance(driver, str) else None
        config = instance.get("config", {})
        if (not provider or not key or not isinstance(config, dict)
                or instance.get("enabled", True) is not True or config.get("enabled", True) is not True
                or instance.get("usageAccess") != "allowed"):
            continue
        if provider == "antigravity":
            # Nightly also scans legacy and global directories. Only this
            # managed root is attributable to the configured instance.
            folder = hashlib.sha256(key.encode()).hexdigest()
            base = state / "providers" / "antigravity" / folder / "antigravity-acp"
            path = base / "conversations"
            if (provider, path) not in roots:
                path = base
        else:
            home = _home(config, instance, provider)
            if home is None:
                continue
            path = home / ("sessions" if provider == "codex" else "projects")
        # Nightly records canonical scan roots even for symlinked homes.
        try:
            root = (provider, path.resolve())
        except (OSError, RuntimeError):
            continue
        if root not in roots:
            continue
        # A shadow Codex home can sign into a different account while storing
        # its sessions in the shared home. Avoid probing the shared login.
        shadow = provider == "codex" and (
            config.get("setupMode") == "managed" or bool(config.get("shadowHomePath"))
        )
        yield root, (_name(instance.get("displayName"), _NAMES[provider]), shadow)


def discover_profiles(state_dir: Path, roots: list[tuple[str, Path]]) -> dict[tuple[str, Path], dict]:
    """Keep raw root paths strictly local, using opaque IDs stable across renames."""
    active = set(roots)
    owners = defaultdict(list)
    for root, owner in _candidates(state_dir.expanduser().resolve(), active):
        owners[root].append(owner)
    profiles = {}
    for root in roots:
        provider, path = root
        profile_id = hashlib.sha256(provider.encode() + b"\0" + os.fsencode(path)).hexdigest()
        matches = owners[root]
        shared = len(matches) > 1
        if len(matches) == 1:
            name, shadow = matches[0]
        else:
            kind = "Shared" if shared else "Other"
            name = f"{_NAMES[provider]} ({kind} {profile_id[:8]})"
            shadow = False
        profile = dict(profile_id=profile_id, name=name, account_id=None, email=None,
                       shared=shared, configured=bool(matches))
        if shadow:
            profile["identity_safe"] = False
        profiles[root] = profile
    return profiles
