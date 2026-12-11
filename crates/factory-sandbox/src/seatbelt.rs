//! macOS Seatbelt (`sandbox-exec`) deny-default-write backend.
use crate::{
    backend::{RuleKind, RunFuture, ordered_rules, require_absolute, secret_roots},
    proc::{DEFAULT_MAX_OUTPUT_BYTES, run_process_group},
};
use factory_core::{
    SandboxBackend, SandboxError, SandboxNetwork, SandboxPlatform, SandboxSpec, SandboxedCommand,
};
use std::path::{Path, PathBuf};

#[cfg(all(test, target_os = "macos"))]
#[path = "../../test_support/seatbelt.rs"]
mod test_host;

pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Debug, Clone, Copy)]
pub struct MacOsSeatbeltBackend(());

impl MacOsSeatbeltBackend {
    /// Fails closed unless running on macOS with `/usr/bin/sandbox-exec` present.
    pub fn new() -> Result<Self, SandboxError> {
        if !cfg!(target_os = "macos") {
            return Err(SandboxError::Unavailable("Seatbelt requires macOS".into()));
        }
        if !Path::new(SANDBOX_EXEC).is_file() {
            return Err(SandboxError::Unavailable(format!(
                "{SANDBOX_EXEC} not found"
            )));
        }
        Ok(Self(()))
    }
}

/// The given path plus its symlink-resolved form (Seatbelt matches on real paths, e.g. `/private/tmp`).
fn variants(p: &Path) -> Vec<PathBuf> {
    let real = p.canonicalize().ok().or_else(|| {
        let parent = p.parent()?.canonicalize().ok()?;
        Some(parent.join(p.file_name()?))
    });
    let mut out = vec![p.to_path_buf()];
    out.extend(real.filter(|r| r != p));
    out
}

fn utf8(p: &Path) -> Result<&str, SandboxError> {
    let s = p
        .to_str()
        .ok_or_else(|| SandboxError::Policy(format!("non-UTF-8 sandbox path {}", p.display())))?;
    if s.contains(['\0', '\n', '\r']) {
        return Err(SandboxError::Policy(format!(
            "control character in sandbox path {s:?}"
        )));
    }
    Ok(s)
}

