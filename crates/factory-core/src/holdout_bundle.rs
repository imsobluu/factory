//! Deterministic version-1 wire format for external holdout fixtures.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::Path};

pub const DIGEST_HEADER: &str = "x-factory-holdout-sha256";
pub const UNAVAILABLE: &str = "unavailable";
pub const MAX_WIRE_BYTES: usize = 20 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 1024;
const MAX_PATH: usize = 1024;
const MAX_DEPTH: usize = 32;

#[derive(Serialize, Deserialize)]
pub struct Bundle {
    version: u8,
    entries: BTreeMap<String, Option<Fixture>>,
}

#[derive(Serialize, Deserialize)]
pub struct Fixture {
    pub bytes: Vec<u8>,
    pub executable: bool,
}

pub fn valid_component(name: &str) -> bool {
    !name.is_empty() && !matches!(name, "." | "..") && !name.contains(['/', '\\', ':', '\0'])
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid holdout bundle")
}

impl Bundle {
    pub fn decode(body: &[u8]) -> io::Result<Self> {
        if body.len() > MAX_WIRE_BYTES {
            return Err(invalid());
        }
        let bundle: Self = serde_json::from_slice(body).map_err(|_| invalid())?;
        bundle.validate()?;
        // Require the canonical representation, including unique paths.
        if bundle.encode()? != body {
            return Err(invalid());
        }
        Ok(bundle)
    }

    pub fn encode(&self) -> io::Result<Vec<u8>> {
        self.validate()?;
        let body = serde_json::to_vec(self)?;
        if body.len() > MAX_WIRE_BYTES {
            return Err(invalid());
        }
        Ok(body)
    }

    pub fn entries(&self) -> &BTreeMap<String, Option<Fixture>> {
        &self.entries
    }

    pub fn has_script(&self) -> bool {
        matches!(self.entries.get("run.sh"), Some(Some(_)))
    }

