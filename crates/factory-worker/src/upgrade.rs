use crate::{Result, WorkerError};
use factory_core::{
    MAX_RELEASE_ASSET_BYTES, RELEASE_ASSETS, ReleaseManifest, build_id, sha256,
    valid_release_version,
};
use reqwest::{Client, StatusCode, Url};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
    time::Duration,
};

pub(crate) fn coordinator_url(server: &str) -> Result<Url> {
    let base = Url::parse(server).map_err(|e| WorkerError::Invalid(e.to_string()))?;
    if !matches!(base.scheme(), "http" | "https")
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(WorkerError::Invalid("invalid coordinator URL".into()));
    }
    Ok(base)
}

pub(crate) fn endpoint(base: &Url, parts: &[&str]) -> Result<Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| WorkerError::Invalid("invalid coordinator base".into()))?
        .pop_if_empty()
        .extend(["api", "v1"])
        .extend(parts);
    Ok(url)
}

pub(crate) fn trusted_transport(base: &Url) -> bool {
    base.scheme() == "https"
        || base
            .host_str()
            .and_then(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok()
            })
            .is_some_and(|ip| ip.is_loopback())
}

pub(crate) fn lock_installation(executable: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(executable.with_extension("upgrade-lock"))?;
    file.try_lock().map_err(io::Error::from).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            WorkerError::Invalid(
                "this installation is in use by a worker or another upgrade".into(),
            )
        } else {
            e.into()
        }
    })?;
    #[cfg(windows)]
    match fs::remove_file(backup_path(executable)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => tracing::debug!(%e, "could not remove previous executable"),
    }
    Ok(file)
}

pub(crate) fn release_asset() -> Result<&'static str> {
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => RELEASE_ASSETS[0],
        ("linux", "x86_64") if cfg!(target_env = "gnu") => RELEASE_ASSETS[1],
        ("linux", "aarch64") if cfg!(target_env = "gnu") => RELEASE_ASSETS[2],
        ("windows", "x86_64") => RELEASE_ASSETS[3],
        _ => return Err(WorkerError::Invalid("no release for this platform".into())),
    };
    Ok(target)
}

pub(crate) fn update_client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?)
}

async fn download(
    client: &Client,
    url: Url,
    token: Option<&str>,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    let req = client.get(url);
    let mut response = match token {
        Some(token) => req.bearer_auth(token),
        None => req,
    }
    .send()
    .await?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if response.status() != StatusCode::OK {
        response.error_for_status()?;
        return Err(WorkerError::Invalid("unexpected release response".into()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - bytes.len() {
            return Err(WorkerError::Invalid(
                "release response exceeds size limit".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

pub(crate) async fn install_release(
    client: &Client,
    base: &Url,
    token: Option<&str>,
    executable: &Path,
    manifest: &ReleaseManifest,
) -> Result<bool> {
    if !trusted_transport(base) || !valid_release_version(&manifest.target_version) {
        return Err(WorkerError::Invalid(
            "invalid release origin or build ID".into(),
        ));
    }
    if manifest.target_version == build_id() {
        return Ok(false);
    }
    let asset = release_asset()?;
    let hash = manifest
        .sha256
        .get(asset)
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            WorkerError::Invalid("release is missing a valid platform checksum".into())
        })?;
    let url = endpoint(base, &["release", &manifest.target_version, asset])?;
    let bytes = download(client, url, token, MAX_RELEASE_ASSET_BYTES)
        .await?
        .ok_or_else(|| WorkerError::Invalid("release changed during download".into()))?;
    replace_verified(executable, &bytes, hash)?;
    Ok(true)
}

/// Upgrade a stopped worker installation from its Coordinator.
pub async fn upgrade(
    server: &str,
    token: Option<&str>,
    executable: &Path,
) -> Result<Option<String>> {
    let base = coordinator_url(server)?;
    if !trusted_transport(&base) {
        return Err(WorkerError::Invalid(
            "upgrades require HTTPS or a literal loopback address".into(),
        ));
    }
    let _lock = lock_installation(executable)?;
    let client = update_client()?;
    let url = endpoint(&base, &["release"])?;
    let Some(bytes) = download(&client, url, token, 8 * 1024).await? else {
        return Ok(None);
    };
    let Some(manifest) = serde_json::from_slice::<Option<ReleaseManifest>>(&bytes)? else {
        return Ok(None);
    };
    Ok(
        install_release(&client, &base, token, executable, &manifest)
            .await?
            .then_some(manifest.target_version),
    )
}

fn replace_verified(executable: &Path, bytes: &[u8], expected: &str) -> Result<()> {
    if bytes.is_empty() || !sha256(bytes).eq_ignore_ascii_case(expected) {
        return Err(WorkerError::Invalid("release SHA256 mismatch".into()));
    }
    let meta = fs::symlink_metadata(executable)?;
    if !meta.is_file() {
        return Err(WorkerError::Invalid(
            "upgrade target must be a regular file".into(),
        ));
    }
    let dir = executable
        .parent()
        .ok_or_else(|| WorkerError::Invalid("missing executable directory".into()))?;
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged.write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(
                meta.permissions().mode() & 0o777,
            ))?;
    }
    staged.as_file().sync_all()?;
    replace(executable, staged)
}

#[cfg(not(windows))]
fn replace(executable: &Path, staged: tempfile::NamedTempFile) -> Result<()> {
    staged.persist(executable).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(windows)]
fn backup_path(executable: &Path) -> std::path::PathBuf {
    executable.with_extension("previous.exe")
}

#[cfg(windows)]
fn replace(executable: &Path, staged: tempfile::NamedTempFile) -> Result<()> {
    let backup = backup_path(executable);
    // Windows allows renaming the loaded image, but may reject replacing it in place.
    if backup.try_exists()? {
        return Err(WorkerError::Invalid(
            "previous executable is still in use".into(),
        ));
    }
    fs::rename(executable, &backup)?;
    if let Err(error) = staged.persist_noclobber(executable) {
        fs::rename(&backup, executable).map_err(|rollback| {
            WorkerError::Invalid(format!(
                "replacement failed: {}; restore {}: {rollback}",
                error.error,
                backup.display()
            ))
        })?;
        return Err(error.error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_rejects_mismatch_and_replaces_verified_file() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("factory.exe");
        fs::write(&executable, b"old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o750)).unwrap();
        }
        assert!(replace_verified(&executable, b"new", &sha256(b"other")).is_err());
        assert_eq!(fs::read(&executable).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let opened = File::open(&executable).unwrap();
        replace_verified(&executable, b"new", &sha256(b"new")).unwrap();
        assert_eq!(fs::read(&executable).unwrap(), b"new");
        let mut old = Vec::new();
        use std::io::Read;
        (&opened).read_to_end(&mut old).unwrap();
        assert_eq!(old, b"old");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(executable).unwrap().permissions().mode() & 0o777,
                0o750
            );
        }
    }

    #[test]
    fn upgrade_lock_serializes_worker_and_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("factory.exe");
        let lock = lock_installation(&executable).unwrap();
        assert!(lock_installation(&executable).is_err());
        drop(lock);
        assert!(lock_installation(&executable).is_ok());
    }

    #[test]
    fn upgrade_transport_requires_https_off_host() {
        for url in ["https://example.com", "http://127.0.0.1:80", "http://[::1]"] {
            assert!(trusted_transport(&coordinator_url(url).unwrap()));
        }
        assert!(!trusted_transport(
            &coordinator_url("http://example.com").unwrap()
        ));
        assert!(coordinator_url("https://user@example.com").is_err());
    }
}
