//! A unique package SID gets a temporary, explicit ACE on each existing policy object.
//! Apply changes by handle so a rename or replacement cannot redirect ACL cleanup.
use super::{Profile, process::owned, unavailable, wide};
use crate::backend::{RuleKind, ordered_rules};
use factory_core::SandboxError;
use std::{
    collections::BTreeMap,
    ffi::c_void,
    fs, io,
    os::windows::io::{AsRawHandle, OwnedHandle},
    path::{Component, Path, PathBuf, Prefix},
    ptr::{null, null_mut},
};
use windows_sys::Wdk::Storage::FileSystem::NtSetSecurityObject;
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, LocalFree, RtlNtStatusToDosError},
    Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AccessCheck, AclSizeInformation,
        Authorization::{
            DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetSecurityInfo, SE_FILE_OBJECT,
            SetEntriesInAclW, SetSecurityInfo, TRUSTEE_IS_SID,
        },
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, DeleteAce, EqualSid, GENERIC_MAPPING,
        GROUP_SECURITY_INFORMATION, GetAce, GetAclInformation, INHERIT_ONLY_ACE,
        InitializeSecurityDescriptor, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_DESCRIPTOR, SetSecurityDescriptorDacl,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, DELETE, FILE_ALL_ACCESS, FILE_APPEND_DATA,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD, FILE_EXECUTE,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_DATA, FILE_READ_EA, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
        GetDriveTypeW, GetFileInformationByHandle, OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
        WRITE_OWNER,
    },
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, MAXIMUM_ALLOWED},
        WindowsProgramming::DRIVE_FIXED,
    },
};

const READ: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
const READ_CONTENT: u32 = FILE_READ_DATA | FILE_READ_EA | FILE_EXECUTE;
const WRITE: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | FILE_DELETE_CHILD
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER;

struct Change {
    path: PathBuf,
    file: OwnedHandle,
    forbidden: u32,
}

pub(super) struct Access {
    changes: Vec<Change>,
    pub(super) profile: Profile,
}

impl Access {
    pub(super) fn prepare(
        profile: Profile,
        spec: &factory_core::SandboxSpec,
        program: &Path,
        system: &Path,
        lock_path: &Path,
    ) -> Result<Self, SandboxError> {
        let worktree = existing(&spec.worktree)?
            .filter(|p| p.is_dir())
            .ok_or_else(|| {
                SandboxError::Policy(format!(
                    "Windows worktree must be an existing directory: {}",
                    spec.worktree.display()
                ))
            })?;
        let mut rules = BTreeMap::new();
        let mut missing_denies = Vec::new();
        for (kind, path) in ordered_rules(spec) {
            add_rule(&mut rules, &mut missing_denies, kind, &path)?;
        }

        // Protect credential locations even when callers pass a custom policy.
        for path in host_secrets()?.into_iter().chain([lock_path.to_path_buf()]) {
            add_rule(&mut rules, &mut missing_denies, RuleKind::DenyAll, &path)?;
            if let Some(real) = existing(&path)?
                && rules.iter().any(|(path, kind)| {
                    path != &real && path.starts_with(&real) && *kind < RuleKind::DenyWrite
                })
            {
                return Err(SandboxError::Policy(format!(
                    "Windows policy exposes a protected credential path under {}",
                    real.display()
                )));
            }
        }

        for path in missing_denies {
            if let Some(parent) = path.parent()
                && effective(&rules, parent) == Some(RuleKind::Allow)
            {
                return Err(unavailable(
                    "protect missing path inside a Windows writable directory",
                    path.display(),
                ));
            }
        }
        if effective(&rules, program) == Some(RuleKind::DenyAll) {
            return Err(SandboxError::Policy(
                "Windows sandbox executable is denied by policy".into(),
            ));
        }
        if !program.starts_with(system) && effective(&rules, program).is_none() {
            rules.insert(program.to_path_buf(), RuleKind::ReadOnly);
        }
        if effective(&rules, &worktree) != Some(RuleKind::Allow) {
            return Err(SandboxError::Policy(
                "Windows worktree must be writable".into(),
            ));
        }

        let mut access = Self {
            changes: Vec::new(),
            profile,
        };
        let mut paths: Vec<_> = rules
            .keys()
            .filter(|p| {
                !p.parent()
                    .is_some_and(|parent| effective(&rules, parent).is_some())
            })
            .cloned()
            .collect();
        while let Some(path) = paths.pop() {
            let Some(kind) = effective(&rules, &path) else {
                continue;
            };
            let pinned = path == worktree
                || kind != RuleKind::Allow
                || rules.iter().any(|(child, child_kind)| {
                    *child_kind != RuleKind::Allow && child.starts_with(&path)
                });
            let read = path
                .ancestors()
                .filter_map(|p| rules.get(p))
                .find(|r| **r != RuleKind::DenyWrite)
                .is_some_and(|r| *r < RuleKind::DenyWrite);
            let result = access.apply(&path, kind, pinned, read);
            if result.map_err(|error| {
                unavailable(
                    &format!("apply AppContainer ACL to {}", path.display()),
                    error,
                )
            })? {
                for entry in fs::read_dir(&path)? {
                    paths.push(entry?.path());
                }
            }
        }
        Ok(access)
    }

