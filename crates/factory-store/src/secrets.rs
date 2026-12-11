//! Host-side filesystem secret store (`state/secrets/<sha256>.bin`) modeled on
//! T3 Code Nightly's `ServerSecretStore`. Secrets are never persisted in SQLite.
use factory_core::{AgentCli, ProviderSecretPayload, Uuid, sha256, valid_provider_instance_id};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

#[derive(Debug, thiserror::Error)]
pub enum SecretStoreError {
    #[error("invalid provider instance id: {0}")]
    InvalidInstanceId(String),
    #[error("symlink rejected at secret store path: {}", .0.display())]
    SymlinkRejected(PathBuf),
    #[error("secret store directory is not a directory: {}", .0.display())]
    InvalidDirectory(PathBuf),
    #[error("secret path is not a regular file: {}", .0.display())]
    InvalidFile(PathBuf),
    #[error("secret store I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("secret payload JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct ServerSecretStore {
    dir: PathBuf,
}

impl ServerSecretStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn secret_path(&self, provider: AgentCli, instance_id: &str) -> PathBuf {
        let key = format!("{}:{instance_id}", provider_key(provider));
        let digest = sha256(key.as_bytes());
        self.dir.join(format!("{digest}.bin"))
    }

    pub fn put(
        &self,
        provider: AgentCli,
        instance_id: &str,
        payload: &ProviderSecretPayload,
    ) -> Result<(), SecretStoreError> {
        validate_instance_id(instance_id)?;
        self.ensure_dir()?;

        let target = self.secret_path(provider, instance_id);
        match fs::symlink_metadata(&target) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SecretStoreError::SymlinkRejected(target));
                }
                if !meta.is_file() {
                    return Err(SecretStoreError::InvalidFile(target));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(SecretStoreError::Io(err)),
        }

        let bytes = serde_json::to_vec(payload)?;
        let tmp_path = self.dir.join(format!(".secret-{}.tmp", Uuid::new_v4()));

        let write_result = (|| -> Result<(), SecretStoreError> {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            #[cfg(unix)]
            {
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);

            match fs::symlink_metadata(&target) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(SecretStoreError::SymlinkRejected(target.clone()));
                }
                Ok(meta) if !meta.is_file() => {
                    return Err(SecretStoreError::InvalidFile(target.clone()));
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(SecretStoreError::Io(err)),
            }

            fs::rename(&tmp_path, &target)?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        #[cfg(unix)]
        if let Ok(dir_file) = fs::File::open(&self.dir) {
            let _ = dir_file.sync_all();
        }

        Ok(())
    }

    pub fn get(
        &self,
        provider: AgentCli,
        instance_id: &str,
    ) -> Result<Option<ProviderSecretPayload>, SecretStoreError> {
        validate_instance_id(instance_id)?;
        if !self.check_dir_exists()? {
            return Ok(None);
        }

        let path = self.secret_path(provider, instance_id);
        let lstat = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(SecretStoreError::Io(err)),
        };
        if lstat.file_type().is_symlink() {
            return Err(SecretStoreError::SymlinkRejected(path));
        }
        if !lstat.is_file() {
            return Err(SecretStoreError::InvalidFile(path));
        }

        let mut file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(SecretStoreError::Io(err)),
        };
        let fmeta = file.metadata()?;
        if !fmeta.is_file() {
            return Err(SecretStoreError::InvalidFile(path));
        }
        #[cfg(unix)]
        if fmeta.dev() != lstat.dev() || fmeta.ino() != lstat.ino() {
            return Err(SecretStoreError::SymlinkRejected(path));
        }

        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        let payload = serde_json::from_slice(&buf)?;
        Ok(Some(payload))
    }

    pub fn delete(&self, provider: AgentCli, instance_id: &str) -> Result<bool, SecretStoreError> {
        validate_instance_id(instance_id)?;
        if !self.check_dir_exists()? {
            return Ok(false);
        }

        let path = self.secret_path(provider, instance_id);
        let lstat = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(SecretStoreError::Io(err)),
        };
        if lstat.file_type().is_symlink() {
            return Err(SecretStoreError::SymlinkRejected(path));
        }
        if !lstat.is_file() {
            return Err(SecretStoreError::InvalidFile(path));
        }

        if let Ok(mut file) = fs::OpenOptions::new().write(true).open(&path) {
            let same_file = file.metadata().is_ok_and(|fmeta| {
                #[cfg(unix)]
                {
                    fmeta.is_file() && fmeta.dev() == lstat.dev() && fmeta.ino() == lstat.ino()
                }
                #[cfg(not(unix))]
                {
                    fmeta.is_file()
                }
            });
            if same_file {
                let mut remaining = lstat.len();
                let zeros = [0u8; 4096];
                while remaining > 0 {
                    let chunk =
                        usize::try_from(remaining.min(zeros.len() as u64)).unwrap_or(zeros.len());
                    if file.write_all(&zeros[..chunk]).is_err() {
                        break;
                    }
                    remaining -= chunk as u64;
                }
                let _ = file.sync_all();
            }
        }

        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(SecretStoreError::SymlinkRejected(path));
            }
            Ok(meta) if !meta.is_file() => {
                return Err(SecretStoreError::InvalidFile(path));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(SecretStoreError::Io(err)),
        }

        match fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(SecretStoreError::Io(err)),
        }
    }

    fn ensure_dir(&self) -> Result<(), SecretStoreError> {
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SecretStoreError::SymlinkRejected(self.dir.clone()));
                }
                if !meta.is_dir() {
                    return Err(SecretStoreError::InvalidDirectory(self.dir.clone()));
                }
                #[cfg(unix)]
                if (meta.permissions().mode() & 0o777) != 0o700 {
                    fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
                }
                Ok(())
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                #[cfg(unix)]
                {
                    let mut builder = fs::DirBuilder::new();
                    builder.recursive(true).mode(0o700);
                    builder.create(&self.dir)?;
                }
                #[cfg(not(unix))]
                {
                    fs::create_dir_all(&self.dir)?;
                }
                let meta = fs::symlink_metadata(&self.dir)?;
                if meta.file_type().is_symlink() {
                    return Err(SecretStoreError::SymlinkRejected(self.dir.clone()));
                }
                if !meta.is_dir() {
                    return Err(SecretStoreError::InvalidDirectory(self.dir.clone()));
                }
                #[cfg(unix)]
                if (meta.permissions().mode() & 0o777) != 0o700 {
                    fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
                }
                Ok(())
            }
            Err(err) => Err(SecretStoreError::Io(err)),
        }
    }

    fn check_dir_exists(&self) -> Result<bool, SecretStoreError> {
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SecretStoreError::SymlinkRejected(self.dir.clone()));
                }
                if !meta.is_dir() {
                    return Err(SecretStoreError::InvalidDirectory(self.dir.clone()));
                }
                Ok(true)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(SecretStoreError::Io(err)),
        }
    }
}

fn provider_key(provider: AgentCli) -> &'static str {
    match provider {
        AgentCli::Codex => "codex",
        AgentCli::Claude => "claude",
        AgentCli::Antigravity => "antigravity",
    }
}

fn validate_instance_id(instance_id: &str) -> Result<(), SecretStoreError> {
    if !valid_provider_instance_id(instance_id) {
        return Err(SecretStoreError::InvalidInstanceId(instance_id.to_owned()));
    }
    Ok(())
}
