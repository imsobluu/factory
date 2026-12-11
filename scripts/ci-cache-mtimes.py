#!/usr/bin/env python3
"""Content-hashed mtime manifest for safe Cargo workspace caching in CI.

Git checkouts assign every file a fresh mtime, which forces Cargo to recompile
all workspace crates even when restored target artifacts are bit-for-bit up to
date. Conversely, restoring commit timestamps blindly can miss edits when a PR
or rebase carries older commit dates than the cached build.

This helper records (sha256, mtime_ns) for tracked inputs right after a build:
- On restore, files whose SHA-256 matches the cached build get their exact
  recorded mtime back so Cargo treats unchanged crates as Fresh.
- Files whose SHA-256 differs (or that are new) get an mtime strictly newer
  than the cached build so Cargo always recompiles affected crates.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile
import time

MANIFEST_VERSION = 1
IGNORED_PARTS = frozenset({".git", "target", "node_modules", "__pycache__"})
IGNORED_NAMES = frozenset({".DS_Store"})
CLOCK_SKEW_PAD_NS = 5_000_000_000  # 5 seconds


def sha256_file(path: Path) -> str:
    hasher = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def iter_tracked_files(root: Path, inputs: list[str]) -> list[Path]:
    files: set[Path] = set()
    for raw in inputs:
        target = root / raw
        if target.is_symlink() or not target.exists():
            continue
        if target.is_file():
            if target.name not in IGNORED_NAMES:
                files.add(target)
            continue
        for dirpath, dirnames, filenames in os.walk(target):
            dirnames[:] = sorted(d for d in dirnames if d not in IGNORED_PARTS)
            base = Path(dirpath)
            for name in filenames:
                if name in IGNORED_NAMES:
                    continue
                candidate = base / name
                if not candidate.is_symlink() and candidate.is_file():
                    files.add(candidate)
    return sorted(files)


def max_fingerprint_mtime_ns(manifest_path: Path) -> int:
    latest = 0
    parent = manifest_path.parent
    for fp_dir in (parent / ".fingerprint", parent.parent / ".fingerprint"):
        if not fp_dir.is_dir():
            continue
        try:
            with os.scandir(fp_dir) as entries:
                for entry in entries:
                    try:
                        mtime = entry.stat(follow_symlinks=False).st_mtime_ns
                        if mtime > latest:
                            latest = mtime
                    except OSError:
                        pass
        except OSError:
            pass
    return latest


def restore(root: Path, manifest_path: Path, inputs: list[str]) -> tuple[int, int]:
    files = iter_tracked_files(root, inputs)
    if not manifest_path.is_file():
        return (0, len(files))

    now_ns = time.time_ns()
    fp_max_ns = max_fingerprint_mtime_ns(manifest_path)

    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
        if not isinstance(data, dict) or data.get("version") != MANIFEST_VERSION:
            raise ValueError("unsupported manifest version")
        saved_ns = int(data.get("saved_ns", 0))
        recorded = data.get("files")
        if not isinstance(recorded, dict):
            raise ValueError("missing files table")
    except Exception as exc:
        print(
            f"ci-cache-mtimes: ignoring invalid manifest {manifest_path}: {exc}",
            file=sys.stderr,
        )
        bump_ns = max(now_ns, fp_max_ns + CLOCK_SKEW_PAD_NS)
        for path in files:
            os.utime(path, ns=(bump_ns, bump_ns))
        return (0, len(files))

    bump_ns = max(now_ns, saved_ns + CLOCK_SKEW_PAD_NS, fp_max_ns + CLOCK_SKEW_PAD_NS)
    restored = 0
    bumped = 0
    for path in files:
        rel = path.relative_to(root).as_posix()
        digest = sha256_file(path)
        prev = recorded.get(rel)
        if (
            isinstance(prev, list)
            and len(prev) == 2
            and prev[0] == digest
            and isinstance(prev[1], int)
        ):
            os.utime(path, ns=(prev[1], prev[1]))
            restored += 1
        else:
            os.utime(path, ns=(bump_ns, bump_ns))
            bumped += 1
    return (restored, bumped)


def save(root: Path, manifest_path: Path, inputs: list[str]) -> int:
    files = iter_tracked_files(root, inputs)
    recorded: dict[str, list[object]] = {}
    for path in files:
        rel = path.relative_to(root).as_posix()
        recorded[rel] = [sha256_file(path), path.stat().st_mtime_ns]

    saved_ns = max(time.time_ns(), max_fingerprint_mtime_ns(manifest_path))
    payload = {
        "version": MANIFEST_VERSION,
        "saved_ns": saved_ns,
        "files": recorded,
    }
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(dir=manifest_path.parent, prefix=".cache-manifest-")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(payload, handle, separators=(",", ":"), sort_keys=True)
        os.replace(tmp_name, manifest_path)
    except Exception:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise
    return len(recorded)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("restore", "save"))
    parser.add_argument("manifest", type=Path)
    parser.add_argument("paths", nargs="+")
    parser.add_argument("--root", type=Path, default=Path.cwd())
    args = parser.parse_args(argv)
    root = args.root.resolve()
    manifest = args.manifest if args.manifest.is_absolute() else root / args.manifest

    if args.action == "restore":
        restored, bumped = restore(root, manifest, args.paths)
        print(
            f"ci-cache-mtimes: restored {restored} unchanged file(s), bumped {bumped} file(s)"
        )
    else:
        count = save(root, manifest, args.paths)
        print(f"ci-cache-mtimes: recorded {count} file(s) in {manifest}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