    fn apply(&mut self, path: &Path, kind: RuleKind, pinned: bool, read: bool) -> io::Result<bool> {
        let name = wide(path.as_os_str()).map_err(io::Error::other)?;
        // SAFETY: the path is terminated and the final component is opened without redirection.
        let file = owned(unsafe {
            CreateFileW(
                name.as_ptr(),
                READ_CONTROL | WRITE_DAC,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        })?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the handle is live and the output structure is writable.
        win_ok(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            if kind >= RuleKind::DenyWrite {
                return Err(io::Error::other("protected reparse points are unsupported"));
            }
            return Ok(false);
        }
        let directory = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        if !directory && info.nNumberOfLinks != 1 && kind < RuleKind::DenyWrite {
            return Err(io::Error::other(
                "granting access to an existing hard-linked file is unsafe",
            ));
        }
        let (allow, deny) = match kind {
            RuleKind::ReadOnly => (READ, WRITE),
            RuleKind::Allow => (
                READ | FILE_GENERIC_WRITE | if pinned { 0 } else { DELETE },
                FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER | if pinned { DELETE } else { 0 },
            ),
            RuleKind::DenyWrite => (if read { READ } else { 0 }, WRITE),
            RuleKind::DenyAll => (0, READ_CONTENT | WRITE),
        };
        edit_acl(
            &file,
            self.profile.sid(),
            Some((allow, deny, directory && kind == RuleKind::Allow)),
        )?;
        self.changes.push(Change {
            path: path.to_path_buf(),
            file,
            forbidden: deny,
        });
        Ok(directory)
    }

    pub(super) fn verify(&self, restricted_token: &OwnedHandle) -> Result<(), SandboxError> {
        for change in &self.changes {
            let granted = effective_access(&change.file, restricted_token).map_err(|error| {
                unavailable(
                    &format!("check AppContainer access to {}", change.path.display()),
                    error,
                )
            })?;
            if granted & change.forbidden != 0 {
                return Err(unavailable(
                    "host ACL grants forbidden AppContainer access to",
                    change.path.display(),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn restore(&mut self) -> Result<(), SandboxError> {
        let mut result = Ok(());
        for Change { path, file, .. } in self.changes.drain(..).rev() {
            if let Err(error) = edit_acl(&file, self.profile.sid(), None) {
                tracing::error!(path = %path.display(), %error, "could not remove temporary AppContainer ACE");
                result = Err(unavailable(
                    &format!("restore AppContainer ACL on {}", path.display()),
                    error,
                ));
            }
        }
        result
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn effective(rules: &BTreeMap<PathBuf, RuleKind>, path: &Path) -> Option<RuleKind> {
    path.ancestors().find_map(|p| rules.get(p).copied())
}

fn add_rule(
    rules: &mut BTreeMap<PathBuf, RuleKind>,
    missing_denies: &mut Vec<PathBuf>,
    kind: RuleKind,
    path: &Path,
) -> Result<(), SandboxError> {
    if let Some(path) = existing(path)? {
        if path.parent().is_none() {
            return Err(SandboxError::Policy(format!(
                "Windows policy cannot modify a volume root: {}",
                path.display()
            )));
        }
        rules
            .entry(path)
            .and_modify(|old| *old = (*old).max(kind))
            .or_insert(kind);
    } else if kind >= RuleKind::DenyWrite {
        // The closest existing directory is decisive: add-file permissions there may make a
        // currently absent deny path creatable.
        for parent in path.ancestors().skip(1) {
            if let Some(real) = existing(parent)? {
                if let Ok(tail) = path.strip_prefix(parent) {
                    missing_denies.push(real.join(tail));
                }
                break;
            }
        }
    }
    Ok(())
}

pub(super) fn existing(path: &Path) -> Result<Option<PathBuf>, SandboxError> {
    let real = match path.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(unavailable(
                &format!("resolve Windows sandbox path {}", path.display()),
                e,
            ));
        }
    };
    // Only local drive paths are eligible for DACL policy. Device namespaces and SMB are excluded.
    if !matches!(real.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::VerbatimDisk(_)))
    {
        return Err(SandboxError::Policy(format!(
            "Windows sandbox requires a local drive path: {}",
            path.display()
        )));
    }
    if fs::symlink_metadata(path)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(unavailable(
            "explicit Windows sandbox path is a reparse point",
            path.display(),
        ));
    }
    let root = real
        .ancestors()
        .last()
        .ok_or_else(|| SandboxError::Policy("Windows sandbox path has no volume".into()))?;
    let root = wide(root.as_os_str())?;
    // SAFETY: the drive root is terminated.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return Err(unavailable(
            "Windows sandbox requires a fixed local volume",
            real.display(),
        ));
    }
    Ok(Some(real))
}

use std::os::windows::fs::MetadataExt;

fn host_secrets() -> Result<Vec<PathBuf>, SandboxError> {
    let mut protected = Vec::new();
    let home = std::env::home_dir();
    if let Some(home) = &home {
        protected.extend(
            [
                ".ssh",
                ".aws",
                ".config/gh",
                ".config/glab-cli",
                ".rustup/settings.toml",
            ]
            .map(|name| home.join(name)),
        );
    }
    if let Some(rustup) = std::env::var_os("RUSTUP_HOME") {
        protected.push(PathBuf::from(rustup).join("settings.toml"));
    }
    for cargo in home
        .iter()
        .map(|p| p.join(".cargo"))
        .chain(std::env::var_os("CARGO_HOME").map(PathBuf::from))
    {
        protected.extend(
            ["credentials", "credentials.toml", "config", "config.toml"]
                .map(|name| cargo.join(name)),
        );
        let entries = match fs::read_dir(&cargo) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("credentials") || name.starts_with("config") {
                protected.push(entry.path());
            }
        }
    }
    Ok(protected)
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: the allocation was returned by a Win32 API that documents LocalFree.
        unsafe { LocalFree(self.0) };
    }
}

