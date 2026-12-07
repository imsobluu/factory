# Factory Desktop

Download an installer and its matching `SHA256SUMS` from a versioned [Factory release](https://github.com/imsobluu/factory/releases).

| Platform | Installer | Installation |
| --- | --- | --- |
| Apple Silicon Mac | `factory-desktop-macos-arm64.dmg` | Open the image and drag Factory into Applications. |
| Windows x64 | `factory-desktop-windows-x64.msi` or `factory-desktop-windows-x64-setup.exe` | Run either installer. |
| Linux x64 | `factory-desktop-linux-x64.AppImage` or `factory-desktop-linux-x64.deb` | For the AppImage, make the file executable and run it. For the Debian package, run `sudo apt install ./factory-desktop-linux-x64.deb`. |

Compare the installer's SHA-256 digest to its entry in `SHA256SUMS`. Use `shasum -a 256 <file>` on macOS and Linux, or `Get-FileHash -Algorithm SHA256 <file>` in PowerShell. The macOS `.app.tar.gz` is also available as an updater archive.

### Homebrew Cask

For a public release, save the following as `factory-desktop.rb` in a [local or team tap](https://docs.brew.sh/How-to-Create-and-Maintain-a-Tap). Replace the example version and SHA-256 with values from the same release. Run `brew install --cask <owner>/<tap>/factory-desktop` using your tap's name.

```ruby
cask "factory-desktop" do
  version "1.2.3"
  sha256 "<SHA-256 of factory-desktop-macos-arm64.dmg>"

  url "https://github.com/imsobluu/factory/releases/download/v#{version}/factory-desktop-macos-arm64.dmg"
  name "Factory"
  desc "Factory Operator Console"
  homepage "https://github.com/imsobluu/factory"

  depends_on arch: :arm64
  auto_updates true
  app "Factory.app"
end
```

### Updates

Signed builds check the repository's latest stable GitHub Release at startup. If a newer version is available, Factory offers to download and install the matching package and restart. Tauri verifies the signature and the signed version of the downloaded package before installation. Updating a Debian package may require administrator approval. Local builds and unsigned branch builds start with updates disabled.

The updater needs anonymous access to `latest.json` and the referenced assets. With private GitHub Releases, download and install new versions manually using an account with repository access. Factory does not use Coordinator credentials or GitHub tokens to fetch updates.

### Release configuration

- Configure the `TAURI_UPDATER_PUBLIC_KEY` repository variable with the contents of the Tauri updater public key. Configure the matching `TAURI_SIGNING_PRIVATE_KEY` and, when applicable, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` as Actions secrets. Use the same updater key for releases that should update one another. See [Tauri's updater signing guide](https://v2.tauri.app/plugin/updater/#signing-updates).
- Tag a release as `vMAJOR.MINOR.PATCH`. The tag sets the desktop app version and the updater manifest version. A tag such as `v1.2.3-rc.1` publishes a GitHub prerelease outside the latest stable update channel.
- Run the workflow manually against a version tag to rebuild a signed release. A branch dispatch builds unsigned installers and uploads them as workflow artifacts. A dispatch against `main` also attaches the installers to its commit prerelease.
- For Developer ID distribution on macOS, configure `APPLE_CERTIFICATE` (the base64-encoded Developer ID Application certificate and private key in a P12), `APPLE_CERTIFICATE_PASSWORD`, and `APPLE_SIGNING_IDENTITY` as Actions secrets. Add `APPLE_ID`, `APPLE_PASSWORD` (an app-specific password), and `APPLE_TEAM_ID` for notarization. See [Tauri's macOS signing guide](https://v2.tauri.app/distribute/sign/macos/).
