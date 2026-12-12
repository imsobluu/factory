import json
import os
import sqlite3
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import t3_usage_export as export
else:
    import t3_usage_export as export


def event(provider="codex", **overrides):
    row = dict(origin="factory", event_id="a" * 64, session_id="b" * 64,
               provider=provider, instance_id=provider, model="gemini-3.1-pro",
               timestamp_ms=1_800_000_000_145, uncached_input_tokens=34,
               cached_input_tokens=9, cache_creation_tokens=7, cache_creation_1h_tokens=3,
               output_tokens=12, reasoning_tokens=4, speed="fast", reported_cost_usd=1.23,
               repo="private metadata", token="private metadata", prompt="private metadata")
    return {**row, **overrides}


def fields(data):
    """Decode the two protobuf wire types consumed by the Antigravity scanner."""
    def varint():
        n, shift = 0, 0
        for byte in stream:
            n |= (byte & 127) << shift
            if byte < 128:
                return n
            shift += 7
        raise ValueError("Incomplete field")

    stream = iter(data)
    result = {}
    while stream.__length_hint__():
        key, wire = divmod(varint(), 8)
        if wire == 0:
            result[key] = varint()
        elif wire == 2:
            result[key] = bytes(next(stream) for _ in range(varint()))
        else:
            raise ValueError("Unexpected field")
    return result


