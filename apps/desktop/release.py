"""Prepare Tauri release settings and assemble the desktop release assets."""

import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import shutil

BUNDLES = {
    "macos-arm64": [
        ("dmg/*.dmg", "macos-arm64.dmg", None),
        ("macos/*.app.tar.gz", "macos-arm64.app.tar.gz", "darwin-aarch64-app"),
    ],
    "windows-x64": [
        ("msi/*.msi", "windows-x64.msi", "windows-x86_64-msi"),
        ("nsis/*-setup.exe", "windows-x64-setup.exe", "windows-x86_64-nsis"),
    ],
    "linux-x64": [
        ("appimage/*.AppImage", "linux-x64.AppImage", "linux-x86_64-appimage"),
        ("deb/*.deb", "linux-x64.deb", "linux-x86_64-deb"),
    ],
}
TAG = re.compile(
    r"v((?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?)"
)


def version_from_tag(tag):
    match = TAG.fullmatch(tag)
    if not match:
        raise ValueError(f"Expected a desktop release tag in the form vMAJOR.MINOR.PATCH: {tag!r}")
    prerelease = match[2]
    if prerelease and any(
        part.isdigit() and len(part) > 1 and part.startswith("0")
        for part in prerelease.split(".")
    ):
        raise ValueError(f"Numeric prerelease identifiers cannot have leading zeroes: {tag!r}")
    return match[1]


def build_config(repo, tag, public_key):
    # CI uses the web output already built and tested by the web job.
    config = {"build": {"beforeBuildCommand": ""}}
    if tag:
        version = version_from_tag(tag)
        config["version"] = version
        if not public_key.strip():
            raise ValueError("Set the TAURI_UPDATER_PUBLIC_KEY repository variable for tagged builds")
        # Installer metadata requires numeric versions even for semver prereleases.
        numeric_version = version.split("-", 1)[0]
        config["bundle"] = {
            "createUpdaterArtifacts": True,
            "macOS": {"bundleVersion": numeric_version},
            "windows": {"wix": {"version": numeric_version}},
        }
        config["plugins"] = {
            "updater": {
                "pubkey": public_key.strip(),
                "endpoints": [f"https://github.com/{repo}/releases/latest/download/latest.json"],
                "requireSignedVersion": True,
            }
        }
    return config


def collect_assets(platform, bundle_dir, output, signed):
    output.mkdir(parents=True, exist_ok=True)
    for pattern, suffix, updater_target in BUNDLES[platform]:
        matches = sorted(bundle_dir.glob(pattern))
        if len(matches) != 1 or not matches[0].is_file() or not matches[0].stat().st_size:
            raise ValueError(f"Expected one nonempty bundle matching {bundle_dir / pattern}")
        source = matches[0]
        destination = output / f"factory-desktop-{suffix}"
        shutil.copyfile(source, destination)
        if signed and updater_target:
            signature = source.with_name(source.name + ".sig")
            if not signature.read_text(encoding="utf-8").strip():
                raise ValueError(f"Empty updater signature for {source.name}")
            shutil.copyfile(signature, destination.with_name(destination.name + ".sig"))


def write_manifest(repo, tag, assets):
    version = version_from_tag(tag)
    platforms = {}
    for bundles in BUNDLES.values():
        for _, suffix, updater_target in bundles:
            name = f"factory-desktop-{suffix}"
            artifact = assets / name
            if not artifact.is_file() or not artifact.stat().st_size:
                raise ValueError(f"Missing or empty desktop release asset: {name}")
            if updater_target:
                signature = (assets / f"{name}.sig").read_text(encoding="utf-8").strip()
                if not signature:
                    raise ValueError(f"Empty updater signature for {name}")
                platforms[updater_target] = {
                    "signature": signature,
                    "url": f"https://github.com/{repo}/releases/download/{tag}/{name}",
                }
    manifest = {
        "version": version,
        "pub_date": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "platforms": platforms,
    }
    (assets / "latest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="command", required=True)
    config = subcommands.add_parser("config")
    config.add_argument("output", type=Path)
    collect = subcommands.add_parser("collect")
    collect.add_argument("platform", choices=BUNDLES)
    collect.add_argument("bundle_dir", type=Path)
    collect.add_argument("output", type=Path)
    manifest = subcommands.add_parser("manifest")
    manifest.add_argument("assets", type=Path)
    args = parser.parse_args()
    tag = os.environ["GITHUB_REF_NAME"] if os.environ["GITHUB_REF_TYPE"] == "tag" else None

    if args.command == "config":
        settings = build_config(
            os.environ["GITHUB_REPOSITORY"], tag, os.getenv("TAURI_UPDATER_PUBLIC_KEY", "")
        )
        args.output.write_text(json.dumps(settings), encoding="utf-8")
    elif args.command == "collect":
        collect_assets(args.platform, args.bundle_dir, args.output, signed=bool(tag))
    elif tag:
        write_manifest(os.environ["GITHUB_REPOSITORY"], tag, args.assets)
    else:
        parser.error("A release tag is required to publish the updater manifest")


if __name__ == "__main__":
    main()