    fn validate(&self) -> io::Result<()> {
        if self.version != 1 || self.entries.len() > MAX_ENTRIES || !self.has_script() {
            return Err(invalid());
        }
        let mut bytes = 0;
        for (path, fixture) in &self.entries {
            if path.len() > MAX_PATH
                || path.split('/').count() > MAX_DEPTH
                || !path.split('/').all(valid_component)
                || path
                    .rsplit_once('/')
                    .is_some_and(|(parent, _)| !matches!(self.entries.get(parent), Some(None)))
            {
                return Err(invalid());
            }
            bytes += fixture.as_ref().map_or(0, |f| f.bytes.len());
            if bytes > MAX_FILE_BYTES {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use rustix::fs::{CWD, Dir, Mode, OFlags, mkdirat, openat};
    use std::{fs::File, io::Read, os::unix::fs::PermissionsExt, path::Component};

    const DIRECTORY: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);

    fn canonical_root(root: &Path) -> io::Result<std::path::PathBuf> {
        let abs = std::path::absolute(root)?;
        match std::fs::symlink_metadata(&abs) {
            Ok(meta) if meta.is_symlink() => return Err(invalid()),
            Ok(_) => return abs.canonicalize(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut cur = abs.as_path();
        let mut tail = Vec::new();
        while let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
            match std::fs::symlink_metadata(cur) {
                Ok(_) => {
                    // Resolve OS-level ancestor symlinks (e.g. macOS /var -> private/var, /tmp -> private/tmp);
                    // the target root itself is checked for symlinks above.
                    let mut resolved = cur.canonicalize()?;
                    for part in tail.into_iter().rev() {
                        resolved.push(part);
                    }
                    return Ok(resolved);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(abs)
    }

    pub fn open_root(root: &Path, create: bool) -> io::Result<File> {
        let root = canonical_root(root)?;
        let mut dir = openat(CWD, "/", DIRECTORY, Mode::empty())?;
        for part in root.components() {
            let name = match part {
                Component::RootDir => continue,
                Component::Normal(name) => name,
                _ => return Err(invalid()),
            };
            dir = match openat(&dir, name, DIRECTORY, Mode::empty()) {
                Err(rustix::io::Errno::NOENT) if create => {
                    match mkdirat(&dir, name, Mode::RWXU) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                        Err(error) => return Err(error.into()),
                    }
                    openat(&dir, name, DIRECTORY, Mode::empty())?
                }
                result => result?,
            };
        }
        Ok(dir.into())
    }

    pub fn read_repo(root: &File, repo: &str) -> io::Result<Option<Bundle>> {
        if !valid_component(repo) {
            return Err(invalid());
        }
        let dir = match openat(root, repo, DIRECTORY, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            result => result?,
        };
        let mut bundle = Bundle {
            version: 1,
            entries: BTreeMap::new(),
        };
        read_dir(&File::from(dir), "", &mut bundle, &mut 0)?;
        Ok(Some(bundle))
    }

    fn read_dir(
        dir: &File,
        prefix: &str,
        bundle: &mut Bundle,
        bytes: &mut usize,
    ) -> io::Result<()> {
        for entry in Dir::read_from(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_str().map_err(|_| invalid())?;
            if matches!(name, "." | "..") {
                continue;
            }
            let path = format!("{prefix}{name}");
            if !valid_component(name)
                || path.len() > MAX_PATH
                || path.split('/').count() > MAX_DEPTH
                || bundle.entries.len() == MAX_ENTRIES
            {
                return Err(invalid());
            }
            let before = rustix::fs::statat(dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)?;
            let kind = rustix::fs::FileType::from_raw_mode(before.st_mode);
            if !matches!(
                kind,
                rustix::fs::FileType::RegularFile | rustix::fs::FileType::Directory
            ) {
                return Err(invalid());
            }
            let flags = if kind == rustix::fs::FileType::Directory {
                DIRECTORY
            } else {
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
            };
            let file = File::from(openat(dir, name, flags, Mode::empty())?);
            let after = rustix::fs::fstat(&file)?;
            if after.st_dev != before.st_dev || after.st_ino != before.st_ino {
                return Err(invalid());
            }
            let metadata = file.metadata()?;
            if metadata.is_dir() {
                let prefix = format!("{path}/");
                bundle.entries.insert(path, None);
                read_dir(&file, &prefix, bundle, bytes)?;
            } else {
                if !metadata.is_file() || after.st_nlink != 1 {
                    return Err(invalid());
                }
                let mut contents = Vec::new();
                file.take((MAX_FILE_BYTES - *bytes + 1) as u64)
                    .read_to_end(&mut contents)?;
                *bytes += contents.len();
                if *bytes > MAX_FILE_BYTES {
                    return Err(invalid());
                }
                bundle.entries.insert(
                    path,
                    Some(Fixture {
                        bytes: contents,
                        executable: metadata.permissions().mode() & 0o100 != 0,
                    }),
                );
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
pub use unix::{open_root, read_repo};

pub fn load(root: &Path, repo: &str) -> io::Result<Option<Vec<u8>>> {
    #[cfg(unix)]
    {
        let root = match open_root(root, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        read_repo(&root, repo)?
            .map(|bundle| bundle.encode())
            .transpose()
    }
    #[cfg(not(unix))]
    {
        if !valid_component(repo) {
            return Err(invalid());
        }
        match std::fs::symlink_metadata(root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(invalid()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        match std::fs::symlink_metadata(root.join(repo)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
            Ok(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_returns_none_for_missing_root_or_repo() {
        let temp = tempfile::tempdir().unwrap();
        assert!(
            load(&temp.path().join("missing"), "example")
                .unwrap()
                .is_none()
        );
        assert!(load(temp.path(), "example").unwrap().is_none());
    }

    #[cfg(not(unix))]
    #[test]
    fn load_rejects_present_suite_on_unsupported_platforms() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("example")).unwrap();
        assert_eq!(
            load(temp.path(), "example").unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}
