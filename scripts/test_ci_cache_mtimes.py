import importlib.util
import os
from pathlib import Path
import tempfile
import unittest

MODULE_PATH = Path(__file__).with_name("ci-cache-mtimes.py")
SPEC = importlib.util.spec_from_file_location("ci_cache_mtimes", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class CiCacheMtimesTest(unittest.TestCase):
    def test_restore_matches_unchanged_and_bumps_changed_even_with_old_clock(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "crates/a/src").mkdir(parents=True)
            keep = root / "crates/a/src/keep.rs"
            edit = root / "crates/a/src/edit.rs"
            keep.write_text("pub const A: u32 = 1;\n", encoding="utf-8")
            edit.write_text("pub const B: u32 = 1;\n", encoding="utf-8")
            manifest = root / "target/release/.cache-manifest.json"

            self.assertEqual(MOD.save(root, manifest, ["crates"]), 2)
            saved_keep_ns = keep.stat().st_mtime_ns

            # Simulate a fresh checkout with brand-new mtimes on keep and an old mtime on edited file.
            keep.write_text("pub const A: u32 = 1;\n", encoding="utf-8")
            os.utime(keep, ns=(saved_keep_ns + 10_000_000_000, saved_keep_ns + 10_000_000_000))
            edit.write_text("pub const B: u32 = 2;\n", encoding="utf-8")
            old_ns = 1_700_000_000_000_000_000
            os.utime(edit, ns=(old_ns, old_ns))
            added = root / "crates/a/src/added.rs"
            added.write_text("pub const C: u32 = 3;\n", encoding="utf-8")
            os.utime(added, ns=(old_ns, old_ns))

            restored, bumped = MOD.restore(root, manifest, ["crates"])
            self.assertEqual((restored, bumped), (1, 2))
            self.assertEqual(keep.stat().st_mtime_ns, saved_keep_ns)
            self.assertGreater(edit.stat().st_mtime_ns, saved_keep_ns)
            self.assertGreater(added.stat().st_mtime_ns, saved_keep_ns)

    def test_corrupt_manifest_fails_safe_by_bumping_all_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "crates").mkdir()
            src = root / "crates/lib.rs"
            src.write_text("pub fn f() {}\n", encoding="utf-8")
            old_ns = 1_700_000_000_000_000_000
            os.utime(src, ns=(old_ns, old_ns))
            manifest = root / "target/debug/.cache-manifest.json"
            manifest.parent.mkdir(parents=True)
            manifest.write_text("{corrupt", encoding="utf-8")

            restored, bumped = MOD.restore(root, manifest, ["crates"])
            self.assertEqual((restored, bumped), (0, 1))
            self.assertGreater(src.stat().st_mtime_ns, old_ns)


if __name__ == "__main__":
    unittest.main()
