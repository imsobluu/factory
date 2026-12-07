import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from release import BUNDLES, build_config, collect_assets, write_manifest


class DesktopReleaseTests(unittest.TestCase):
    def test_unsigned_build_uses_default_version_and_disables_updater(self):
        config = build_config("example/factory", None, "")
        self.assertNotIn("version", config)
        self.assertNotIn("plugins", config)
        self.assertNotIn("bundle", config)

    def test_tag_requires_semver_and_a_public_key(self):
        for tag in ("v1", "v01.2.3", "v1.2.3-rc.01"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                build_config("example/factory", tag, "fixture key")
        with self.assertRaises(ValueError):
            build_config("example/factory", "v1.2.3", " ")
        config = build_config("example/factory", "v1.2.3-rc.1", "fixture key")
        self.assertEqual(config["version"], "1.2.3-rc.1")
        self.assertTrue(config["bundle"]["createUpdaterArtifacts"])
        self.assertEqual(config["bundle"]["macOS"]["bundleVersion"], "1.2.3")
        self.assertEqual(config["bundle"]["windows"]["wix"]["version"], "1.2.3")
        self.assertTrue(config["plugins"]["updater"]["requireSignedVersion"])
        self.assertEqual(
            config["plugins"]["updater"]["endpoints"],
            ["https://github.com/example/factory/releases/latest/download/latest.json"],
        )

    def test_collect_and_publish_bundle_specific_updates(self):
        names = {
            "macos-arm64": ["dmg/Factory.dmg", "macos/Factory.app.tar.gz"],
            "windows-x64": ["msi/Factory.msi", "nsis/Factory-setup.exe"],
            "linux-x64": ["appimage/Factory.AppImage", "deb/Factory.deb"],
        }
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            assets = root / "release"
            for platform, bundles in BUNDLES.items():
                for name, (_, _, updater_target) in zip(names[platform], bundles, strict=True):
                    source = root / platform / name
                    source.parent.mkdir(parents=True, exist_ok=True)
                    source.write_text("fixture installer", encoding="utf-8")
                    if updater_target:
                        source.with_name(source.name + ".sig").write_text(
                            f"fixture signature for {updater_target}\n", encoding="utf-8"
                        )
                collect_assets(platform, root / platform, assets, signed=True)
            write_manifest("example/factory", "v1.2.3", assets)
            manifest = json.loads((assets / "latest.json").read_text(encoding="utf-8"))
            self.assertEqual(manifest["version"], "1.2.3")
            expected = {
                "darwin-aarch64-app": "macos-arm64.app.tar.gz",
                "windows-x86_64-msi": "windows-x64.msi",
                "windows-x86_64-nsis": "windows-x64-setup.exe",
                "linux-x86_64-appimage": "linux-x64.AppImage",
                "linux-x86_64-deb": "linux-x64.deb",
            }
            self.assertEqual(set(manifest["platforms"]), set(expected))
            for platform, suffix in expected.items():
                self.assertEqual(manifest["platforms"][platform], {
                    "url": f"https://github.com/example/factory/releases/download/v1.2.3/factory-desktop-{suffix}",
                    "signature": f"fixture signature for {platform}",
                })
            (assets / "latest.json").unlink()
            (assets / "factory-desktop-windows-x64.msi.sig").unlink()
            with self.assertRaises(FileNotFoundError):
                write_manifest("example/factory", "v1.2.3", assets)
            self.assertFalse((assets / "latest.json").exists())

    def test_unsigned_collection_requires_installers_but_skips_signatures(self):
        with TemporaryDirectory() as temporary:
            root = Path(temporary)
            bundles = root / "bundles"
            assets = root / "release"
            with self.assertRaises(ValueError):
                collect_assets("linux-x64", bundles, assets, signed=False)
            for name in ("appimage/Factory.AppImage", "deb/Factory.deb"):
                source = bundles / name
                source.parent.mkdir(parents=True)
                source.write_text("fixture installer", encoding="utf-8")
            collect_assets("linux-x64", bundles, assets, signed=False)
            self.assertEqual(
                {path.name for path in assets.iterdir()},
                {"factory-desktop-linux-x64.AppImage", "factory-desktop-linux-x64.deb"},
            )
