"""Identity probes use only synthetic provider metadata in these tests."""

import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import t3_usage_identity as identity, t3_usage_import as inbound
else:
    import t3_usage_identity as identity, t3_usage_import as inbound


@unittest.skipUnless(os.name == "posix", "Local probes use POSIX file metadata")
class IdentityTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.sessions = self.home / ".codex/sessions"
        self.sessions.mkdir(parents=True)
        self.db = self.sessions.parent / "state_5.sqlite"
        self.projects = self.home / ".claude/projects"
        self.projects.mkdir(parents=True)
        self.binary = self.home / ".local/bin/claude"
        self.binary.parent.mkdir(parents=True)
        self.binary.write_text("test fixture")
        self.binary.chmod(0o700)
        home = patch.object(Path, "home", return_value=self.home)
        home.start()
        self.addCleanup(home.stop)

    def index(self, *records):
        with closing(sqlite3.connect(self.db)) as conn, conn:
            conn.execute("CREATE TABLE threads(id TEXT, creator_account_id TEXT)")
            conn.executemany("INSERT INTO threads VALUES (?,?)", records)

    def test_codex_cannot_assign_one_account_to_a_mixed_profile(self):
        self.index(("thread-1", "one"), ("thread-2", "two"), ("thread-3", None))
        original = self.db.read_bytes()
        self.assertEqual(identity.codex_sessions(self.sessions), {
            inbound._hash("codex", "session", "thread-1"): "one",
            inbound._hash("codex", "session", "thread-2"): "two",
        })
        self.assertEqual(identity.local_identity("codex", self.sessions), {"shared": True})
        self.assertEqual(self.db.read_bytes(), original)
        self.assertCountEqual(list(self.db.parent.iterdir()), [self.sessions, self.db])

    def test_codex_single_identity_and_live_wal(self):
        self.index(("one", "account"))
        self.assertEqual(identity.local_identity("codex", self.sessions), {"account_id": "account"})
        with closing(sqlite3.connect(self.db)) as conn:
            conn.execute("PRAGMA journal_mode=WAL")
            conn.execute("INSERT INTO threads VALUES ('two', 'other')")
            conn.commit()
            self.assertEqual(identity.local_identity("codex", self.sessions), {"shared": True})

    def test_missing_duplicate_corrupt_and_symlinked_indexes_are_unknown(self):
        self.assertEqual(identity.local_identity("codex", self.sessions), {})
        self.db.write_bytes(b"invalid")
        self.assertEqual(identity.codex_sessions(self.sessions), {})
        self.db.unlink()
        self.index(("same", "first"), ("same", "second"))
        self.assertEqual(identity.codex_sessions(self.sessions), {})
        self.db.unlink()
        self.index(("one", "first"))
        target = self.db.rename(self.home / "index.db")
        self.db.symlink_to(target)
        self.assertEqual(identity.codex_sessions(self.sessions), {})
        self.db.unlink()
        target.rename(self.db)
        Path(str(self.db) + "-wal").symlink_to(self.db)
        self.assertEqual(identity.codex_sessions(self.sessions), {})

    def test_status_returns_email_only_and_does_not_inherit_secrets(self):
        sample = {"loggedIn": True, "authMethod": "claude.ai", "apiProvider": "firstParty",
                  "email": "example@example.com", "orgId": "not-the-user", "extra": "private"}

        def status(args, **kwargs):
            self.assertEqual(args[0], "/usr/bin/sandbox-exec")
            self.assertIn("(deny network*)", args[args.index("-p") + 1])
            self.assertIn("(deny file-write*)", args[args.index("-p") + 1])
            self.assertEqual(args[-4:], [str(self.binary), "auth", "status", "--json"])
            self.assertNotIn("FACTORY_SERVER_TOKEN", kwargs["env"])
            self.assertNotEqual(kwargs["cwd"], str(self.home))
            self.assertTrue(kwargs["timeout"] > 0)
            return subprocess.CompletedProcess(args, 0, json.dumps(sample).encode())

        with patch.object(sys, "platform", "darwin"), patch.object(subprocess, "run", side_effect=status), \
                patch.dict(os.environ, FACTORY_SERVER_TOKEN="test-only"):
            self.assertEqual(identity.local_identity("claude", self.projects), {"email": sample["email"]})

    def test_unsupported_or_unverified_status_never_binds(self):
        records = [
            subprocess.CompletedProcess([], 0, b"invalid"),
            subprocess.CompletedProcess([], 0, b'{"loggedIn":true,"email":"wrong@example.com","authMethod":"apiKey"}'),
            subprocess.CompletedProcess([], 1, b'{"email":"wrong@example.com"}'),
            subprocess.TimeoutExpired("status", 2),
            FileNotFoundError(),
        ]
        with patch.object(sys, "platform", "darwin"), patch.object(subprocess, "run", side_effect=records):
            for _ in records:
                self.assertEqual(identity.local_identity("claude", self.projects), {})

    def test_no_command_for_other_homes_unknown_providers_or_untrusted_binaries(self):
        with patch.object(sys, "platform", "darwin"), patch.object(subprocess, "run") as run:
            self.assertEqual(identity.local_identity("antigravity", self.projects), {})
            self.assertEqual(identity.local_identity("claude", self.sessions), {})
            self.binary.chmod(0o777)
            self.assertEqual(identity.local_identity("claude", self.projects), {})
            run.assert_not_called()

    @unittest.skipUnless(sys.platform == "darwin", "macOS Seatbelt")
    def test_status_executes_only_inside_a_read_only_sandbox(self):
        self.binary.write_text("""#!/bin/sh
if /usr/bin/touch "$HOME/outside" 2>/dev/null; then exit 1; fi
printf '%s' '{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"test@example.com"}'
""")
        self.assertEqual(identity.local_identity("claude", self.projects), {"email": "test@example.com"})
        self.assertFalse((self.home / "outside").exists())


if __name__ == "__main__":
    unittest.main()