fn edit_acl(file: &OwnedHandle, sid: PSID, change: Option<(u32, u32, bool)>) -> io::Result<()> {
    let mut descriptor = null_mut();
    let mut acl = null_mut();
    // SAFETY: outputs are writable, and the DACL pointer is owned by the returned descriptor.
    win_status(unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        )
    })?;
    let _descriptor = LocalAllocation(descriptor);
    if acl.is_null() {
        return Err(io::Error::other(
            "an absent or null DACL cannot be scoped to an AppContainer",
        ));
    }
    let mut new_acl = null_mut::<ACL>();
    if let Some((allow, deny, inherit)) = change {
        let mut entries = Vec::new();
        let inherit_rights = if inherit {
            READ | FILE_GENERIC_WRITE | DELETE
        } else {
            0
        };
        for (mask, mode, flags) in [
            (deny, DENY_ACCESS, 0),
            (allow, GRANT_ACCESS, 0),
            (
                inherit_rights,
                GRANT_ACCESS,
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE | INHERIT_ONLY_ACE,
            ),
        ] {
            if mask != 0 {
                let mut entry = EXPLICIT_ACCESS_W {
                    grfAccessPermissions: mask,
                    grfAccessMode: mode,
                    grfInheritance: flags,
                    ..Default::default()
                };
                entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
                entry.Trustee.ptstrName = sid.cast();
                entries.push(entry);
            }
        }
        // SAFETY: entries contain the live profile SID and acl belongs to _descriptor.
        win_status(unsafe {
            SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), acl, &mut new_acl)
        })?;
        let _allocation = LocalAllocation(new_acl.cast());
        let mut security = SECURITY_DESCRIPTOR::default();
        let security = (&raw mut security).cast();
        // SAFETY: the descriptor and DACL are live. NtSetSecurityObject edits this object
        // without propagating inheritable allows to existing children with narrower rules.
        let status = unsafe {
            win_ok(InitializeSecurityDescriptor(security, 1))?;
            win_ok(SetSecurityDescriptorDacl(security, 1, new_acl, 0))?;
            NtSetSecurityObject(file.as_raw_handle(), DACL_SECURITY_INFORMATION, security)
        };
        if status < 0 {
            // SAFETY: status is the NTSTATUS returned by NtSetSecurityObject.
            return win_status(unsafe { RtlNtStatusToDosError(status) });
        }
        return Ok(());
    }
    remove_aces(acl, sid)?;
    let new_acl = acl;
    // SAFETY: new_acl is live for this call and the handle identifies the original file.
    win_status(unsafe {
        SetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            new_acl,
            null(),
        )
    })
}