/// SBPL string literal.
fn sb_str(p: &Path) -> Result<String, SandboxError> {
    Ok(format!(
        "\"{}\"",
        utf8(p)?.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

/// Regex-escaped path for use inside an SBPL `#"..."` literal, which cannot contain `"`.
fn sb_regex(p: &Path) -> Result<String, SandboxError> {
    let s = utf8(p)?;
    if s.contains('"') {
        return Err(SandboxError::Policy(format!("quote in sandbox path {s:?}")));
    }
    Ok(s.chars().fold(String::new(), |mut out, c| {
        if "\\.+*?^$()[]{}|".contains(c) {
            out.push('\\');
        }
        out.push(c);
        out
    }))
}

/// Build the Seatbelt profile for `spec`.
pub fn seatbelt_profile(spec: &SandboxSpec) -> Result<String, SandboxError> {
    require_absolute(spec)?;
    let mut lines = vec![
        "(version 1)".to_string(),
        "(allow default)".into(),
        "(deny file-write*)".into(),
    ];
    // Sibling secrets first so the hard subpath denies below still win over the example allowlist.
    for root in secret_roots(spec) {
        for v in variants(root) {
            let re = sb_regex(&v)?;
            lines.push(format!(
                r#"(deny file-read* (regex #"^{re}(/.*)?/\.env[^/]*$"))"#
            ));
            lines.push(format!(
                r#"(deny file-read* (regex #"^{re}(/.*)?/(\.secrets[^/]*|credentials)(/.*)?$"))"#
            ));
            lines.push(format!(
                r#"(allow file-read* (regex #"^{re}(/.*)?/\.env\.(example|sample|template)$"))"#
            ));
        }
    }
    let rules = ordered_rules(spec);
    let deny_all_variants: std::collections::BTreeSet<PathBuf> = rules
        .iter()
        .filter(|(kind, _)| *kind == RuleKind::DenyAll)
        .flat_map(|(_, path)| variants(path))
        .collect();
    let mut traversal_allowed = std::collections::BTreeSet::new();
    for (kind, path) in &rules {
        let op = match kind {
            RuleKind::ReadOnly => "allow file-read*",
            RuleKind::Allow => "allow file-write*",
            RuleKind::DenyWrite => "deny file-write*",
            RuleKind::DenyAll => "deny file-read* file-write*",
        };
        for v in variants(path) {
            // Allow stat() traversal through exact ancestor directories between a `deny_read`
            // parent and a deeper allowed child (e.g. `runs/<id>/evidence` under `deny runs/`)
            // so `mkdir -p`, Node `mkdir({recursive:true})`, and Playwright work while `readdir`
            // and file reads on those ancestors remain denied.
            if matches!(kind, RuleKind::ReadOnly | RuleKind::Allow)
                && !deny_all_variants.contains(&v)
            {
                for denied in &deny_all_variants {
                    if v != *denied && v.starts_with(denied) {
                        let mut cur = v.parent();
                        while let Some(anc) = cur {
                            if !anc.starts_with(denied) {
                                break;
                            }
                            if traversal_allowed.insert(anc.to_path_buf()) {
                                lines.push(format!(
                                    "(allow file-read-metadata (literal {}))",
                                    sb_str(anc)?
                                ));
                            }
                            if anc == denied.as_path() {
                                break;
                            }
                            cur = anc.parent();
                        }
                    }
                }
            }
            lines.push(format!("({op} (subpath {}))", sb_str(&v)?));
        }
    }
    match &spec.policy.network {
        SandboxNetwork::AllowOutbound => {
            // Seatbelt's `file-read*` denies do not block `connect(2)` on AF_UNIX sockets, so
            // mirror path rules onto Unix-socket network ops in depth order: `deny_read` roots
            // block local socket access, while explicit `readable` socket dirs (e.g. the Codex
            // token broker dir) allow `network-outbound` connect without permitting `bind`.
            for (kind, path) in &rules {
                for v in variants(path) {
                    let s = sb_str(&v)?;
                    match kind {
                        RuleKind::DenyAll => {
                            // Use explicit leaf ops (not `network*`) so last-match-wins ordering
                            // against earlier `(allow network-outbound ...)` rules is preserved.
                            lines.push(format!(
                                "(deny network-bind network-inbound network-outbound (subpath {s}))"
                            ));
                        }
                        RuleKind::ReadOnly => {
                            lines.push(format!("(allow network-outbound (subpath {s}))"));
                        }
                        RuleKind::Allow => {
                            lines.push(format!("(allow network-bind (subpath {s}))"));
                            lines.push(format!("(allow network-inbound (subpath {s}))"));
                            lines.push(format!("(allow network-outbound (subpath {s}))"));
                        }
                        RuleKind::DenyWrite => {
                            lines.push(format!("(deny network-bind (subpath {s}))"));
                        }
                    }
                }
            }
        }
        SandboxNetwork::Denied => lines.push("(deny network*)".into()),
        SandboxNetwork::LoopbackOnly { unix_socket_dirs } => {
            lines.push("(deny network*)".into());
            lines.push("(allow network-bind (local ip \"localhost:*\"))".into());
            lines.push("(allow network-inbound (local ip \"localhost:*\"))".into());
            lines.push("(allow network-outbound (remote ip \"localhost:*\"))".into());
            for dir in unix_socket_dirs {
                for v in variants(dir) {
                    let s = sb_str(&v)?;
                    lines.push(format!("(allow network-bind (subpath {s}))"));
                    lines.push(format!("(allow network-inbound (subpath {s}))"));
                    lines.push(format!("(allow network-outbound (subpath {s}))"));
                }
            }
        }
        SandboxNetwork::ProxyOnly(addr) => {
            if !addr.ip().is_loopback() || addr.port() == 0 {
                return Err(SandboxError::Policy(format!(
                    "proxy-only network needs a concrete loopback address, got {addr}"
                )));
            }
            // Seatbelt only accepts `localhost` (covering 127.0.0.1 and ::1) or `*` as host.
            lines.push("(deny network*)".into());
            lines.push(format!(
                "(allow network-outbound (remote ip \"localhost:{}\"))",
                addr.port()
            ));
        }
    }
    Ok(lines.join("\n"))
}

impl SandboxBackend for MacOsSeatbeltBackend {
    fn platform(&self) -> SandboxPlatform {
        SandboxPlatform::MacOsSeatbelt
    }

    fn run<'a>(&'a self, spec: &'a SandboxSpec, command: SandboxedCommand) -> RunFuture<'a> {
        Box::pin(async move {
            let profile = seatbelt_profile(spec)?;
            let mut args = vec![
                "-p".into(),
                profile.into(),
                command.program.into_os_string(),
            ];
            args.extend(command.args.into_iter().map(Into::into));
            run_process_group(
                SANDBOX_EXEC,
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
    #[cfg(unix)]
    use factory_core::{SandboxMode, SandboxPolicy};

    #[cfg(unix)]
    fn spec(wt: &Path, network: SandboxNetwork) -> SandboxSpec {
        SandboxSpec {
            worktree: wt.to_path_buf(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![],
                deny_read: vec![PathBuf::from("/x/hold\"outs")],
                deny_write: vec![PathBuf::from("/sib/repo"), wt.join(".git")],
                network,
            },
        }
    }

    #[cfg(unix)]
    #[test]
    fn profile_escapes_and_orders() {
        let p =
            seatbelt_profile(&spec(Path::new("/w/t"), SandboxNetwork::Denied)).expect("profile");
        assert!(p.starts_with("(version 1)\n(allow default)\n(deny file-write*)"));
        assert!(p.contains(r#"(deny file-read* file-write* (subpath "/x/hold\"outs"))"#));
        assert!(p.contains(r#"(regex #"^/sib/repo(/.*)?/\.env[^/]*$")"#));
        let allow = p
            .find(r#"(allow file-write* (subpath "/w/t"))"#)
            .expect("allow");
        let git = p
            .find(r#"(deny file-write* (subpath "/w/t/.git"))"#)
            .expect("git");
        assert!(allow < git);
        assert!(p.ends_with("(deny network*)"));

        let loopback = seatbelt_profile(&spec(
            Path::new("/w/t"),
            SandboxNetwork::LoopbackOnly {
                unix_socket_dirs: vec![PathBuf::from("/tmp/fh-1")],
            },
        ))
        .expect("loopback profile");
        assert!(loopback.contains("(deny network*)"));
        assert!(loopback.contains(r#"(allow network-bind (local ip "localhost:*"))"#));
        assert!(loopback.contains(r#"(allow network-inbound (local ip "localhost:*"))"#));
        assert!(loopback.contains(r#"(allow network-outbound (remote ip "localhost:*"))"#));
        assert!(loopback.contains(r#"(allow network-bind (subpath "/tmp/fh-1"))"#));
        assert!(loopback.contains(r#"(allow network-inbound (subpath "/tmp/fh-1"))"#));
        assert!(loopback.contains(r#"(allow network-outbound (subpath "/tmp/fh-1"))"#));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_injection_and_relative_paths() {
        let mut s = spec(Path::new("/w/t"), SandboxNetwork::Denied);
        s.policy.writable.push(PathBuf::from("/a\n(allow default)"));
        assert!(matches!(seatbelt_profile(&s), Err(SandboxError::Policy(_))));
        let mut s = spec(Path::new("/w/t"), SandboxNetwork::Denied);
        s.policy.deny_write.push(PathBuf::from("/sib/\"quote"));
        assert!(matches!(seatbelt_profile(&s), Err(SandboxError::Policy(_))));
        let s = spec(Path::new("rel"), SandboxNetwork::Denied);
        assert!(matches!(seatbelt_profile(&s), Err(SandboxError::Policy(_))));
        let s = spec(
            Path::new("/w"),
            SandboxNetwork::ProxyOnly("10.0.0.1:80".parse().expect("addr")),
        );
        assert!(matches!(seatbelt_profile(&s), Err(SandboxError::Policy(_))));
    }

    #[test]
    fn regex_escaping() {
        assert_eq!(
            sb_regex(Path::new("/a.b+c(d)")).expect("re"),
            r"/a\.b\+c\(d\)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn allow_outbound_scopes_unix_sockets_to_policy_rules() {
        let mut s = spec(Path::new("/w/t"), SandboxNetwork::AllowOutbound);
        s.policy.deny_read = vec![PathBuf::from("/x/denied")];
        s.policy.readable.push(PathBuf::from("/tmp/broker-sock"));
        s.policy.deny_write.push(PathBuf::from("/tmp/broker-sock"));
        s.policy.readable.push(PathBuf::from("/x/denied/broker"));
        s.policy.deny_write.push(PathBuf::from("/x/denied/broker"));

        let p = seatbelt_profile(&s).expect("allow outbound profile");
        assert!(!p.contains("\n(deny network*)\n"));
        assert!(p.contains(
            r#"(deny network-bind network-inbound network-outbound (subpath "/x/denied"))"#
        ));
        assert!(p.contains(r#"(allow network-outbound (subpath "/tmp/broker-sock"))"#));
        assert!(p.contains(r#"(deny network-bind (subpath "/tmp/broker-sock"))"#));
        let denied_pos = p
            .find(r#"(deny network-bind network-inbound network-outbound (subpath "/x/denied"))"#)
            .expect("denied network");
        let nested_ok = p
            .find(r#"(allow network-outbound (subpath "/x/denied/broker"))"#)
            .expect("nested broker outbound");
        assert!(denied_pos < nested_ok);
    }

    #[cfg(target_os = "macos")]
    mod live {
        use super::*;
        use std::{collections::BTreeMap, time::Duration};

        fn host_rejected(out: &std::process::Output) -> bool {
            if !test_host::seatbelt_blocked() {
                return false;
            }
            assert!(!out.status.success());
            assert_eq!(
                String::from_utf8_lossy(&out.stderr).trim(),
                test_host::SEATBELT_REJECTION
            );
            assert!(out.stdout.is_empty());
            true
        }

        async fn sh(spec: &SandboxSpec, script: &str) -> std::process::Output {
            let cmd = SandboxedCommand {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".into(), script.into()],
                cwd: spec.worktree.clone(),
                env: BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
                stdin: None,
                timeout: Duration::from_secs(20),
            };
            MacOsSeatbeltBackend::new()
                .expect("seatbelt")
                .run(spec, cmd)
                .await
                .expect("run")
        }

        #[tokio::test]
        async fn denies_writes_outside_worktree_and_secret_reads() {
            let wt = tempfile::tempdir().expect("wt");
            let outside = tempfile::tempdir().expect("outside");
            let sib = tempfile::tempdir().expect("sib");
            for f in [".env", ".envrc", ".env.local", ".env.production"] {
                std::fs::write(sib.path().join(f), "SECRET=1").expect("env");
            }
            std::fs::write(sib.path().join(".env.example"), "SECRET=").expect("example");
            std::fs::write(outside.path().join("secret"), "s").expect("secret");
            std::fs::create_dir(wt.path().join(".git")).expect("git");
            let s = SandboxSpec {
                worktree: wt.path().to_path_buf(),
                policy: SandboxPolicy {
                    mode: SandboxMode::Strict,
                    readable: vec![],
                    writable: vec![],
                    deny_read: vec![outside.path().to_path_buf()],
                    deny_write: vec![sib.path().to_path_buf(), wt.path().join(".git")],
                    network: SandboxNetwork::Denied,
                },
            };
            let w = wt.path().display();
            let o = outside.path().display();
            let sb = sib.path().display();
            let ok = sh(&s, &format!("echo hi > {w}/ok")).await;
            if host_rejected(&ok) {
                assert!(!wt.path().join("ok").exists());
                return;
            }
            assert!(
                ok.status.success(),
                "{}",
                String::from_utf8_lossy(&ok.stderr)
            );
            for denied in [
                format!("echo x > {o}/new"),
                format!("echo x > {w}/.git/HEAD"),
                format!("echo x > {sb}/planted"),
                format!("cat {o}/secret"),
                format!("cat {sb}/.env"),
                format!("cat {sb}/.envrc"),
                format!("cat {sb}/.env.local"),
                format!("cat {sb}/.env.production"),
            ] {
                let out = sh(&s, &denied).await;
                assert!(!out.status.success(), "should be denied: {denied}");
            }
            let example = sh(&s, &format!("cat {sb}/.env.example")).await;
            assert!(example.status.success());
            assert!(!outside.path().join("new").exists());
        }

        #[tokio::test]
        async fn default_policy_nested_worktree() {
            let root = tempfile::tempdir().expect("factory");
            let f = root.path();
            let wt = f.join("worktrees/repo/run1");
            std::fs::create_dir_all(wt.join(".git")).expect("wt");
            std::fs::create_dir_all(f.join("state")).expect("state");
            std::fs::write(f.join("state/db"), "x").expect("db");
            let policy = crate::build_default_policy(
                &wt,
                &[],
                Some(f),
                None,
                &[],
                SandboxMode::Strict,
                SandboxNetwork::Denied,
            );
            let s = SandboxSpec {
                worktree: wt.clone(),
                policy,
            };
            let (w, fr) = (wt.display(), f.display());
            let ok = sh(
                &s,
                &format!("echo hi > {w}/ok && echo t > $TMPDIR/x 2>/dev/null; true"),
            )
            .await;
            if host_rejected(&ok) {
                assert!(!wt.join("ok").exists());
                return;
            }
            assert!(
                ok.status.success(),
                "{}",
                String::from_utf8_lossy(&ok.stderr)
            );
            assert!(wt.join("ok").exists());
            for denied in [
                format!("echo x > {fr}/factory.local.toml"),
                format!("echo x > {fr}/worktrees/repo/run2"),
                format!("echo x > {w}/.git/config"),
                format!("cat {fr}/state/db"),
            ] {
                assert!(
                    !sh(&s, &denied).await.status.success(),
                    "should be denied: {denied}"
                );
            }
        }

        #[tokio::test]
        async fn proxy_only_allows_just_the_proxy_port() {
            let proxy = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let other = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = |l: &std::net::TcpListener| l.local_addr().expect("addr").port();
            let wt = tempfile::tempdir().expect("wt");
            let s = SandboxSpec {
                worktree: wt.path().to_path_buf(),
                policy: SandboxPolicy {
                    mode: SandboxMode::Strict,
                    readable: vec![],
                    writable: vec![],
                    deny_read: vec![],
                    deny_write: vec![],
                    network: SandboxNetwork::ProxyOnly(proxy.local_addr().expect("addr")),
                },
            };
            let probe = |p: u16| format!("/usr/bin/nc -z -w 2 127.0.0.1 {p}");
            let allowed = sh(&s, &probe(port(&proxy))).await;
            if host_rejected(&allowed) {
                return;
            }
            assert!(allowed.status.success());
            assert!(!sh(&s, &probe(port(&other))).await.status.success());
        }

        #[tokio::test]
        async fn loopback_only_allows_local_sockets_and_blocks_external() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            let port = listener.local_addr().expect("addr").port();
            let allowed_sock = tempfile::Builder::new()
                .prefix("sb-ok-")
                .tempdir_in("/tmp")
                .expect("allowed sock");
            let wt = tempfile::tempdir().expect("wt");
            let s = SandboxSpec {
                worktree: wt.path().to_path_buf(),
                policy: SandboxPolicy {
                    mode: SandboxMode::Strict,
                    readable: vec![],
                    writable: vec![allowed_sock.path().to_path_buf()],
                    deny_read: vec![],
                    deny_write: vec![],
                    network: SandboxNetwork::LoopbackOnly {
                        unix_socket_dirs: vec![allowed_sock.path().to_path_buf()],
                    },
                },
            };
            let allowed = sh(&s, &format!("/usr/bin/nc -z -w 2 127.0.0.1 {port}")).await;
            if host_rejected(&allowed) {
                return;
            }
            assert!(allowed.status.success());
            assert!(
                !sh(&s, "/usr/bin/nc -z -w 1 1.1.1.1 80")
                    .await
                    .status
                    .success()
            );
            let ok_sock = allowed_sock.path().join("ok.sock");
            let ok_out = sh(
                &s,
                &format!(
                    "/usr/bin/perl -MIO::Socket::UNIX -e 'my $p=shift; my $s=IO::Socket::UNIX->new(Type=>SOCK_STREAM,Local=>$p,Listen=>1) or die \"bind:$!\"; my $c=IO::Socket::UNIX->new(Type=>SOCK_STREAM,Peer=>$p) or die \"conn:$!\";' '{}'",
                    ok_sock.to_str().expect("utf8"),
                ),
            )
            .await;
            assert!(
                ok_out.status.success(),
                "allowed unix socket failed: stdout={} stderr={}",
                String::from_utf8_lossy(&ok_out.stdout),
                String::from_utf8_lossy(&ok_out.stderr),
            );
            let denied_sock = tempfile::Builder::new()
                .prefix("sb-no-")
                .tempdir_in("/tmp")
                .expect("denied sock");
            let denied_path = denied_sock.path().join("host.sock");
            let _host_unix =
                std::os::unix::net::UnixListener::bind(&denied_path).expect("host unix bind");
            let denied_out = sh(
                &s,
                &format!(
                    "/usr/bin/perl -MIO::Socket::UNIX -e 'IO::Socket::UNIX->new(Type=>SOCK_STREAM,Peer=>shift) or die \"conn:$!\"' '{}'",
                    denied_path.to_str().expect("utf8"),
                ),
            )
            .await;
            assert!(
                !denied_out.status.success(),
                "sandbox must not connect to Unix sockets outside scoped dirs"
            );
        }

        #[tokio::test]
        async fn nested_allowed_child_under_deny_read_supports_mkdir_p_without_listing_parent() {
            let root = tempfile::tempdir().expect("root");
            let runs = root.path().join("runs");
            let evidence = runs.join("run1/evidence");
            let other = runs.join("other");
            std::fs::create_dir_all(&evidence).expect("evidence");
            std::fs::create_dir_all(&other).expect("other");
            std::fs::write(other.join("secret"), "top-secret").expect("secret");
            let wt = tempfile::tempdir().expect("wt");
            let s = SandboxSpec {
                worktree: wt.path().to_path_buf(),
                policy: SandboxPolicy {
                    mode: SandboxMode::Strict,
                    readable: vec![evidence.clone()],
                    writable: vec![evidence.clone()],
                    deny_read: vec![runs.clone()],
                    deny_write: vec![],
                    network: SandboxNetwork::Denied,
                },
            };
            let ev = evidence.display();
            let r = runs.display();
            let o = other.display();
            let allowed = sh(&s, &format!("mkdir -p {ev} && echo ok > {ev}/out.txt")).await;
            if host_rejected(&allowed) {
                assert!(!evidence.join("out.txt").exists());
                return;
            }
            assert!(allowed.status.success());
            assert!(!sh(&s, &format!("ls {r}")).await.status.success());
            assert!(!sh(&s, &format!("cat {o}/secret")).await.status.success());
            assert!(!sh(&s, &format!("touch {r}/evil")).await.status.success());
        }

        #[tokio::test]
        async fn allow_outbound_permits_readonly_broker_socket_and_blocks_denied_sockets() {
            use std::io::Write as _;
            use std::os::unix::fs::PermissionsExt as _;

            let broker_dir = tempfile::Builder::new()
                .prefix("sb-brk-")
                .tempdir_in("/tmp")
                .expect("broker dir");
            std::fs::set_permissions(broker_dir.path(), std::fs::Permissions::from_mode(0o700))
                .expect("chmod broker dir");
            let broker_sock = broker_dir.path().join("tok.sock");
            let broker_listener =
                std::os::unix::net::UnixListener::bind(&broker_sock).expect("bind broker");
            std::fs::set_permissions(&broker_sock, std::fs::Permissions::from_mode(0o600))
                .expect("chmod broker sock");
            let broker_server = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = broker_listener.accept() {
                    let _ = stream.write_all(b"BROKER_OK");
                }
            });

            let denied_dir = tempfile::Builder::new()
                .prefix("sb-den-")
                .tempdir_in("/tmp")
                .expect("denied dir");
            let denied_sock = denied_dir.path().join("sec.sock");
            let _denied_listener =
                std::os::unix::net::UnixListener::bind(&denied_sock).expect("bind denied");

            let wt = tempfile::tempdir().expect("wt");
            let ephem = tempfile::tempdir().expect("ephem");
            let mut policy = crate::build_default_policy(
                wt.path(),
                &[],
                None,
                None,
                &[],
                SandboxMode::Strict,
                SandboxNetwork::Denied,
            );
            policy.deny_read.push(denied_dir.path().to_path_buf());
            let mut s = SandboxSpec {
                worktree: wt.path().to_path_buf(),
                policy,
            };
            let mut env = BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]);
            crate::configure_managed_codex(
                &mut s,
                &mut env,
                ephem.path(),
                Some(broker_dir.path().to_path_buf()),
            )
            .expect("configure managed codex");

            let connect_cmd = format!(
                "/usr/bin/perl -MIO::Socket::UNIX -e 'my $c=IO::Socket::UNIX->new(Type=>SOCK_STREAM,Peer=>shift) or die \"conn:$!\"; print <$c>;' '{}'",
                broker_sock.to_str().expect("utf8")
            );
            let ok = sh(&s, &connect_cmd).await;
            if host_rejected(&ok) {
                return;
            }
            assert!(
                ok.status.success(),
                "broker socket connect failed: stdout={} stderr={}",
                String::from_utf8_lossy(&ok.stdout),
                String::from_utf8_lossy(&ok.stderr),
            );
            assert_eq!(String::from_utf8_lossy(&ok.stdout), "BROKER_OK");
            let _ = broker_server.join();

            // Broker directory must stay read-only (no writes or unlinks even though `/tmp` is writable).
            assert!(
                !sh(&s, &format!("touch '{}/evil'", broker_dir.path().display()))
                    .await
                    .status
                    .success(),
                "must not write inside broker socket dir"
            );
            assert!(
                !sh(&s, &format!("rm -f '{}'", broker_sock.display()))
                    .await
                    .status
                    .success(),
                "must not unlink broker socket"
            );

            // Unix sockets inside `deny_read` directories must stay blocked under AllowOutbound.
            let denied_cmd = format!(
                "/usr/bin/perl -MIO::Socket::UNIX -e 'IO::Socket::UNIX->new(Type=>SOCK_STREAM,Peer=>shift) or die \"conn:$!\"' '{}'",
                denied_sock.to_str().expect("utf8")
            );
            assert!(
                !sh(&s, &denied_cmd).await.status.success(),
                "must not connect to Unix socket inside deny_read dir under AllowOutbound"
            );
        }

        #[tokio::test]
        async fn loopback_only_allows_readonly_unix_socket_dir() {
            use std::io::Write as _;
            use std::os::unix::fs::PermissionsExt as _;

            let broker_dir = tempfile::Builder::new()
                .prefix("sb-lro-")
                .tempdir_in("/tmp")
                .expect("broker dir");
            std::fs::set_permissions(broker_dir.path(), std::fs::Permissions::from_mode(0o700))
                .expect("chmod broker dir");
            let broker_sock = broker_dir.path().join("tok.sock");
            let broker_listener =
                std::os::unix::net::UnixListener::bind(&broker_sock).expect("bind broker");
            std::fs::set_permissions(&broker_sock, std::fs::Permissions::from_mode(0o600))
                .expect("chmod broker sock");
            let broker_server = std::thread::spawn(move || {
                if let Ok((mut stream, _)) = broker_listener.accept() {
                    let _ = stream.write_all(b"LOOPBACK_RO_OK");
                }
            });

            let wt = tempfile::tempdir().expect("wt");
            let s = SandboxSpec {
                worktree: wt.path().to_path_buf(),
                policy: SandboxPolicy {
                    mode: SandboxMode::Strict,
                    readable: vec![broker_dir.path().to_path_buf()],
                    writable: vec![PathBuf::from("/tmp"), PathBuf::from("/private/tmp")],
                    deny_read: vec![],
                    deny_write: vec![broker_dir.path().to_path_buf()],
                    network: SandboxNetwork::LoopbackOnly {
                        unix_socket_dirs: vec![broker_dir.path().to_path_buf()],
                    },
                },
            };
            let connect_cmd = format!(
                "/usr/bin/perl -MIO::Socket::UNIX -e 'my $c=IO::Socket::UNIX->new(Type=>SOCK_STREAM,Peer=>shift) or die \"conn:$!\"; print <$c>;' '{}'",
                broker_sock.to_str().expect("utf8")
            );
            let ok = sh(&s, &connect_cmd).await;
            if host_rejected(&ok) {
                return;
            }
            assert!(
                ok.status.success(),
                "readonly loopback unix socket connect failed: stderr={}",
                String::from_utf8_lossy(&ok.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&ok.stdout), "LOOPBACK_RO_OK");
            let _ = broker_server.join();
            assert!(
                !sh(&s, &format!("touch '{}/evil'", broker_dir.path().display()))
                    .await
                    .status
                    .success(),
                "must not write inside readonly loopback unix socket dir"
            );
        }
    }
}