@unittest.skipUnless(os.name == "posix", "Directory-descriptor writes require POSIX")
class ExportTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        self.roots = {p: (p, self.base / p) for p in export.EXTENSIONS}
        for _, path in self.roots.values():
            path.mkdir()
        self.codex = self.base / "codex"
        self.directory = self.codex / export.DIRECTORY

    def sync(self, rows):
        return export.sync_exports(rows, self.roots, dry_run=False)

    def test_projection_is_metadata_only_and_stable(self):
        rows = [event(p, event_id=str(i) * 64) for i, p in enumerate(self.roots, 1)]
        preview = export.sync_exports(rows, self.roots)
        self.assertEqual(preview["created"], 3)
        self.assertEqual(len(list(self.base.rglob("*"))), 3)
        self.assertEqual(self.sync(rows), preview)
        files = [p for p in self.base.rglob("*") if p.is_file()]
        times = {p: p.stat().st_mtime_ns for p in files}
        self.assertEqual(self.sync(list(reversed(rows)))["unchanged"], 3)
        self.assertEqual({p: p.stat().st_mtime_ns for p in files}, times)
        for path in files:
            self.assertNotIn(b"private metadata", path.read_bytes())
            self.assertEqual(path.stat().st_mode & 0o077, 0)

        codex = next(self.directory.glob("*.jsonl"))
        meta, context, speed, record = map(json.loads, codex.read_text().splitlines())
        self.assertEqual(meta["payload"]["id"], export.PREFIX + rows[0]["session_id"])
        self.assertEqual(context["payload"]["model"], rows[0]["model"])
        self.assertEqual(speed["payload"]["thread_settings"]["service_tier"], "fast")
        self.assertEqual(record["type"], "token_usage_record")
        self.assertEqual(record["timestamp"], "2027-01-15T08:00:00.145+00:00")
        self.assertEqual(record["payload"]["response_id"], export.PREFIX + rows[0]["event_id"])
        self.assertEqual(record["payload"]["usage"], dict(input_tokens=50,
                         cached_input_tokens=9, cache_write_input_tokens=7,
                         output_tokens=12, reasoning_output_tokens=4))
        claude = json.loads(next((self.base / "claude").rglob("*.jsonl")).read_text())
        self.assertEqual(claude["type"], "assistant")
        self.assertEqual(claude["costUSD"], 1.23)
        self.assertEqual(claude["requestId"], export.PREFIX + rows[1]["event_id"])
        self.assertEqual(claude["message"]["usage"], dict(input_tokens=34,
                         cache_read_input_tokens=9, cache_creation_input_tokens=7,
                         cache_creation=dict(ephemeral_1h_input_tokens=3), output_tokens=12, speed="fast"))

        path = next((self.base / "antigravity").rglob("*.db"))
        self.assertEqual(path.stem, export.PREFIX + rows[2]["session_id"])
        with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
            [(index, metadata)] = db.execute("SELECT idx, metadata FROM steps").fetchall()
        self.assertEqual(index, 0)
        step = fields(metadata)
        self.assertEqual(fields(step[8]), {1: 1_800_000_000, 2: 145_000_000})
        self.assertEqual(fields(step[24]), {12: b"gemini-3.1-pro"})
        self.assertEqual(fields(step[9]), {2: 34, 3: 12, 4: 7, 5: 9, 9: 4,
                         11: (export.PREFIX + rows[2]["event_id"]).encode()})

    def test_shared_root_deduplicates_and_prunes_only_the_managed_snapshot(self):
        self.roots["second"] = self.roots["codex"]
        native = self.codex / "native.jsonl"
        native.write_text("untouched")
        row = event(instance_id="second", event_id="c" * 64, timestamp_ms=1_800_000_000_146)
        rows = [row, event(), event(instance_id="second"), event(instance_id="unknown")]
        result = self.sync(rows)
        self.assertEqual((result["events"], result["duplicates"], result["skipped"]), (2, 1, 1))
        [path] = self.directory.glob("*.jsonl")
        before = path.read_bytes()
        self.assertEqual(before.count(b'"token_usage_record"'), 2)
        self.assertEqual(export.sync_exports([row], self.roots)["updated"], 1)
        self.assertEqual(path.read_bytes(), before)
        self.assertEqual(self.sync([row])["updated"], 1)
        self.assertEqual(path.read_bytes().count(b'"token_usage_record"'), 1)
        self.assertEqual(self.sync([])["removed"], 1)
        self.assertFalse(path.exists())
        self.assertEqual(native.read_text(), "untouched")

    def test_invalid_metadata_cannot_trigger_partial_updates_or_feedback(self):
        self.sync([event()])
        path = next(self.directory.glob("*.jsonl"))
        before = path.read_bytes()
        for row in [event(origin="t3"), event(instance_id="claude"), event(event_id="../bad"),
                    event(model="invalid\nrecord"), event(speed="unknown"), event(timestamp_ms=-1),
                    event(reasoning_tokens=13), event(cache_creation_1h_tokens=8),
                    event(output_tokens=True), event(reported_cost_usd=float("nan"))]:
            with self.assertRaises(ValueError):
                self.sync([row])
        with self.assertRaises(ValueError):
            self.sync([event(), event(output_tokens=99)])
        self.assertEqual(path.read_bytes(), before)

    def test_refuses_unowned_directories_symlinks_hardlinks_and_modified_content(self):
        guard = self.base / "native"
        guard.write_bytes(b"native")
        self.directory.mkdir(mode=0o700)
        with self.assertRaises((ValueError, OSError)):
            self.sync([event()])
        self.directory.rmdir()
        self.directory.symlink_to(self.base)
        with self.assertRaises((ValueError, OSError)):
            self.sync([event()])
        self.directory.unlink()
        link = self.base / "linked"
        link.symlink_to(self.base)
        with self.assertRaises((ValueError, OSError)):
            export.sync_exports([event()], {"codex": ("codex", link / "codex")}, dry_run=False)
        self.sync([event()])
        path = next(self.directory.glob("*.jsonl"))
        for replacement in ("symlink", "hardlink", "modified"):
            path.unlink()
            if replacement == "symlink":
                path.symlink_to(guard)
            elif replacement == "hardlink":
                os.link(guard, path)
            else:
                path.write_text("changed")
            with self.assertRaises((ValueError, OSError)):
                self.sync([])
            self.assertTrue(path.exists())
            self.assertEqual(guard.read_bytes(), b"native")

    def test_interrupted_update_is_recoverable(self):
        self.sync([event()])
        path = next(self.directory.glob("*.jsonl"))
        original = export._atomic

        def fail_write(fd, name, data):
            if name == path.name:
                raise OSError("interrupted")
            original(fd, name, data)

        new = [event(output_tokens=99)]
        with patch.object(export, "_atomic", fail_write), self.assertRaises(OSError):
            self.sync(new)
        self.assertIn(b'"output_tokens":12', path.read_bytes())
        self.assertEqual(self.sync(new)["updated"], 1)
        self.assertIn(b'"output_tokens":99', path.read_bytes())
