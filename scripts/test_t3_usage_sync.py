"""Exercise the bridge with a loopback coordinator and synthetic caches only."""

import hashlib
import io
import json
import os
import tempfile
import threading
import unittest
from contextlib import redirect_stderr, redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest.mock import patch
from urllib.parse import parse_qs, urlsplit

if __package__:
    from . import t3_usage_sync as bridge
else:
    import t3_usage_sync as bridge


DAY = bridge.DAY_MS
NOW = 21_000 * DAY + 123_456
CURSOR = "01234567-1234-4567-89ab-0123456789ab"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def respond(self, data, status=200):
        body = json.dumps(data).encode()
        self.send_response(status)
        if status == 302:
            self.send_header("Location", "/forbidden")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        api = self.server
        api.calls.append(self.path)
        if self.headers["Authorization"] != "Bearer test-only":
            return self.respond({}, 401)
        if api.redirect:
            return self.respond("private diagnostic", 302)
        if self.path == bridge.API + "?source=" + api.source:
            data = dict(version=1, days=api.days, instances=api.instances)
            if api.mapping:
                data.update(profile_mapping=1, identity_keys=api.keys, profiles=api.profiles)
            return self.respond(data)
        if self.path == bridge.API + "/native":
            return self.respond(api.pages[0])
        if self.path == bridge.API + "/native?after=" + CURSOR:
            return self.respond(api.pages[1])
        self.respond({}, 404)

    def do_POST(self):
        api = self.server
        parts = urlsplit(self.path)
        query = parse_qs(parts.query)
        if api.mapping and parts.path == bridge.API + "/profiles":
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            api.registrations.append(payload)
            api.profiles = []
            for p in payload["profiles"]:
                mode, instance = api.modes.get(p["name"], ("auto", p["detection"].get("instance_id")))
                api.profiles.append(dict(profile_id=p["profile_id"], source=api.source,
                    provider=p["provider"], active=True, mode=mode, instance_id=instance,
                    session_matching=p["session_matching"], reason="shared" if p["shared"] else "identity"))
            return self.respond(dict(profiles=api.profiles))
        if (parts.path != bridge.API or query.get("source") != [api.source]
                or self.headers["Content-Type"] != "application/json"
                or self.headers["Authorization"] != "Bearer test-only"):
            return self.respond({}, 400)
        body = self.rfile.read(int(self.headers["Content-Length"]))
        day = query["day"][0]
        api.uploads.append((day, body))
        api.days[day] = hashlib.sha256(body).hexdigest()
        self.respond(dict(count=len(json.loads(body))))


def native(instance, key):
    return dict(origin="factory", instance_id=instance, provider="codex", event_id=key * 64,
                session_id=key * 64, timestamp_ms=NOW, model="gpt-synthetic",
                uncached_input_tokens=20, cached_input_tokens=5, cache_creation_tokens=0,
                cache_creation_1h_tokens=0, output_tokens=8, reasoning_tokens=3, speed="fast")


def scan(ms, key):
    return [ms, 0, 0, 10, 5, 0, 8, 0, key, None, 0]


