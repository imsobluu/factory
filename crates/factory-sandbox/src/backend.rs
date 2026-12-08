//! Backend selection, the explicit unsandboxed backend, and shared rule ordering.
use crate::{
    LinuxBwrapBackend, MacOsSeatbeltBackend, WindowsRestrictedBackend,
    proc::{DEFAULT_MAX_OUTPUT_BYTES, run_process_group},
};
use factory_core::{
    SandboxBackend, SandboxError, SandboxMode, SandboxPlatform, SandboxSpec, SandboxedCommand,
};
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Output,
};

pub(crate) type RunFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Output, SandboxError>> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RuleKind {
    ReadOnly,
    Allow,
    DenyWrite,
    DenyAll,
}

/// Filesystem rules ordered so later (deeper) rules win; at equal depth denies win.
/// Both Seatbelt (last match wins) and bwrap (later mounts shadow earlier) apply them in order.
pub(crate) fn ordered_rules(spec: &SandboxSpec) -> Vec<(RuleKind, PathBuf)> {
    let p = &spec.policy;
    let mut rules: Vec<(RuleKind, PathBuf)> = std::iter::once(&spec.worktree)
        .chain(&p.writable)
        .map(|w| (RuleKind::Allow, w.clone()))
        .chain(p.readable.iter().map(|d| (RuleKind::ReadOnly, d.clone())))
        .chain(
            p.deny_write
                .iter()
                .map(|d| (RuleKind::DenyWrite, d.clone())),
        )
        .chain(p.deny_read.iter().map(|d| (RuleKind::DenyAll, d.clone())))
        .collect();
    rules.sort_by_key(|(kind, path)| (path.components().count(), *kind));
    rules.dedup();
    rules
}

/// Deny-write roots that get sibling-secret read denies: every one not containing the worktree.
pub(crate) fn secret_roots(spec: &SandboxSpec) -> impl Iterator<Item = &PathBuf> {
    spec.policy
        .deny_write
        .iter()
        .filter(|d| !spec.worktree.starts_with(d))
}

pub(crate) fn require_absolute(spec: &SandboxSpec) -> Result<(), SandboxError> {
    let p = &spec.policy;
    let unix_dirs = match &p.network {
        factory_core::SandboxNetwork::LoopbackOnly { unix_socket_dirs } => {
            unix_socket_dirs.as_slice()
        }
        _ => &[],
    };
    match std::iter::once(&spec.worktree)
        .chain(&p.writable)
        .chain(&p.readable)
        .chain(&p.deny_read)
        .chain(&p.deny_write)
        .chain(unix_dirs)
        .find(|path| !path.is_absolute())
    {
        Some(bad) => Err(SandboxError::Policy(format!(
            "sandbox paths must be absolute: {}",
            bad.display()
        ))),
        None => Ok(()),
    }
}

/// Runs commands without isolation. Only usable with an explicit `SandboxMode::Disabled` policy.
#[derive(Debug, Default, Clone, Copy)]
pub struct DisabledBackend;

impl SandboxBackend for DisabledBackend {
    fn platform(&self) -> SandboxPlatform {
        SandboxPlatform::Disabled
    }

    fn run<'a>(&'a self, spec: &'a SandboxSpec, command: SandboxedCommand) -> RunFuture<'a> {
        Box::pin(async move {
            if spec.policy.mode != SandboxMode::Disabled {
                return Err(SandboxError::Policy(
                    "strict sandbox policy cannot run on the disabled backend".into(),
                ));
            }
            tracing::warn!(program = %command.program.display(), "running WITHOUT sandbox (explicit opt-out)");
            run_process_group(
                &command.program,
                &command.args,
                &command.cwd,
                &command.env,
                command.stdin,
                command.timeout,
                DEFAULT_MAX_OUTPUT_BYTES,
            )
            .await
        })
    }
}

/// True when this host can enforce `SandboxMode::Strict` natively.
pub fn is_native_sandbox_available() -> bool {
    if cfg!(target_os = "macos") {
        MacOsSeatbeltBackend::new().is_ok()
    } else if cfg!(target_os = "linux") {
        LinuxBwrapBackend::new().is_ok()
    } else if cfg!(windows) {
        WindowsRestrictedBackend::new().is_ok()
    } else {
        false
    }
}

