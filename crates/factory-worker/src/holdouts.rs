use crate::{Result, WorkerError};
use factory_core::{
    holdout_bundle::{self, Bundle},
    sha256,
};
use rustix::fs::{Mode, OFlags, openat};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(crate) struct Cache {
    _lock: File,
    directory: File,
}

impl Cache {
    pub(crate) fn lock(root: &Path, repo: &str) -> Result<Self> {
        if !holdout_bundle::valid_component(repo) {
            return Err(WorkerError::Invalid(
                "invalid holdout repository name".into(),
            ));
        }
        let directory = holdout_bundle::open_root(root, true)?;
        let lock = File::from(
            openat(
                &directory,
                format!(".factory-lock-{}", sha256(repo.as_bytes())).as_str(),
                OFlags::RDWR
                    | OFlags::CREATE
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(io::Error::from)?,
        );
        let metadata = lock.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(WorkerError::Invalid("unsafe holdout lock".into()));
        }
        lock.lock()?;
        Ok(Self {
            _lock: lock,
            directory,
        })
    }

    pub(crate) fn read(&self, repo: &str) -> Result<Option<Bundle>> {
        Ok(holdout_bundle::read_repo(&self.directory, repo)?)
    }

    pub(crate) fn install(&self, root: &Path, repo: &str, body: &[u8], digest: &str) -> Result<()> {
        if sha256(body) != digest {
            return Err(WorkerError::Invalid(
                "coordinator holdout digest mismatch".into(),
            ));
        }
        let bundle = Bundle::decode(body)?;
        let existing = self.read(repo)?.is_some();
        let staging = tempfile::Builder::new()
            .prefix(".factory-bundle-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(root)?;
        let name = staging
            .path()
            .file_name()
            .ok_or_else(|| WorkerError::Invalid("invalid holdout staging directory".into()))?;
        for (path, entry) in bundle.entries() {
            let target = staging.path().join(path);
            match entry {
                None => fs::create_dir(&target)?,
                Some(fixture) => {
                    let mut file = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(if fixture.executable { 0o700 } else { 0o600 })
                        .open(target)?;
                    file.write_all(&fixture.bytes)?;
                }
            }
        }
        let staged = holdout_bundle::read_repo(&self.directory, name.to_str().unwrap_or_default())?
            .ok_or_else(|| WorkerError::Invalid("holdout staging directory disappeared".into()))?;
        if staged.encode()? != body {
            return Err(WorkerError::Invalid(
                "holdout staging digest mismatch".into(),
            ));
        }
        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        {
            use rustix::fs::RenameFlags;
            // Swapping keeps a complete suite at the destination even during replacement.
            // The temporary directory then owns the previous suite and cleans it up on drop.
            let flags = if existing {
                RenameFlags::EXCHANGE
            } else {
                RenameFlags::NOREPLACE
            };
            rustix::fs::renameat_with(&self.directory, name, &self.directory, repo, flags)
                .map_err(io::Error::from)?;
        }
        #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
        {
            if existing {
                return Err(io::Error::from(io::ErrorKind::Unsupported).into());
            }
            rustix::fs::renameat(&self.directory, name, &self.directory, repo)
                .map_err(io::Error::from)?;
        }
        Ok(())
    }
}

#[cfg(all(test, any(target_os = "linux", target_vendor = "apple")))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn verifies_and_replaces_the_entire_suite() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let source = base.join("source");
        let suite = source.join("example");
        fs::create_dir_all(suite.join("nested")).unwrap();
        fs::write(suite.join("run.sh"), "exit 0\n").unwrap();
        fs::write(suite.join("nested/input"), "fixture").unwrap();
        let bundle = holdout_bundle::load(&source, "example").unwrap().unwrap();
        let digest = sha256(&bundle);
        let root = base.join("cache");
        let cache = Cache::lock(&root, "example").unwrap();
        assert!(cache.read("example").unwrap().is_none());
        cache.install(&root, "example", &bundle, &digest).unwrap();
        assert_eq!(
            fs::read(root.join("example/nested/input")).unwrap(),
            b"fixture"
        );

        fs::write(suite.join("run.sh"), "exit 77\n").unwrap();
        fs::remove_dir_all(suite.join("nested")).unwrap();
        let changed = holdout_bundle::load(&source, "example").unwrap().unwrap();
        assert!(cache.install(&root, "example", &changed, &digest).is_err());
        assert_eq!(
            cache.read("example").unwrap().unwrap().encode().unwrap(),
            bundle
        );
        cache
            .install(&root, "example", &changed, &sha256(&changed))
            .unwrap();
        assert_eq!(
            cache.read("example").unwrap().unwrap().encode().unwrap(),
            changed
        );
        assert!(!root.join("example/nested").exists());

        symlink(suite.join("run.sh"), root.join("example/alias")).unwrap();
        assert!(cache.install(&root, "example", &bundle, &digest).is_err());
        assert_eq!(fs::read(root.join("example/run.sh")).unwrap(), b"exit 77\n");
        assert!(Cache::lock(&root, "../source").is_err());
        symlink(&root, base.join("alias")).unwrap();
        assert!(Cache::lock(&base.join("alias"), "example").is_err());
    }

    #[test]
    fn verified_digest_cannot_authorize_traversal_or_a_missing_script() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cache = Cache::lock(&root, "example").unwrap();
        for invalid in [
            br#"{"version":1,"entries":{"../outside":null,"run.sh":{"bytes":[],"executable":false}}}"#.as_slice(),
            br#"{"version":1,"entries":{}}"#.as_slice(),
        ] {
            assert!(cache.install(&root, "example", invalid, &sha256(invalid)).is_err());
            assert!(!root.join("example").exists());
        }
    }
}