fn remove_aces(acl: *mut ACL, sid: PSID) -> io::Result<()> {
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: the ACL is valid and info matches the requested information class.
    win_ok(unsafe {
        GetAclInformation(
            acl,
            (&raw mut info).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    })?;
    for index in (0..info.AceCount).rev() {
        let mut ace = null_mut();
        // SAFETY: index is in range, and ace is valid until the next ACL edit.
        win_ok(unsafe { GetAce(acl, index, &mut ace) })?;
        // SAFETY: ACCESS_ALLOWED_ACE and ACCESS_DENIED_ACE have the same layout, including the SID.
        let matches = unsafe {
            let entry = ace.cast::<ACCESS_ALLOWED_ACE>();
            matches!(
                u32::from((*entry).Header.AceType),
                ACCESS_ALLOWED_ACE_TYPE | ACCESS_DENIED_ACE_TYPE
            ) && EqualSid((&raw mut (*entry).SidStart).cast(), sid) != 0
        };
        if matches {
            // SAFETY: index is in range and the descriptor owns a mutable ACL.
            win_ok(unsafe { DeleteAce(acl, index) })?;
        }
    }
    Ok(())
}

fn effective_access(file: &OwnedHandle, token: &OwnedHandle) -> io::Result<u32> {
    let mut descriptor = null_mut();
    // SAFETY: GetSecurityInfo returns a descriptor including the owner and group AccessCheck needs.
    win_status(unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    })?;
    let descriptor = LocalAllocation(descriptor);
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ,
        GenericWrite: FILE_GENERIC_WRITE,
        GenericExecute: FILE_GENERIC_EXECUTE,
        GenericAll: FILE_ALL_ACCESS,
    };
    let mut privileges = [0u32; 64];
    let mut len = size_of_val(&privileges) as u32;
    let mut granted = 0;
    let mut allowed = 0;
    // SAFETY: the token is a duplicate of the suspended child's impersonation token, and the
    // descriptor and correctly aligned output buffers are live.
    win_ok(unsafe {
        AccessCheck(
            descriptor.0,
            token.as_raw_handle(),
            MAXIMUM_ALLOWED,
            &mapping,
            privileges.as_mut_ptr().cast(),
            &mut len,
            &mut granted,
            &mut allowed,
        )
    })?;
    Ok(if allowed == 0 { 0 } else { granted })
}

fn win_status(status: u32) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

fn win_ok(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