@unittest.skipUnless(os.name == "posix", "Secure sidecar writes require POSIX")
class SyncTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name).resolve()
        self.state = base / "userdata"
        self.first, self.second = base / "one" / "sessions", base / "two" / "sessions"
        for path in (self.first, self.second, self.state):
            path.mkdir(parents=True)
        (base / "usage-host-id").write_text("private-machine\n")
        self.sources = [dict(status="ok", fingerprint=dict(provider="codex", resolvedHomePath=str(p)))
                        for p in (self.first, self.second)]
        rows = [scan(NOW, "private-new"), scan(NOW - DAY, "private-yesterday"),
                scan(20_908 * DAY, "private-old"), scan(20_908 * DAY - 1, "expired"),
                scan(NOW + 1, "future"), scan(NOW, "factory-usage-v1-echo")]
        self.scan = dict(version=19, models=["gpt-synthetic"], sessions=["private-session"],
                         coveredSince={"codex\0" + str(p): 0 for p in (self.first, self.second)},
                         files={str(self.first / "private.jsonl"): dict(p="codex", r=rows, t=[]),
                                str(self.second / "private.jsonl"): dict(p="codex", r=[scan(NOW, "private-b")], t=[])})
        self.write_cache()
        api = self.api = HTTPServer(("127.0.0.1", 0), Handler)
        api.source = hashlib.sha256(b"private-machine").hexdigest()
        api.days, api.uploads, api.calls, api.redirect = {}, [], [], False
        api.mapping, api.profiles, api.registrations, api.modes = False, [], [], {}
        api.instances = [dict(id=i, provider="codex") for i in ("a", "b")]
        api.pages = [dict(events=[native("a", "a")], next=CURSOR),
                     dict(events=[native("b", "b")], next=None)]
        thread = threading.Thread(target=api.serve_forever, args=(0.01,), daemon=True)
        thread.start()
        self.addCleanup(api.server_close)
        self.addCleanup(thread.join)
        self.addCleanup(api.shutdown)
        self.server = "http://127.0.0.1:" + str(api.server_port)
        env = patch.dict(os.environ, FACTORY_SERVER_TOKEN="test-only", FACTORY_SERVER_URL=self.server)
        env.start()
        self.addCleanup(env.stop)
        clock = patch.object(bridge.time, "time_ns", return_value=NOW * 1_000_000)
        clock.start()
        self.addCleanup(clock.stop)

    def write_cache(self):
        summary = dict(version=1, entries=[dict(summary=dict(readAt="latest", sources=self.sources))])
        (self.state / "usage-summary-cache-v1.json").write_text(json.dumps(summary))
        (self.state / "usage-scan-cache-v19.json").write_text(json.dumps(self.scan))

    def sync(self, **kwargs):
        return bridge.sync(self.server, self.state, **kwargs)

    def test_only_current_scan_is_accepted_and_diagnostics_are_private(self):
        scan = self.state / "usage-scan-cache-v19.json"
        scan.rename(self.state / "usage-scan-cache-v18.json")
        summary = self.state / "usage-summary-cache-v1.json"
        summary.write_text(json.dumps(dict(json.loads(summary.read_text()), scanCacheSize=123)))
        error = io.StringIO()
        with redirect_stderr(error):
            self.assertEqual(bridge.main(["--state-dir", str(self.state), "--apply"]), 1)
        self.assertIn("scan v19 is missing", error.getvalue())
        self.assertNotIn(str(self.state), error.getvalue())
        self.write_cache()
        scan.write_text(json.dumps(dict(self.scan, version=18)))
        error = io.StringIO()
        with redirect_stderr(error):
            self.assertEqual(bridge.main(["--state-dir", str(self.state), "--apply"]), 1)
        self.assertIn("requires v19", error.getvalue())
        self.assertNotIn("private-session", error.getvalue())
        self.assertEqual(self.api.uploads, [])

    def test_round_trip_is_private_idempotent_and_bounded_by_utc_day(self):
        plan = self.sync()
        self.assertEqual((plan["imports"], plan["days"], plan["events"]), (4, 3, 2))
        self.assertEqual(self.api.uploads, [])
        self.assertEqual(list(self.first.iterdir()), [])
        counts = self.sync(apply=True)
        self.assertEqual({**plan, "applied": 1}, counts)
        self.assertEqual([k for k, _ in self.api.uploads], ["20908", "20999", "21000"])
        for day, body in self.api.uploads:
            self.assertNotIn(b"private", body)
            self.assertNotIn(str(self.state.parent).encode(), body)
            for event in json.loads(body):
                self.assertIsNone(event["instance_id"])
                self.assertEqual(event["timestamp_ms"] // DAY, int(day))
        self.assertEqual(len(list(self.first.rglob("*.jsonl"))), 2)
        self.assertEqual(list(self.second.iterdir()), [])
        counts = self.sync(apply=True)
        self.assertEqual((counts["days"], counts["unchanged"]), (0, 2))
        self.assertEqual(len(self.api.uploads), 3)
        next(iter(self.scan["files"].values()))["r"][0][3] += 1
        self.write_cache()
        self.assertEqual(self.sync(apply=True)["days"], 1)
        self.assertEqual([d for d, _ in self.api.uploads[3:]], ["21000"])

    def test_explicit_accounts_relocate_owned_files_and_disconnected_exports_are_retired(self):
        self.sync(apply=True)
        result = self.sync(bindings=["b=" + str(self.second)], apply=True)
        self.assertEqual((result["created"], result["removed"]), (1, 1))
        self.assertEqual(len(list(self.second.rglob("*.jsonl"))), 1)
        self.assertCountEqual([e["instance_id"] for e in json.loads(self.api.uploads[-1][1])], [None, "b"])
        for binds in (["unknown=" + str(self.second)], ["a=/unknown"],
                      ["a=" + str(self.first), "b=" + str(self.first)]):
            with self.assertRaises(bridge.SyncError):
                self.sync(bindings=binds, apply=True)
        self.api.instances = []
        self.api.pages = [dict(events=[], next=None)]
        self.assertEqual(self.sync(apply=True)["removed"], 2)

    def test_shorter_history_and_import_only_preserve_remote_days_and_local_projections(self):
        self.scan["coveredSince"]["codex\0" + str(self.second)] = (20_999 * DAY) + 1
        self.write_cache()
        self.api.days["20998"] = "0" * 64
        result = self.sync(apply=True, import_only=True)
        self.assertEqual((result["days"], result["imports"]), (1, 2))
        self.assertEqual(len(self.api.calls), 1)
        self.assertEqual([d for d, _ in self.api.uploads], ["21000"])
        self.assertEqual(list(self.first.iterdir()), [])

    def test_partial_errors_and_loops_cannot_clear_or_upload(self):
        self.sync(apply=True)
        self.api.uploads.clear()
        self.api.days.clear()
        self.sources[0]["status"] = "partial"
        self.write_cache()
        with self.assertRaises(ValueError):
            self.sync(apply=True)
        self.sources[0]["status"] = "ok"
        self.write_cache()
        for page in (dict(events=[]), dict(events=[native("b", "b")], next=CURSOR),
                     dict(events=[{**native("b", "b"), "origin": "t3"}], next=None)):
            self.api.pages[1] = page
            with self.assertRaises(bridge.SyncError):
                self.sync(apply=True)
        self.assertEqual(self.api.uploads, [])
        self.assertEqual(len(list(self.first.rglob("*.jsonl"))), 2)

    def test_all_days_checked_before_any_upload(self):
        for setting in ("MAX_EVENTS", "MAX_BYTES"):
            with patch.object(bridge, setting, 1 if setting == "MAX_EVENTS" else 500):
                with self.assertRaises(bridge.SyncError):
                    self.sync(import_only=True, apply=True)
        self.assertEqual(self.api.uploads, [])

    def test_environment_no_redirects_no_sensitive_errors_or_metrics(self):
        args = ["--state-dir", str(self.state)]
        output = io.StringIO()
        with redirect_stdout(output):
            self.assertEqual(bridge.main(args), 0)
        self.assertTrue(all(type(n) is int for n in json.loads(output.getvalue()).values()))
        self.api.calls.clear()
        self.api.redirect = True
        error = io.StringIO()
        with redirect_stderr(error):
            self.assertEqual(bridge.main(args + ["--apply"]), 1)
            self.assertEqual(bridge.main(args + ["--server", "https://private:password@example.org"]), 1)
            with self.assertRaises(SystemExit):
                bridge.main(["--token", "private-token"])
        self.assertEqual(len(self.api.calls), 1)
        for value in ("private", "test-only", "password", str(self.state)):
            self.assertNotIn(value, error.getvalue())

    def test_server_must_be_secure_and_host_identity_is_stable(self):
        for bad in ("http://factory.example", "http://192.0.2.1", "http://localhost@outside",
                    "https://host/path", "https://host?token=bad", "https://host/#key",
                    "http://127.0.0.1:0", "https://host\n", "file:///tmp"):
            with self.assertRaises(bridge.SyncError):
                bridge._endpoint(bad)
        for ok in ("https://factory.example:8888/", "http://127.0.0.1", "http://[::1]", "http://localhost"):
            bridge._endpoint(ok)
        host = self.state.parent / "usage-host-id"
        host.unlink()
        self.assertEqual(bridge._source(self.state), bridge._source(self.state))
        self.assertNotEqual(bridge._source(self.state), bridge._source(self.state.parent / "other"))
        host.symlink_to(self.state / "usage-summary-cache-v1.json")
        with self.assertRaises(bridge.SyncError):
            bridge._source(self.state)

    def test_mapped_round_trip_retains_session_evidence_and_private_ids(self):
        configs = {"custom-" + instance: dict(driver="codex", usageAccess="allowed",
                    displayName="Codex " + instance, config={"homePath": str(root.parent)})
                   for instance, root in (("a", self.first), ("b", self.second))}
        (self.state / "settings.json").write_text(json.dumps({"providerInstances": configs}))
        api = self.api
        api.mapping = True
        api.keys = [dict(id=i, version=i * 64, display_hash=None,
                         fingerprint="acct_" + bridge._sha(("codex:private-id-" + i).encode())[:12])
                    for i in ("a", "b")]
        sid = bridge.inbound._hash("codex", "session", "private-session")
        owners = {self.first: {sid: "private-id-a", "other": "private-id-b"},
                  self.second: {sid: "private-id-b"}}
        with patch.object(bridge.matching.identity, "codex_sessions", side_effect=owners.get):
            self.assertEqual(self.sync()["imports"], 4)
            self.assertEqual(api.registrations, [])
            counts = self.sync(apply=True)
            self.assertEqual(counts["created"], 2)
            self.assertEqual(len(list(self.first.rglob("*.jsonl"))), 1)
            self.assertEqual(len(list(self.second.rglob("*.jsonl"))), 1)
            request = api.registrations[0]
            self.assertEqual(request["source"], api.source)
            self.assertTrue(request["profiles"][0]["shared"])
            self.assertFalse(request["profiles"][1]["shared"])
            self.assertEqual(request["profiles"][1]["detection"]["instance_id"], "b")
            uploaded = [r for _, body in api.uploads for r in json.loads(body)]
            self.assertCountEqual([e["instance_id"] for e in uploaded], ["a", "a", "a", "b"])
            self.assertEqual({e["profile_id"] for e in uploaded},
                             {p["profile_id"] for p in request["profiles"]})
            for event in uploaded:
                self.assertEqual(event["session_version"], event["instance_id"] * 64)
            for raw in (json.dumps(uploaded), json.dumps(request)):
                for forbidden in ("private", str(self.state.parent), "custom-a", "fingerprint"):
                    self.assertNotIn(forbidden, raw)
            self.assertEqual(self.sync(apply=True)["days"], 0)
            # A manual choice takes priority over automatic outbound placement.
            api.modes = {"Codex a": ("manual", "b"), "Codex b": ("manual", "a")}
            counts = self.sync(apply=True)
            self.assertEqual((counts["created"], counts["removed"], counts["days"]), (2, 2, 0))
            # Assignments are report-time choices. No daily re-upload is needed.
            api.modes = {"Codex a": ("unmapped", None), "Codex b": ("unmapped", None)}
            counts = self.sync(apply=True)
            self.assertEqual((counts["removed"], counts["skipped"]), (2, 2))
            owners[self.first] = {}
            with self.assertRaises(bridge.SyncError):
                self.sync(apply=True)
            self.assertEqual(len(api.uploads), 3)

    def test_no_export_into_unverified_or_ambiguous_single_user_folder(self):
        api = self.api
        api.mapping = True
        api.keys = []
        configs = {i: dict(driver="codex", usageAccess="allowed", displayName=i,
                          config={"homePath": str(root.parent)})
                   for i, root in (("a", self.first), ("b", self.second))}
        (self.state / "settings.json").write_text(json.dumps({"providerInstances": configs}))
        counts = self.sync(apply=True)
        self.assertEqual(counts["skipped"], 2)
        self.assertFalse(list(self.first.rglob("*.jsonl")))
        self.assertFalse(list(self.second.rglob("*.jsonl")))

    def test_local_matching_rejects_duplicates_and_conflicting_evidence(self):
        match = bridge.matching._match
        keys = {"one": dict(fingerprint="acct_" + bridge._sha(b"codex:account")[:12],
                            display_hash=bridge._sha(b"person@example.org"), version="a" * 64),
                "two": dict(display_hash=bridge._sha(b"other@example.org"), version="b" * 64)}
        self.assertEqual(match("codex", {}, keys)["kind"], "none")
        self.assertEqual(match("codex", {"account_id": "account"}, keys)["instance_id"], "one")
        self.assertEqual(match("codex", {"email": " PERSON@EXAMPLE.ORG "}, keys)["instance_id"], "one")
        self.assertEqual(match("codex", {"account_id": "account", "email": "other@example.org"},
                               keys)["kind"], "ambiguous")
        keys["copy"] = dict(keys["one"])
        self.assertEqual(match("codex", {"email": "person@example.org"}, keys)["kind"], "ambiguous")
        self.assertEqual(match("codex", {"account_id": "missing"}, keys)["kind"], "unmatched")


if __name__ == "__main__":
    unittest.main()
