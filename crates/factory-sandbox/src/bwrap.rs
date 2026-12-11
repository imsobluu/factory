//! Linux bubblewrap backend: empty root plus read-only system/toolchain binds, writable binds
//! only for allowed paths.
use crate::{
    backend::{RuleKind, RunFuture, find_on_path, ordered_rules, require_absolute, secret_roots},
    proc::{DEFAULT_MAX_OUTPUT_BYTES, run_process_group},
};
use factory_core::{
    SandboxBackend, SandboxError, SandboxNetwork, SandboxPlatform, SandboxSpec, SandboxedCommand,
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct LinuxBwrapBackend {
    bwrap: PathBuf,
}

impl LinuxBwrapBackend {
    /// Fails closed unless running on Linux with `bwrap` installed.
    pub fn new() -> Result<Self, SandboxError> {
        if !cfg!(target_os = "linux") {
            return Err(SandboxError::Unavailable(
                "bubblewrap requires Linux".into(),
            ));
        }
        find_on_path("bwrap")
            .map(|bwrap| Self { bwrap })
            .ok_or_else(|| SandboxError::Unavailable("bwrap (bubblewrap) is not installed".into()))
    }
}

const SECRET_SCAN_DEPTH: usize = 4;

/// Read-only system roots. Nothing else on the host (home, sibling repos) is visible unless a
/// toolchain, `PATH` entry or policy rule binds it explicitly.
const SYSTEM_RO: &[&str] = &[
    "/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/etc", "/opt", "/nix", "/System",
];
/// Home-relative toolchain prefixes exposed read-only (download caches are bound by policy).
// ponytail: fixed list of common installers; add entries when a toolchain lives elsewhere.
const HOME_TOOLCHAINS: &[&str] = &[
    ".cargo",
    ".rustup",
    ".local/bin",
    ".local/lib/node_modules", // Runtime for npm-installed CLIs linked from .local/bin.
    ".local/share/uv/python",
    ".local/share/pnpm",
    ".nvm",
    ".volta",
    ".bun",
    ".pyenv",
    ".deno",
];

pub(crate) fn is_secret_name(name: &str) -> bool {
    (name.starts_with(".env") && !matches!(name, ".env.example" | ".env.sample" | ".env.template"))
        || name.starts_with(".secrets")
        || name == "credentials"
}

/// Existing `.env*` / `.secrets*` / `credentials` entries under `root`.
// ponytail: bounded walk (depth 4, skipping .git/node_modules/target); Seatbelt uses regexes instead.
fn secret_files(root: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_secret_name(&name) {
            out.push(path);
        } else if is_dir && depth > 0 && !matches!(&*name, ".git" | "node_modules" | "target") {
            secret_files(&path, depth - 1, out);
        }
    }
}

fn mask(path: &Path, args: &mut Vec<OsString>) {
    if path.is_dir() {
        args.extend(["--tmpfs".into(), path.into()]);
    } else {
        args.extend(["--ro-bind".into(), "/dev/null".into(), path.into()]);
    }
}

/// Builds the mount list while tracking which host paths are visible inside the sandbox.
#[derive(Default)]
struct Mounts {
    args: Vec<OsString>,
    /// `(path, writable)` in mount order so later mounts shadow earlier ones.
    visible: Vec<(PathBuf, bool)>,
}

impl Mounts {
    fn bind(&mut self, flag: &str, path: &Path) {
        self.args.extend([
            flag.into(),
            path.as_os_str().into(),
            path.as_os_str().into(),
        ]);
        self.visible.push((path.to_path_buf(), flag == "--bind"));
    }
    /// `path` lies inside something already mounted.
    fn covers(&self, path: &Path) -> bool {
        self.visible.iter().any(|(m, _)| path.starts_with(m))
    }
    /// True when the latest mount covering `path` is writable (`--bind`).
    fn is_writable(&self, path: &Path) -> bool {
        self.visible
            .iter()
            .rev()
            .find(|(m, _)| path.starts_with(m))
            .is_some_and(|(_, writable)| *writable)
    }
    /// `path` or something beneath it is mounted.
    fn exposes(&self, path: &Path) -> bool {
        self.visible
            .iter()
            .any(|(m, _)| path.starts_with(m) || m.starts_with(path))
    }
}

/// `dir` would expose the home directory itself (or `/`) wholesale.
fn too_broad(dir: &Path, home: Option<&Path>) -> bool {
    dir.parent().is_none() || home.is_some_and(|h| h.starts_with(dir) || dir == h.join(".local"))
}

