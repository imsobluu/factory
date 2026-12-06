use crate::{Result, VerifyError};
use std::{
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

pub(crate) fn component(text: &str) -> Result<()> {
    if text.is_empty() || text == "." || text == ".." || text.contains(['/', '\\', ':', '\0']) {
        return Err(VerifyError::Invalid("invalid path component".into()));
    }
    Ok(())
}

/// Verify every existing component, including the leaf. Root is a trusted directory.
pub(crate) fn beneath(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut path = root.canonicalize()?;
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err(VerifyError::Invalid(
                "expected a relative path without traversal".into(),
            ));
        };
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_symlink() => {
                return Err(VerifyError::Invalid(format!(
                    "symlink at {}",
                    path.display()
                )));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(path)
}

pub(crate) fn open_regular(root: &Path, relative: &Path) -> Result<fs::File> {
    let path = beneath(root, relative)?;
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() {
        return Err(VerifyError::Invalid("expected regular file".into()));
    }
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    // O_NOFOLLOW | O_NONBLOCK also reject leaf swaps or FIFO substitution during open.
    #[cfg(target_os = "macos")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, 0x100 | 4);
    #[cfg(all(target_os = "linux", any(target_arch = "arm", target_arch = "aarch64")))]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, 0o100000 | 0o4000);
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86", target_arch = "x86_64", target_arch = "riscv64")
    ))]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, 0o400000 | 0o4000);
    let file = opts.open(&path)?;
    let after = fs::symlink_metadata(beneath(root, relative)?)?;
    if !after.is_file() || !file.metadata()?.is_file() {
        return Err(VerifyError::Invalid("file changed while opening".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        if [meta, after]
            .iter()
            .any(|m| (m.dev(), m.ino()) != (opened.dev(), opened.ino()))
        {
            return Err(VerifyError::Invalid("file changed while opening".into()));
        }
    }
    Ok(file)
}

pub(crate) fn read_prefix(file: fs::File, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(crate) fn future_path(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| VerifyError::Invalid("missing parent directory".into()))?;
    let suffix = path
        .strip_prefix(existing)
        .map_err(|e| VerifyError::Invalid(e.to_string()))?;
    beneath(existing, suffix)
}
