"""Exercise the read-only importer against synthetic Nightly cache layouts."""

import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import t3_usage_import as usage
else:
    import t3_usage_import as usage


def scan_row(time=100, key="response-private", model=0, session=0):
    return [time, model, session, 20, 30, 10, 50, 15, key, 0.25, 1, 1, None, 5, 2]


def ag_row(time, keys, *, model_id=1537, model=0, quality=0, timestamp_quality=1):
    return [time, model, 1, 20, 30, 10, 50, 15, keys[0], model_id, quality, timestamp_quality, keys]


class UsageImportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.state = Path(temporary.name).resolve()
        self.codex = self.state / "example" / "sessions"
        self.claude = self.state / "example" / "projects"
        self.ag = self.state / "other" / "conversations"
        self.scan = dict(version=18, models=["model-fast", "model", "<synthetic>"],
                         sessions=["private-session", "factory-usage-v1-private-export"], files={})
        self.databases = dict(version=1, strings=["", "private-session", "gemini-3.7-flash-high",
                                                "gemini-3.7-flash-low", "gemini-3-flash-agent-b"], databases={})

    def write(self, name, data):
        (self.state / name).write_text(json.dumps(data), encoding="utf-8")

    def add_scan(self, name, rows, *, tail=(), root=None, provider="codex"):
        self.scan["files"][str((root or self.codex) / name)] = dict(p=provider, r=rows, t=tail)
        self.write(usage._SCAN, self.scan)

    def add_ag(self, name, rows, *, hints=(), root=None):
        self.databases["databases"][str((root or self.ag) / name)] = dict(f="hash", m=hints, c=rows)
        self.write(usage._AG, self.databases)

    def read(self, *, since=0, **roots):
        return usage.read_usage(self.state, roots or {"instance": ("codex", self.codex)}, since_ms=since)

    def test_scan_main_tail_and_cross_profile_copies_preserve_maxima_and_opaque_ids(self):
        copy = scan_row()
        copy[3], copy[6], copy[9], copy[13], copy[14] = 200, 25, 0.5, 9, 3
        other = self.state / "second" / "sessions"
        self.add_scan("2026/one.jsonl", [scan_row()], tail=[scan_row(101, "second")[:11]])
        self.add_scan("two.jsonl", [copy], root=other)
        mapped = dict(second=("codex", other), first=("codex", self.codex))
        first, second = self.read(**mapped)
        self.assertEqual(first["instance_id"], "first")
        self.assertEqual(first["provider"], "codex")
        self.assertEqual(first["model"], "model-fast")
        self.assertEqual(first["rate_model"], "model")
        self.assertEqual(first["speed"], "fast")
        self.assertEqual(first["model_calls"], 3)
        self.assertEqual(first["reported_cost_usd"], 0.5)
        self.assertEqual([first[k] for k in usage._TOKENS], [200, 30, 10, 50, 15])
        self.assertEqual(first["cache_creation_1h_tokens"], 9)
        self.assertIsNone(second["rate_model"])
        self.assertEqual(second["model_calls"], 1)
        self.assertEqual(second["cache_creation_1h_tokens"], 0)
        self.assertNotEqual(first["event_id"], second["event_id"])
        self.assertEqual(first["session_id"], second["session_id"])
        for key in ("event_id", "session_id"):
            self.assertRegex(first[key], "^[0-9a-f]{64}$")
        self.assertNotIn("private", json.dumps([first, second]))
        self.assertNotIn(str(self.state), json.dumps([first, second]))
        self.assertEqual(self.read(since=101, **mapped), [second])
        self.scan["files"] = dict(reversed(self.scan["files"].items()))
        self.write(usage._SCAN, self.scan)
        self.assertEqual(self.read(**mapped), [first, second])

    def test_unkeyed_records_survive_tail_promotion_and_copied_files_once(self):
        row = scan_row(key=None)
        self.add_scan("a", [row], tail=[row])
        before = self.read()
        self.assertEqual(len(before), 2)
        self.assertNotEqual(before[0]["event_id"], before[1]["event_id"])
        self.add_scan("a", [row, row])
        self.add_scan("b", [row, row])
        self.assertEqual(self.read(), before)

    def test_explicit_roots_only_and_export_loop_prevention(self):
        self.add_scan("a", [scan_row(), scan_row(key="factory-usage-v1-abc"),
                            scan_row(key="export", session=1)])
        self.add_scan("factory-usage-v1/file.jsonl", [scan_row(key="export-from-folder")])
        self.add_scan("file", [["ignored"]], root=self.codex.with_name("sessions-other"))
        self.add_scan("file", [["ignored"]], provider="other")
        self.add_scan("proj/file", [scan_row(), scan_row(model=2, key="synthetic")],
                      root=self.claude, provider="claude")
        self.assertEqual(len(self.read()), 1)
        both = self.read(a=("codex", self.codex), b=("claude", self.claude))
        self.assertEqual({e["instance_id"] for e in both}, {"a", "b"})
        self.assertEqual(len(both), 2)
        self.assertNotEqual(both[0]["session_id"], both[1]["session_id"])

    def test_ag_connected_aliases_choose_best_time_and_model_across_files(self):
        early = ag_row(10, ["request-private"])
        precise = ag_row(50, ["run-private"], model=2, quality=4, timestamp_quality=2)
        precise[3] = 100
        bridge = ag_row(40, ["generation-private", "request-private", "run-private"], timestamp_quality=2)
        bridge[6] = 80
        self.add_ag("a.db", [early, precise])
        self.add_ag("b.db", [bridge])
        self.add_ag("factory-usage-v1/db.db", [ag_row(42, ["copy"])])
        self.add_ag("factory-usage-v1-renamed.db", [ag_row(43, ["copy-2"])])
        self.add_ag("copy.db", [ag_row(44, ["a", "factory-usage-v1-abc"])])
        self.add_ag("file.db", [ag_row(45, ["unmapped"])], root=self.state / "unmapped")
        event, = self.read(x=("antigravity", self.ag))
        self.assertEqual(event["model"], "gemini-3.7-flash-high")
        self.assertEqual(event["rate_model"], "gemini-3.7-flash")
        self.assertEqual(event["timestamp_ms"], 40)
        self.assertEqual(event["output_tokens"], 80)
        self.assertEqual(event["uncached_input_tokens"], 100)
        self.assertIsNone(event["reported_cost_usd"])
        self.assertNotIn("private", json.dumps(event))
        self.assertEqual(self.read(since=41, x=("antigravity", self.ag)), [])

    def test_ag_hint_conflicts_builtin_and_rate_aliases(self):
        self.add_ag("a.db", [ag_row(1, ["1"]), ag_row(2, ["2"], model_id=246),
                             ag_row(3, ["3"], model_id=312), ag_row(4, ["4"], model_id=0),
                             ag_row(5, ["5"], model_id=0, quality=4, model=4)],
                    hints=[[246, 2], [312, 2]])
        self.add_ag("b.db", [], hints=[[246, 3], [312, 4]])
        events = self.read(x=("antigravity", self.ag))
        self.assertEqual([(r["model"], r["rate_model"]) for r in events], [
            ("gemini-pro-orchestrator-neon", "gemini-4-neon"),
            ("gemini-3.7-flash-high", "gemini-3.7-flash"),
            ("antigravity-model-312", None),
            ("antigravity-unknown", None),
            ("gemini-3-flash-agent-b", "gemini-3.5-flash"),
        ])

    def test_discovery_without_summary_uses_scan_metadata_and_named_ancestors(self):
        self.assertEqual(usage.discover_roots(self.state), [])
        with self.assertRaisesRegex(ValueError, "summary is missing"):
            usage.discover_roots(self.state, require_complete=True)
        self.scan["sources"] = {"codex\0source": {"dir": str(self.codex)}}
        self.add_scan("folder/subagents/file", [], provider="claude", root=self.claude)
        self.add_ag("sub/file.db", [])
        self.assertEqual(usage.discover_roots(self.state),
                         [("antigravity", self.ag), ("claude", self.claude), ("codex", self.codex)])

    def test_latest_summary_limits_active_roots_and_includes_empty_profiles(self):
        def source(provider, root, status):
            return dict(status=status, fingerprint=dict(provider=provider, resolvedHomePath=str(root)))

        before = [source("claude", self.claude, "ok")]
        after = [source("codex", self.codex, "ok"), source("antigravity", self.ag, "partial"),
                 source("claude", self.claude, "missing")]
        self.write(usage._SUMMARY, dict(version=1, entries=[
            dict(summary=dict(readAt="2026-01-02", sources=after)),
            dict(summary=dict(readAt="2026-01-01", sources=before)),
        ]))
        self.add_scan("example", [scan_row()])
        self.assertEqual(usage.discover_roots(self.state), [("antigravity", self.ag), ("codex", self.codex)])
        with self.assertRaisesRegex(ValueError, "incomplete"):
            usage.discover_roots(self.state, require_complete=True)
        self.assertEqual(len(self.read()), 1)
        with self.assertRaisesRegex(ValueError, "accessible"):
            self.read(other=("claude", self.claude))
        after[1]["status"] = "ok"
        self.write(usage._SUMMARY, dict(version=1, entries=[dict(summary=dict(readAt="2026-01-02", sources=after))]))
        self.assertEqual(usage.discover_roots(self.state, require_complete=True),
                         [("antigravity", self.ag), ("codex", self.codex)])

    def test_coverage_uses_latest_mapped_boundary_and_rejects_unknown_coverage(self):
        roots = dict(a=("codex", self.codex), b=("claude", self.claude), c=("antigravity", self.ag))
        self.assertEqual(usage.earliest_complete_ms(self.state, {"c": roots["c"]}), 0)
        self.add_scan("file", [scan_row()])
        with self.assertRaisesRegex(ValueError, "coverage"):
            usage.earliest_complete_ms(self.state, roots)
        self.scan["coveredSince"] = {f"codex\0{self.codex}": 123, "codex\0/other": 1000}
        self.write(usage._SCAN, self.scan)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            usage.earliest_complete_ms(self.state, roots)
        self.scan["coveredSince"][f"claude\0{self.claude}"] = 456
        self.write(usage._SCAN, self.scan)
        self.assertEqual(usage.earliest_complete_ms(self.state, roots), 456)

    def test_complete_snapshot_rejects_refreshing_sources_and_stale_scan_stamp(self):
        self.add_scan("file", [scan_row()])
        meta = (self.state / usage._SCAN).stat()
        source = dict(status="ok", refreshing=True, fingerprint=dict(
            provider="codex", resolvedHomePath=str(self.codex)))
        summary = dict(version=1, scanCacheSize=meta.st_size, scanCacheMtimeMs=meta.st_mtime_ns / 1_000_000,
                       entries=[dict(summary=dict(readAt="2026-01-02", sources=[source]))])
        self.write(usage._SUMMARY, summary)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            usage.discover_roots(self.state, require_complete=True)
        source["refreshing"] = False
        self.write(usage._SUMMARY, summary)
        self.assertEqual(usage.discover_roots(self.state, require_complete=True), [("codex", self.codex)])
        self.add_scan("new", [scan_row()])
        with self.assertRaisesRegex(ValueError, "out of date"):
            usage.discover_roots(self.state, require_complete=True)

    def test_missing_malformed_oversized_and_symlink_caches_fail_closed(self):
        with self.assertRaisesRegex(ValueError, "missing"):
            self.read()
        self.write(usage._SCAN, dict(version=17))
        with self.assertRaises(ValueError):
            self.read()
        self.add_scan("ok", [scan_row()])
        with patch.object(usage, "_MAX_BYTES", 1), self.assertRaises(ValueError):
            self.read()
        path = self.state / usage._SCAN
        path.write_bytes(b"{invalid")
        with self.assertRaises(ValueError):
            self.read()
        target = path.rename(self.state / "target")
        path.symlink_to(target)
        with self.assertRaises(ValueError):
            self.read()

    def test_ambiguous_mappings_rejected(self):
        for other in (self.codex, self.codex / "child", self.codex.parent):
            with self.subTest(other=other), self.assertRaisesRegex(ValueError, "Overlapping"):
                self.read(a=("codex", self.codex), b=("codex", other))
        with self.assertRaisesRegex(ValueError, "Invalid T3 provider"):
            self.read(**{"bad/path": ("codex", self.codex)})

    def test_bad_indices_counters_costs_and_models_rejected(self):
        for index, invalid in [(0, -1), (1, -1), (2, True), (3, 10**12 + 1), (4, 0.1), (5, -1),
                               (7, 99), (8, {}), (9, float("nan")), (9, -1), (10, 3), (11, 99),
                               (13, 11), (14, 1_000_001)]:
            row = scan_row()
            row[index] = invalid
            self.add_scan("test", [row])
            with self.subTest(index=index), self.assertRaises(ValueError):
                self.read()
        for name in ("", "model\nunsafe", "/private/path", "../secret", "x" * 257, "bearer secret"):
            self.scan["models"][0] = name
            self.add_scan("test", [scan_row()])
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.read()


if __name__ == "__main__":
    unittest.main()