/// Read-only system roots, home toolchains, and the command's `PATH` entries (plus their
/// toolchain prefix for `.../bin` dirs) so binaries and their runtime files resolve.
fn base_mounts(command: &SandboxedCommand, m: &mut Mounts, home: Option<&Path>) {
    for root in SYSTEM_RO.iter().map(Path::new) {
        match root.symlink_metadata() {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(target) = std::fs::read_link(root) {
                    m.args
                        .extend(["--symlink".into(), target.into(), root.into()]);
                }
            }
            Ok(meta) if meta.is_dir() => m.bind("--ro-bind", root),
            _ => {}
        }
    }
    let mut extra: Vec<PathBuf> = home
        .iter()
        .flat_map(|h| HOME_TOOLCHAINS.iter().map(move |t| h.join(t)))
        .collect();
    if let Some(path) = command.env.get("PATH") {
        for dir in std::env::split_paths(path).filter(|d| d.is_absolute()) {
            if dir.file_name().is_some_and(|n| n == "bin")
                && let Some(prefix) = dir.parent()
            {
                extra.push(prefix.to_path_buf());
            }
            extra.push(dir);
        }
    }
    for dir in extra {
        if dir.is_dir() && !too_broad(&dir, home) && !m.covers(&dir) {
            m.bind("--ro-bind", &dir);
        }
    }
}

