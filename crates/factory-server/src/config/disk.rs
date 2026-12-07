use factory_core::MAX_CATALOG_BYTES;
use std::{
    fs::File,
    io::{self, Read},
};

const NAME: &str = "factory.toml";

fn read_text(file: File) -> io::Result<String> {
    let mut text = String::new();
    file.take(MAX_CATALOG_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_CATALOG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized config file",
        ));
    }
    Ok(text)
}

#[cfg(unix)]
mod platform {
    use super::*;
    use rustix::fs::{self, Access, AtFlags, Mode, OFlags, Stat};
    use std::{
        io::Write,
        path::{Path, PathBuf},
    };

    const BACKUP: &str = "factory.toml.bak";
    const NOFOLLOW: AtFlags = AtFlags::SYMLINK_NOFOLLOW;
    const FILE_FLAGS: OFlags = OFlags::NOFOLLOW
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);

    pub(super) struct Staged<'a> {
        dir: &'a File,
        name: String,
    }

    impl Drop for Staged<'_> {
        fn drop(&mut self) {
            let _ = fs::unlinkat(self.dir, self.name.as_str(), AtFlags::empty());
        }
    }

    pub(crate) struct Master {
        pub(crate) text: String,
        stat: Stat,
    }

    pub(crate) struct Directory {
        root: PathBuf,
        handle: File,
    }

    fn same_inode(a: &Stat, b: &Stat) -> bool {
        a.st_dev == b.st_dev && a.st_ino == b.st_ino
    }

    fn same_version(a: &Stat, b: &Stat) -> bool {
        same_inode(a, b)
            && a.st_size == b.st_size
            && a.st_mode == b.st_mode
            && a.st_mtime == b.st_mtime
            && a.st_mtime_nsec == b.st_mtime_nsec
            && a.st_ctime == b.st_ctime
            && a.st_ctime_nsec == b.st_ctime_nsec
    }

    impl Directory {
        pub(crate) fn open(root: &Path) -> io::Result<Self> {
            Ok(Self {
                root: root.into(),
                handle: fs::open(
                    root,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )?
                .into(),
            })
        }

        pub(crate) fn read(&self) -> io::Result<Master> {
            let file: File = fs::openat(
                &self.handle,
                NAME,
                FILE_FLAGS | OFlags::RDONLY,
                Mode::empty(),
            )?
            .into();
            let stat = fs::fstat(&file)?;
            if fs::FileType::from_raw_mode(stat.st_mode) != fs::FileType::RegularFile
                || !same_version(&stat, &fs::statat(&self.handle, NAME, NOFOLLOW)?)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid config file",
                ));
            }
            let text = read_text(file)?;
            if !same_version(&stat, &fs::statat(&self.handle, NAME, NOFOLLOW)?) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "config changed while reading",
                ));
            }
            Ok(Master { text, stat })
        }

        pub(crate) fn writable(&self, current: &Master) -> bool {
            current.stat.st_mode & 0o222 != 0
                && fs::fstat(&self.handle).is_ok_and(|stat| stat.st_mode & 0o222 != 0)
                && fs::accessat(&self.handle, ".", Access::WRITE_OK, AtFlags::EACCESS).is_ok()
                && fs::openat(
                    &self.handle,
                    NAME,
                    FILE_FLAGS | OFlags::WRONLY,
                    Mode::empty(),
                )
                .and_then(fs::fstat)
                .is_ok_and(|stat| same_version(&stat, &current.stat))
        }

        fn stage(&self, text: &str) -> io::Result<Staged<'_>> {
            let name = format!(".factory-config-{}.tmp", uuid::Uuid::new_v4());
            let mut file: File = fs::openat(
                &self.handle,
                name.as_str(),
                FILE_FLAGS | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            )?
            .into();
            let staged = Staged {
                dir: &self.handle,
                name,
            };
            fs::fchmod(&file, Mode::RUSR | Mode::WUSR)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            Ok(staged)
        }

        fn unchanged(&self, current: &Master) -> io::Result<bool> {
            let root = fs::open(
                &self.root,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            if !same_inode(&fs::fstat(root)?, &fs::fstat(&self.handle)?) {
                return Ok(false);
            }
            let disk = self.read()?;
            Ok(disk.text == current.text && same_version(&disk.stat, &current.stat))
        }

        pub(crate) fn replace(&self, current: &Master, draft: &str) -> io::Result<bool> {
            let backup = self.stage(&current.text)?;
            let next = self.stage(draft)?;
            if !self.unchanged(current)? {
                return Ok(false);
            }
            fs::renameat(&self.handle, backup.name.as_str(), &self.handle, BACKUP)?;
            self.sync()?;
            if !self.unchanged(current)? {
                return Ok(false);
            }
            fs::renameat(&self.handle, next.name.as_str(), &self.handle, NAME)?;
            Ok(true)
        }

        pub(crate) fn sync(&self) -> io::Result<()> {
            self.handle.sync_all()
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{
        fs::{self, OpenOptions},
        os::windows::fs::{MetadataExt, OpenOptionsExt},
        path::{Path, PathBuf},
    };

    const REPARSE_POINT: u32 = 0x400;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    pub(crate) struct Master {
        pub(crate) text: String,
    }

    pub(crate) struct Directory(PathBuf);

    impl Directory {
        pub(crate) fn open(root: &Path) -> io::Result<Self> {
            let metadata = fs::symlink_metadata(root)?;
            if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(Self(root.into()))
        }

        pub(crate) fn read(&self) -> io::Result<Master> {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(OPEN_REPARSE_POINT)
                .open(self.0.join(NAME))?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || metadata.file_attributes() & REPARSE_POINT != 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(Master {
                text: read_text(file)?,
            })
        }

        pub(crate) fn writable(&self, _: &Master) -> bool {
            // shortcut: Windows is read-only until directory-anchored durable replacement is supported.
            false
        }

        pub(crate) fn replace(&self, _: &Master, _: &str) -> io::Result<bool> {
            Err(io::ErrorKind::Unsupported.into())
        }

        pub(crate) fn sync(&self) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

pub(crate) use platform::{Directory, Master};
