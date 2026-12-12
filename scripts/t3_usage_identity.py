"""Optional, local-only evidence for T3 usage attribution.

Only the caller compares these values with Factory's OAuth identities. They do
not belong in the usage payload, the profile registry or diagnostic output.
"""

from __future__ import annotations

import json
import os
import re
import sqlite3
import stat
import subprocess
import sys
import tempfile
from contextlib import closing
from pathlib import Path

if __package__:
    from .t3_usage_import import _hash
else:
    from t3_usage_import import _hash


def _owned_file(path: Path) -> bool:
    meta = path.lstat()
    return (stat.S_ISREG(meta.st_mode) and meta.st_uid == os.getuid()
            and not meta.st_mode & 0o022 and meta.st_nlink == 1)


def codex_sessions(root: Path) -> dict[str, str]:
    """Use the creator of each session, never the currently signed-in account."""
    if os.name != "posix" or root.name != "sessions":
        return {}
    try:
        if root.resolve(strict=True) != root or not root.is_dir():
            return {}
        db = root.parent / "state_5.sqlite"
        if not _owned_file(db):
            return {}
        # Avoid creating SQLite support files. Only join an existing live WAL
        # if both its index and its log are present and safe to open.
        mode = "?mode=ro&immutable=1"
        wal, shm = Path(str(db) + "-wal"), Path(str(db) + "-shm")
        if os.path.lexists(wal) or os.path.lexists(shm):
            if not (_owned_file(wal) and _owned_file(shm)):
                return {}
            mode = "?mode=ro"
        with closing(sqlite3.connect(db.as_uri() + mode, uri=True, timeout=0.5)) as conn:
            conn.execute("PRAGMA query_only=ON")
            conn.execute("PRAGMA trusted_schema=OFF")
            if not conn.execute("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='threads'").fetchone():
                return {}
            cursor = conn.execute(
                "SELECT id, creator_account_id FROM threads WHERE creator_account_id IS NOT NULL"
            )
            result = {}
            for session, creator in cursor:
                if not (isinstance(session, str) and 0 < len(session) <= 256 and
                        isinstance(creator, str) and re.fullmatch(r"[A-Za-z0-9._:-]{1,160}", creator)):
                    return {}
                key = _hash("codex", "session", session)
                if key in result or len(result) >= 500_000:
                    return {}
                result[key] = creator
            return result
    except (OSError, RuntimeError, sqlite3.Error, ValueError):
        return {}


def _claude_status(home: Path) -> dict:
    # Use only the installed CLI's public status command. Never run a binary
    # from PATH or a profile, or let a custom home inherit the default login.
    binary = (home / ".local/bin/claude").resolve(strict=True)
    if (binary.parent not in (home / ".local/bin", home / ".local/share/claude/versions")
            or not _owned_file(binary)):
        return {}
    with tempfile.TemporaryDirectory() as tmp:
        directory = str(Path(tmp).resolve())
        env = {
            "HOME": str(home), "PATH": "/usr/bin:/bin", "TMPDIR": directory,
            "DISABLE_AUTOUPDATER": "1", "DISABLE_TELEMETRY": "1",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        }
        profile = ('(version 1)(allow default)(deny network*)(deny file-write*)'
                   '(allow file-write* (subpath (param "TEMP_DIR")))')
        status = subprocess.run(
            ["/usr/bin/sandbox-exec", "-D", "TEMP_DIR=" + directory, "-p", profile,
             str(binary), "auth", "status", "--json"],
            cwd=directory, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, timeout=6, check=False,
        )
    if status.returncode or len(status.stdout) > 16_384:
        return {}
    info = json.loads(status.stdout)
    if not (isinstance(info, dict) and info.get("loggedIn") is True and
            info.get("authMethod") == "claude.ai" and info.get("apiProvider") == "firstParty"):
        return {}
    email = info.get("email")
    if (isinstance(email, str) and len(email) <= 160 and email.isprintable()
            and re.fullmatch(r"[^@\s]+@[^@\s]+", email)):
        return {"email": email}
    return {}


def local_identity(provider: str, root: Path) -> dict:
    """Fail closed when a profile has no verifiable local account metadata."""
    if provider == "codex":
        ids = set(codex_sessions(root).values())
        if len(ids) > 1:
            return {"shared": True}
        return {"account_id": next(iter(ids))} if ids else {}
    if provider == "claude" and sys.platform == "darwin":
        try:
            home = Path.home()
            if root == home / ".claude/projects" and root.resolve(strict=True) == root:
                return _claude_status(home)
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError):
            pass
    # Antigravity usage caches do not identify the owner. Never inspect its
    # OAuth state or perform a live provider request to infer an account.
    return {}