/// bwrap arguments up to and including `--`, followed by the program and its args.
pub fn bwrap_args(
    spec: &SandboxSpec,
    command: &SandboxedCommand,
) -> Result<Vec<OsString>, SandboxError> {
    require_absolute(spec)?;
    if !spec.worktree.is_dir() {
        return Err(SandboxError::Policy(format!(
            "worktree {} does not exist",
            spec.worktree.display()
        )));
    }
    let mut m = Mounts {
        args: [
            "--die-with-parent",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--new-session",
        ]
        .map(OsString::from)
        .into(),
        visible: Vec::new(),
    };
    match &spec.policy.network {
        SandboxNetwork::Denied | SandboxNetwork::LoopbackOnly { .. } => {
            m.args.push("--unshare-net".into())
        }
        SandboxNetwork::AllowOutbound => {}
        SandboxNetwork::ProxyOnly(addr) => {
            return Err(SandboxError::Unavailable(format!(
                "proxy-only egress to {addr} cannot be enforced with bwrap yet"
            )));
        }
    }
    // No `--ro-bind / /`: the root is an empty tmpfs, so unscanned sibling repos and home
    // secrets are simply absent.
    base_mounts(command, &mut m, std::env::home_dir().as_deref());
    if matches!(spec.policy.network, SandboxNetwork::AllowOutbound)
        && let Ok(resolv) = std::fs::canonicalize("/etc/resolv.conf")
        && resolv.is_file()
        && !m.covers(&resolv)
    {
        m.bind("--ro-bind", &resolv);
    }
    m.args
        .extend(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"].map(OsString::from));
    let mut rules = ordered_rules(spec);
    if let SandboxNetwork::LoopbackOnly { unix_socket_dirs } = &spec.policy.network
        && !unix_socket_dirs.is_empty()
    {
        // Linux pathname AF_UNIX sockets follow the mount namespace, not `--unshare-net`.
        // Bind explicit `unix_socket_dirs` read-only so `UnixStream::connect` succeeds while
        // equal-or-deeper `deny_read` and `writable` rules keep their normal precedence.
        rules.extend(
            unix_socket_dirs
                .iter()
                .map(|dir| (RuleKind::ReadOnly, dir.clone())),
        );
        rules.sort_by_key(|(kind, path)| (path.components().count(), *kind));
        rules.dedup();
    }
    let writable_exact: std::collections::BTreeSet<PathBuf> = rules
        .iter()
        .filter(|(kind, _)| *kind == RuleKind::Allow)
        .map(|(_, path)| path.clone())
        .collect();
    for (kind, path) in rules {
        // ponytail: a missing deny_write target inside a writable bind (e.g. ~/.claude/hooks) can
        // still be created; Seatbelt covers this, bwrap would need a placeholder file.
        // `--dev /dev` already populates safe minimal device nodes (`/dev/null`, `/dev/zero`, ...);
        // bind-mounting host `/dev/null` on top of `--dev /dev` fails with EACCES in Linux userns.
        let special = matches!(path.to_str(), Some("/" | "/dev" | "/tmp" | "/proc"))
            || path.starts_with("/dev");
        if special || !path.exists() {
            if kind == RuleKind::Allow && path == spec.worktree {
                return Err(SandboxError::Policy("worktree must be bindable".into()));
            }
            continue;
        }
        match kind {
            RuleKind::ReadOnly => {
                if !writable_exact.contains(&path) {
                    m.bind("--ro-bind", &path);
                }
            }
            RuleKind::Allow => m.bind("--bind", &path),
            // Re-protect inside a writable mount; Git metadata (worktree common dir) is exposed
            // read-only so `git` works. Any other denied path stays unmounted, hence invisible.
            RuleKind::DenyWrite => {
                if m.is_writable(&path) || path.file_name().is_some_and(|n| n == ".git") {
                    m.bind("--ro-bind", &path);
                }
            }
            RuleKind::DenyAll => {
                if m.covers(&path) {
                    mask(&path, &mut m.args);
                }
            }
        }
    }
    // After the path rules so a sibling's read-only bind cannot shadow the masks.
    let mut found = Vec::new();
    for root in secret_roots(spec).filter(|r| m.exposes(r)) {
        secret_files(root, SECRET_SCAN_DEPTH, &mut found);
    }
    found.retain(|p| m.covers(p));
    found.iter().for_each(|p| mask(p, &mut m.args));
    let mut args = m.args;
    args.extend(["--chdir".into(), command.cwd.clone().into(), "--".into()]);
    args.push(command.program.clone().into());
    args.extend(command.args.iter().map(OsString::from));
    Ok(args)
}

impl SandboxBackend for LinuxBwrapBackend {
    fn platform(&self) -> SandboxPlatform {
        SandboxPlatform::LinuxBwrap
    }

    fn run<'a>(&'a self, spec: &'a SandboxSpec, command: SandboxedCommand) -> RunFuture<'a> {
        Box::pin(async move {
            let args = bwrap_args(spec, &command)?;
            run_process_group(
                &self.bwrap,
                args,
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

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::{SandboxMode, SandboxPolicy};
    use std::{collections::BTreeMap, time::Duration};

    fn cmd(cwd: &Path) -> SandboxedCommand {
        SandboxedCommand {
            program: PathBuf::from("/bin/true"),
            args: vec!["a".into()],
            cwd: cwd.to_path_buf(),
            env: BTreeMap::new(),
            stdin: None,
            timeout: Duration::from_secs(1),
        }
    }

    fn strs(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn builds_fail_closed_args() {
        let root = tempfile::tempdir().expect("tmp");
        let hidden = tempfile::tempdir().expect("hidden");
        let wt = root.path().join("wt");
        let sib = root.path().join("sib");
        let secret = root.path().join("secret");
        let cache = root.path().join("cache");
        for d in [&wt, &wt.join(".git"), &sib.join("nested"), &secret, &cache] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        for f in ["nested/.env", ".envrc", ".env.production", ".env.example"] {
            std::fs::write(sib.join(f), "x").expect("env");
        }
        std::fs::write(hidden.path().join(".env"), "x").expect("env");
        // `cache` makes `sib` visible (it shares a parent), so its secrets must be masked;
        // `hidden` is outside every mount and must not appear at all.
        let spec = SandboxSpec {
            worktree: wt.clone(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![
                    PathBuf::from("/tmp"),
                    root.path().join("missing"),
                    root.path().to_path_buf(),
                ],
                deny_read: vec![secret.clone()],
                deny_write: vec![sib.clone(), wt.join(".git"), hidden.path().to_path_buf()],
                network: SandboxNetwork::Denied,
            },
        };
        let a = strs(&bwrap_args(&spec, &cmd(&wt)).expect("args"));
        let joined = a.join(" ");
        let s = |p: &Path| p.display().to_string();
        assert!(joined.starts_with("--die-with-parent --unshare-pid"));
        assert!(a.contains(&"--unshare-net".into()));
        assert!(
            !joined.contains("--ro-bind / /"),
            "host root must not be bound"
        );
        if Path::new("/usr").is_dir() {
            assert!(joined.contains("--ro-bind /usr /usr"));
        }
        assert!(joined.contains(&format!("--bind {} {}", s(&wt), s(&wt))));
        assert!(joined.contains(&format!("--ro-bind {} {}", s(&sib), s(&sib))));
        assert!(joined.contains(&format!("--tmpfs {}", s(&secret))));
        for f in ["nested/.env", ".envrc", ".env.production"] {
            assert!(
                joined.contains(&format!("/dev/null {}", s(&sib.join(f)))),
                "{f}"
            );
        }
        assert!(!joined.contains(".env.example"));
        assert!(!joined.contains("missing"));
        assert!(!joined.contains(&s(hidden.path())), "{joined}");
        let bind = joined.find(&format!("--bind {}", s(&wt))).expect("bind");
        let git = joined
            .find(&format!("--ro-bind {}", s(&wt.join(".git"))))
            .expect("git");
        assert!(
            bind < git,
            "worktree .git must be re-protected after the writable bind"
        );
        assert!(joined.ends_with("-- /bin/true a"));
    }

    #[test]
    fn unrelated_siblings_and_home_are_not_mounted() {
        let root = tempfile::tempdir().expect("tmp");
        let wt = root.path().join("wt");
        let sib = root.path().join("sib");
        let common = sib.join(".git");
        for d in [&wt, &common] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(sib.join(".env"), "x").expect("env");
        let holdouts = root.path().join("holdouts");
        let fixtures = holdouts.join("selected");
        std::fs::create_dir_all(&fixtures).expect("fixtures");
        let spec = SandboxSpec {
            worktree: wt.clone(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![fixtures.clone()],
                writable: vec![],
                deny_read: vec![holdouts.clone()],
                deny_write: vec![sib.clone(), common.clone()],
                network: SandboxNetwork::Denied,
            },
        };
        let mut c = cmd(&wt);
        let home = std::env::home_dir().expect("home");
        c.env.insert(
            "PATH".into(),
            format!("/usr/bin:{}:{}", home.display(), home.join("bin").display()),
        );
        let a = strs(&bwrap_args(&spec, &c).expect("args"));
        let s = |p: &Path| p.display().to_string();
        assert!(
            a.windows(3)
                .any(|w| w == ["--ro-bind", &s(&fixtures), &s(&fixtures)])
        );
        assert!(!a.contains(&s(&holdouts)));
        // Only the git common dir is exposed (read-only); the sibling checkout is invisible.
        assert!(
            a.windows(3)
                .any(|w| w == ["--ro-bind", &s(&common), &s(&common)])
        );
        assert!(!a.contains(&s(&sib)));
        assert!(!a.iter().any(|x| x.ends_with(".env")));
        assert!(!a.contains(&s(&home)), "home must never be bound wholesale");
    }

    #[test]
    fn local_npm_runtime_is_mounted_read_only() {
        let home = tempfile::tempdir().unwrap();
        let modules = home.path().join(".local/lib/node_modules");
        std::fs::create_dir_all(&modules).unwrap();
        let mut mounts = Mounts::default();
        base_mounts(&cmd(home.path()), &mut mounts, Some(home.path()));
        assert!(
            mounts
                .args
                .windows(3)
                .any(|w| w[0] == "--ro-bind" && w[1] == modules && w[2] == modules)
        );
        assert!(!mounts.covers(&home.path().join(".local/lib")));
    }

    #[test]
    fn env_name_matcher() {
        for n in [
            ".env",
            ".envrc",
            ".env.local",
            ".env.production",
            ".secrets.json",
            "credentials",
        ] {
            assert!(is_secret_name(n), "{n}");
        }
        for n in [
            ".env.example",
            ".env.sample",
            ".env.template",
            "env",
            "README",
        ] {
            assert!(!is_secret_name(n), "{n}");
        }
    }

    #[test]
    fn proxy_only_is_unavailable_not_downgraded() {
        let wt = tempfile::tempdir().expect("tmp");
        let spec = SandboxSpec {
            worktree: wt.path().to_path_buf(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![],
                deny_read: vec![],
                deny_write: vec![],
                network: SandboxNetwork::ProxyOnly("127.0.0.1:9".parse().expect("addr")),
            },
        };
        assert!(matches!(
            bwrap_args(&spec, &cmd(wt.path())),
            Err(SandboxError::Unavailable(_))
        ));
    }

    #[test]
    fn does_not_bind_host_dev_null_over_dev_tmpfs() {
        let wt = tempfile::tempdir().expect("tmp");
        let spec = SandboxSpec {
            worktree: wt.path().to_path_buf(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![PathBuf::from("/dev/null")],
                deny_read: vec![],
                deny_write: vec![],
                network: SandboxNetwork::Denied,
            },
        };
        let a = strs(&bwrap_args(&spec, &cmd(wt.path())).expect("args"));
        assert!(a.windows(2).any(|w| w == ["--dev", "/dev"]));
        assert!(
            !a.windows(3)
                .any(|w| w == ["--bind", "/dev/null", "/dev/null"]),
            "host /dev/null must not be bind-mounted over --dev /dev: {a:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn allow_outbound_mounts_readonly_broker_socket_dir_once() {
        let root = tempfile::tempdir().expect("root");
        let home = root.path().join("home");
        let wt = root.path().join("wt");
        let ephem = root.path().join("ephem");
        let broker = root.path().join("broker");
        for d in [
            &home.join(".codex"),
            &home.join(".claude"),
            &home.join(".gemini"),
            &home.join(".config/antigravity"),
            &wt,
            &ephem,
            &broker,
        ] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let mut spec = SandboxSpec {
            worktree: wt.clone(),
            policy: crate::build_default_policy(
                &wt,
                &[],
                None,
                None,
                &[],
                SandboxMode::Strict,
                SandboxNetwork::Denied,
            ),
        };
        let mut env = BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("PATH".into(), "/usr/bin".into()),
        ]);
        crate::configure_managed_codex(&mut spec, &mut env, &ephem, Some(broker.clone()))
            .expect("configure managed codex");

        let mut command = cmd(&wt);
        command.env = env;
        let a = strs(&bwrap_args(&spec, &command).expect("args"));
        let ephem_real = ephem.canonicalize().expect("ephem").display().to_string();
        let broker_real = broker.canonicalize().expect("broker").display().to_string();

        assert!(
            !a.contains(&"--unshare-net".to_string()),
            "AllowOutbound must not pass --unshare-net"
        );
        let tmpfs_pos = a
            .windows(2)
            .position(|w| w == ["--tmpfs", "/tmp"])
            .expect("tmpfs /tmp");
        let broker_binds: Vec<usize> = a
            .windows(3)
            .enumerate()
            .filter_map(|(idx, w)| (w == ["--ro-bind", &broker_real, &broker_real]).then_some(idx))
            .collect();
        assert_eq!(
            broker_binds.len(),
            1,
            "broker socket dir should be --ro-bind mounted exactly once: {a:?}"
        );
        assert!(
            tmpfs_pos < broker_binds[0],
            "broker socket dir must be mounted after --tmpfs /tmp"
        );
        assert!(
            !a.windows(3)
                .any(|w| w == ["--bind", &broker_real, &broker_real]),
            "broker socket dir must not be writable"
        );
        assert!(
            a.windows(3)
                .any(|w| w == ["--bind", &ephem_real, &ephem_real]),
            "ephemeral CODEX_HOME must be bound writable"
        );
        assert!(
            !a.windows(3)
                .any(|w| w == ["--ro-bind", &ephem_real, &ephem_real]),
            "ephemeral CODEX_HOME should not have a redundant --ro-bind"
        );
        for ambient in [".codex", ".claude", ".gemini", ".config/antigravity"] {
            let p = home.join(ambient).canonicalize().expect("ambient");
            let s = p.display().to_string();
            assert!(
                !a.windows(3)
                    .any(|w| (w[0] == "--bind" || w[0] == "--ro-bind") && w[1] == s),
                "ambient {ambient} must never be bound: {a:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn loopback_only_binds_unix_socket_dirs_readonly_unless_writable_or_denied() {
        let root = tempfile::tempdir().expect("root");
        let wt = root.path().join("wt");
        let ro_sock = root.path().join("ro-sock");
        let rw_sock = root.path().join("rw-sock");
        let denied_sock = root.path().join("denied-sock");
        for d in [&wt, &ro_sock, &rw_sock, &denied_sock] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let spec = SandboxSpec {
            worktree: wt.clone(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![rw_sock.clone()],
                deny_read: vec![denied_sock.clone()],
                deny_write: vec![],
                network: SandboxNetwork::LoopbackOnly {
                    unix_socket_dirs: vec![ro_sock.clone(), rw_sock.clone(), denied_sock.clone()],
                },
            },
        };
        let a = strs(&bwrap_args(&spec, &cmd(&wt)).expect("args"));
        let s = |p: &Path| p.display().to_string();
        assert!(a.contains(&"--unshare-net".to_string()));
        assert!(
            a.windows(3)
                .any(|w| w == ["--ro-bind", &s(&ro_sock), &s(&ro_sock)]),
            "ro_sock must be mounted read-only: {a:?}"
        );
        assert!(
            a.windows(3)
                .any(|w| w == ["--bind", &s(&rw_sock), &s(&rw_sock)]),
            "rw_sock must be mounted writable: {a:?}"
        );
        assert!(
            !a.windows(3)
                .any(|w| w == ["--ro-bind", &s(&rw_sock), &s(&rw_sock)]),
            "rw_sock must not get a redundant --ro-bind: {a:?}"
        );
        assert!(
            a.windows(2).any(|w| w == ["--tmpfs", &s(&denied_sock)]),
            "denied_sock must be masked by deny_read: {a:?}"
        );
    }

    #[test]
    fn unavailable_without_bwrap() {
        if !cfg!(target_os = "linux") || find_on_path("bwrap").is_none() {
            assert!(matches!(
                LinuxBwrapBackend::new(),
                Err(SandboxError::Unavailable(_))
            ));
        }
    }
}