/// Select the backend for `mode`. Strict mode never degrades: no native sandbox is an error.
pub fn default_backend(mode: SandboxMode) -> Result<Box<dyn SandboxBackend>, SandboxError> {
    match mode {
        SandboxMode::Disabled => Ok(Box::new(DisabledBackend)),
        SandboxMode::Strict if cfg!(target_os = "macos") => {
            Ok(Box::new(MacOsSeatbeltBackend::new()?))
        }
        SandboxMode::Strict if cfg!(target_os = "linux") => Ok(Box::new(LinuxBwrapBackend::new()?)),
        SandboxMode::Strict if cfg!(windows) => Ok(Box::new(WindowsRestrictedBackend::new()?)),
        SandboxMode::Strict => Err(SandboxError::Unavailable(format!(
            "no native sandbox for {}; pass --unsafe-no-sandbox to opt out explicitly",
            std::env::consts::OS
        ))),
    }
}

/// Locate an executable on `PATH`.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    #[cfg(windows)]
    {
        std::env::split_paths(&path)
            .flat_map(|dir| {
                [
                    dir.join(format!("{name}.exe")),
                    dir.join(format!("{name}.cmd")),
                    dir.join(format!("{name}.bat")),
                    dir.join(name),
                ]
            })
            .find(|p| is_executable(p))
    }
    #[cfg(not(windows))]
    {
        std::env::split_paths(&path)
            .flat_map(|dir| [dir.join(name), dir.join(format!("{name}.exe"))])
            .find(|p| is_executable(p))
    }
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::{SandboxNetwork, SandboxPolicy};
    use std::{collections::BTreeMap, time::Duration};

    pub(crate) fn spec(mode: SandboxMode) -> SandboxSpec {
        SandboxSpec {
            worktree: PathBuf::from("/f/w"),
            policy: SandboxPolicy {
                mode,
                readable: vec![],
                writable: vec![PathBuf::from("/h/.cargo")],
                deny_read: vec![PathBuf::from("/h/.ssh")],
                deny_write: vec![
                    PathBuf::from("/f"),
                    PathBuf::from("/h/.cargo/bin"),
                    PathBuf::from("/f/w/.git"),
                ],
                network: SandboxNetwork::Denied,
            },
        }
    }

    #[test]
    fn deeper_rules_come_last() {
        let rules = ordered_rules(&spec(SandboxMode::Strict));
        let pos = |k: RuleKind, p: &str| {
            rules
                .iter()
                .position(|r| r == &(k, PathBuf::from(p)))
                .expect(p)
        };
        assert!(pos(RuleKind::DenyWrite, "/f") < pos(RuleKind::Allow, "/f/w"));
        assert!(pos(RuleKind::Allow, "/f/w") < pos(RuleKind::DenyWrite, "/f/w/.git"));
        assert!(pos(RuleKind::Allow, "/h/.cargo") < pos(RuleKind::DenyWrite, "/h/.cargo/bin"));
        let s = spec(SandboxMode::Strict);
        let roots: Vec<_> = secret_roots(&s).collect();
        assert!(!roots.contains(&&PathBuf::from("/f")));
    }

    #[tokio::test]
    async fn disabled_backend_rejects_strict_policy() {
        let cmd = SandboxedCommand {
            program: PathBuf::from("/usr/bin/true"),
            args: vec![],
            cwd: PathBuf::from("/"),
            env: BTreeMap::new(),
            stdin: None,
            timeout: Duration::from_secs(5),
        };
        let s = spec(SandboxMode::Strict);
        let res = DisabledBackend.run(&s, cmd).await;
        assert!(matches!(res, Err(SandboxError::Policy(_))));
    }

    #[test]
    fn strict_selection_never_returns_disabled() {
        match default_backend(SandboxMode::Strict) {
            Ok(b) => assert_ne!(b.platform(), SandboxPlatform::Disabled),
            Err(e) => assert!(matches!(e, SandboxError::Unavailable(_))),
        }
        let disabled = default_backend(SandboxMode::Disabled).expect("disabled");
        assert_eq!(disabled.platform(), SandboxPlatform::Disabled);
    }
}
