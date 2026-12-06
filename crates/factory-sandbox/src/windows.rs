//! Strict Windows isolation using a capability-scoped AppContainer and a kill-on-close job.
use crate::backend::{RunFuture, require_absolute};
use factory_core::{
    SandboxBackend, SandboxError, SandboxMode, SandboxNetwork, SandboxPlatform, SandboxSpec,
    SandboxedCommand,
};

#[cfg(windows)]
mod filesystem;
#[cfg(windows)]
mod process;

#[cfg(windows)]
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
#[cfg(windows)]
use windows_sys::Win32::{
    Security::{
        CopySid, FreeSid, GetLengthSid,
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        PSID,
    },
    Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE},
    System::SystemInformation::GetSystemDirectoryW,
};

/// A Windows AppContainer with a fresh package SID per run.
#[derive(Debug, Clone, Copy)]
pub struct WindowsRestrictedBackend(());

impl WindowsRestrictedBackend {
    pub fn new() -> Result<Self, SandboxError> {
        #[cfg(windows)]
        {
            let _job = process::Job::new()?;
            Profile::new(false)?.delete()?;
            Ok(Self(()))
        }
        #[cfg(not(windows))]
        Err(SandboxError::Unavailable(
            "AppContainer and Job Object isolation require Windows".into(),
        ))
    }
}

impl SandboxBackend for WindowsRestrictedBackend {
    fn platform(&self) -> SandboxPlatform {
        SandboxPlatform::WindowsRestrictedJob
    }

    fn run<'a>(&'a self, spec: &'a SandboxSpec, command: SandboxedCommand) -> RunFuture<'a> {
        Box::pin(async move {
            match spec.policy.mode {
                SandboxMode::Strict => {}
                SandboxMode::Disabled => {
                    return Err(SandboxError::Policy(
                        "disabled sandbox policy must use DisabledBackend".into(),
                    ));
                }
            }
            require_absolute(spec)?;
            let outbound = match &spec.policy.network {
                SandboxNetwork::Denied => false,
                SandboxNetwork::AllowOutbound => true,
                SandboxNetwork::LoopbackOnly { .. } => {
                    return Err(SandboxError::Unavailable(
                        "loopback-only egress cannot be enforced with AppContainer".into(),
                    ));
                }
                SandboxNetwork::ProxyOnly(addr) => {
                    return Err(SandboxError::Unavailable(format!(
                        "proxy-only egress to {addr} cannot be enforced with AppContainer"
                    )));
                }
            };
            #[cfg(windows)]
            return run(spec, command, outbound).await;
            #[cfg(not(windows))]
            {
                let _ = (command, outbound);
                Err(SandboxError::Unavailable(
                    "AppContainer and Job Object isolation require Windows".into(),
                ))
            }
        })
    }
}

#[cfg(windows)]
const SID_WORDS: usize = 17; // SECURITY_MAX_SID_SIZE (68 bytes) with DWORD alignment.

#[cfg(windows)]
struct Profile {
    name: Option<Vec<u16>>,
    sid: [u32; SID_WORDS],
    outbound: bool,
}

#[cfg(windows)]
impl Profile {
    fn new(outbound: bool) -> Result<Self, SandboxError> {
        let name = wide(OsStr::new(&format!("factory-{}", uuid::Uuid::new_v4())))?;
        let mut allocated_sid = null_mut();
        // SAFETY: name is terminated, and the SID out parameter is writable.
        let hr = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut allocated_sid,
            )
        };
        if hr < 0 {
            return Err(unavailable(
                "create AppContainer profile",
                format_args!("HRESULT {hr:#010x}"),
            ));
        }
        let mut profile = Self {
            name: Some(name),
            sid: [0; SID_WORDS],
            outbound,
        };
        if allocated_sid.is_null() {
            return Err(unavailable(
                "create AppContainer profile",
                "no package SID returned",
            ));
        }
        // SAFETY: the allocated SID is valid until FreeSid. The local copy is DWORD-aligned.
        let copied = unsafe {
            let bytes = GetLengthSid(allocated_sid);
            let result = CopySid(
                size_of_val(&profile.sid) as u32,
                profile.sid.as_mut_ptr().cast(),
                allocated_sid,
            );
            FreeSid(allocated_sid);
            (result, bytes)
        };
        if copied.0 == 0 || copied.1 > size_of_val(&profile.sid) as u32 {
            return Err(unavailable(
                "copy AppContainer package SID",
                "invalid SID length or data",
            ));
        }
        Ok(profile)
    }

    fn sid(&self) -> PSID {
        self.sid.as_ptr().cast_mut().cast()
    }

    fn delete(&mut self) -> Result<(), SandboxError> {
        if let Some(name) = &self.name {
            // SAFETY: name is the terminated string used to create this profile.
            let hr = unsafe { DeleteAppContainerProfile(name.as_ptr()) };
            if hr < 0 {
                return Err(unavailable(
                    "delete AppContainer profile",
                    format_args!("HRESULT {hr:#010x}"),
                ));
            }
            self.name = None;
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for Profile {
    fn drop(&mut self) {
        if let Err(error) = self.delete() {
            tracing::error!(%error, "could not delete AppContainer profile");
        }
    }
}

#[cfg(windows)]
fn wide(value: &OsStr) -> Result<Vec<u16>, SandboxError> {
    let mut value: Vec<u16> = value.encode_wide().collect();
    if value.contains(&0) {
        return Err(SandboxError::Policy("NUL in Windows sandbox path".into()));
    }
    value.push(0);
    Ok(value)
}

#[cfg(windows)]
fn unavailable(action: &str, error: impl std::fmt::Display) -> SandboxError {
    SandboxError::Unavailable(format!("{action}: {error}"))
}

#[cfg(windows)]
fn system_directory() -> Result<PathBuf, SandboxError> {
    let mut path = vec![0; 32768];
    // SAFETY: path has the capacity passed to GetSystemDirectoryW.
    let len = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if len == 0 || len >= path.len() {
        return Err(unavailable(
            "locate Windows system directory",
            io::Error::last_os_error(),
        ));
    }
    Ok(PathBuf::from(OsString::from_wide(&path[..len])))
}

#[cfg(windows)]
fn resolve_program(command: &SandboxedCommand, system: &Path) -> Result<PathBuf, SandboxError> {
    let mut program = command.program.clone();
    if program.extension().is_none() {
        program.set_extension("exe");
    }
    if !program
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return Err(SandboxError::Policy(
            "Windows sandbox command must be a native .exe".into(),
        ));
    }

    if program.is_absolute() {
        return filesystem::existing(&program)?
            .filter(|p| p.is_file())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Windows sandbox executable {}", program.display()),
                )
                .into()
            });
    }
    if program.components().count() != 1 {
        return Err(SandboxError::Policy(
            "Windows sandbox executable must be absolute or a bare name".into(),
        ));
    }
    let paths = command
        .env
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"));
    let locations = paths
        .into_iter()
        .flat_map(|(_, value)| std::env::split_paths(value));
    for dir in locations
        .chain(std::iter::once(system.to_path_buf()))
        .filter(|p| p.is_absolute())
    {
        if let Some(file) = filesystem::existing(&dir.join(&program))?.filter(|p| p.is_file()) {
            return Ok(file);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("Windows sandbox executable {}", program.display()),
    )
    .into())
}

#[cfg(windows)]
fn acl_lock() -> Result<(PathBuf, File), SandboxError> {
    // The lock is outside the host temp directory, which can be a writable policy root.
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            unavailable(
                "lock Windows filesystem policy",
                "LOCALAPPDATA must identify a local directory",
            )
        })?;
    let path = local.join("factory-appcontainer.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)?;
    // File locks are released when the handle closes, including cancellation or broker exit.
    file.lock()?;
    Ok((path, file))
}

#[cfg(windows)]
struct AclScope {
    // Drop order matters: release the locks only after ACL and profile cleanup.
    access: filesystem::Access,
    _file_lock: File,
    _in_process: tokio::sync::MutexGuard<'static, ()>,
}

#[cfg(windows)]
async fn run(
    spec: &SandboxSpec,
    command: SandboxedCommand,
    outbound: bool,
) -> Result<std::process::Output, SandboxError> {
    if !command.cwd.is_absolute() {
        return Err(SandboxError::Policy(
            "Windows sandbox command cwd must be absolute".into(),
        ));
    }
    let _cwd = filesystem::existing(&command.cwd)?
        .filter(|p| p.is_dir())
        .ok_or_else(|| {
            SandboxError::Policy("Windows sandbox command cwd must be an existing directory".into())
        })?;
    let system = system_directory()?;
    let program = resolve_program(&command, &system)?;
    let canonical_system = system.canonicalize()?;

    // A run's ACL mutations and rollback must not interleave with another run in this process.
    static ACL_SCOPE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let scope = ACL_SCOPE.lock().await;
    let spec = spec.clone();
    let image = program.clone();
    let mut scope = tokio::task::spawn_blocking(move || {
        let (lock_path, file_lock) = acl_lock()?;
        let access = filesystem::Access::prepare(
            Profile::new(outbound)?,
            &spec,
            &image,
            &canonical_system,
            &lock_path,
        )?;
        Ok::<_, SandboxError>(AclScope {
            access,
            _file_lock: file_lock,
            _in_process: scope,
        })
    })
    .await
    .map_err(io::Error::other)??;

    let result = process::run(&scope.access, &program, command).await;
    // Keep the lock until rollback and profile deletion have finished, including on cancellation.
    tokio::task::spawn_blocking(move || {
        let restore = scope.access.restore();
        let delete = scope.access.profile.delete();
        drop(scope);
        restore.and(delete)
    })
    .await
    .map_err(io::Error::other)??;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::SandboxPolicy;
    use std::{collections::BTreeMap, path::Path, time::Duration};

    fn spec(worktree: &Path) -> SandboxSpec {
        SandboxSpec {
            worktree: worktree.to_path_buf(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![],
                deny_read: vec![],
                deny_write: vec![],
                network: SandboxNetwork::Denied,
            },
        }
    }

    fn cmd(worktree: &Path, args: &[&str]) -> SandboxedCommand {
        SandboxedCommand {
            program: "cmd.exe".into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
            cwd: worktree.to_path_buf(),
            env: BTreeMap::new(),
            stdin: None,
            timeout: Duration::from_secs(10),
        }
    }

    #[tokio::test]
    async fn rejects_disabled_policy() {
        let worktree = tempfile::tempdir().expect("worktree");
        let mut spec = spec(worktree.path());
        spec.policy.mode = SandboxMode::Disabled;
        let result = WindowsRestrictedBackend(())
            .run(&spec, cmd(worktree.path(), &[]))
            .await;
        assert!(matches!(result, Err(SandboxError::Policy(_))));
    }

    #[tokio::test]
    async fn rejects_relative_paths() {
        let worktree = tempfile::tempdir().expect("worktree");
        let mut spec = spec(worktree.path());
        spec.policy.deny_read.push("relative".into());
        let result = WindowsRestrictedBackend(())
            .run(&spec, cmd(worktree.path(), &[]))
            .await;
        assert!(matches!(result, Err(SandboxError::Policy(_))));
    }

    #[tokio::test]
    async fn refuses_unsupported_network_scopes() {
        let worktree = tempfile::tempdir().expect("worktree");
        let mut spec = spec(worktree.path());
        for network in [
            SandboxNetwork::loopback_only(),
            SandboxNetwork::ProxyOnly("127.0.0.1:9".parse().expect("proxy")),
        ] {
            spec.policy.network = network;
            let result = WindowsRestrictedBackend(())
                .run(&spec, cmd(worktree.path(), &[]))
                .await;
            assert!(matches!(result, Err(SandboxError::Unavailable(_))));
        }
    }

    #[cfg(windows)]
    mod live {
        use super::*;
        use std::{
            fs,
            io::{Read, Write},
            net::{SocketAddr, TcpListener, TcpStream},
            os::windows::io::AsRawHandle,
            process::Command,
        };
        use windows_sys::Win32::{
            Foundation::WAIT_OBJECT_0,
            Storage::FileSystem::SYNCHRONIZE,
            System::Threading::{OpenProcess, WaitForSingleObject},
        };

        const FIXTURE_TEST: &str = "windows::tests::live::child_fixture";
        const FIXTURE_MODE: &str = "FACTORY_WINDOWS_FIXTURE_MODE";

        fn spawn_descendant() -> std::os::windows::io::OwnedHandle {
            use windows_sys::Win32::System::Threading::{
                CREATE_NO_WINDOW, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
            };
            let exe = std::env::current_exe().expect("test executable");
            let name = wide(exe.as_os_str()).expect("wide executable");
            let line = format!(
                "\"{}\" --exact windows::tests::live::descendant_fixture --ignored",
                exe.display()
            );
            let mut line = wide(OsStr::new(&line)).expect("command line");
            let mut startup = STARTUPINFOW::default();
            startup.cb = std::mem::size_of_val(&startup) as u32;
            let mut info = PROCESS_INFORMATION::default();
            // SAFETY: buffers are valid and passed in their respective lengths.
            assert_ne!(
                unsafe {
                    CreateProcessW(
                        name.as_ptr(),
                        line.as_mut_ptr(),
                        null(),
                        null(),
                        0,
                        CREATE_NO_WINDOW,
                        null(),
                        null(),
                        &startup,
                        &mut info,
                    )
                },
                0,
                "spawn descendant: {}",
                io::Error::last_os_error()
            );
            drop(process::owned(info.hThread).expect("thread"));
            process::owned(info.hProcess).expect("process")
        }

        #[test]
        #[ignore = "spawned by child_fixture"]
        fn descendant_fixture() {
            fs::write("pid", std::process::id().to_string()).expect("write pid");
            std::thread::sleep(Duration::from_secs(30));
        }

        fn fixture_command(worktree: &Path, mode: &str) -> SandboxedCommand {
            let mut command = cmd(worktree, &["--exact", FIXTURE_TEST, "--nocapture"]);
            command.program = std::env::current_exe().expect("test executable");
            command.env = crate::sanitized_host_env();
            command.env.insert(FIXTURE_MODE.into(), mode.into());
            command
        }

        #[test]
        fn child_fixture() {
            let Ok(mode) = std::env::var(FIXTURE_MODE) else {
                return;
            };
            match mode.as_str() {
                "files" => {
                    fs::write("inside", "first").expect("create inside worktree");
                    fs::OpenOptions::new()
                        .append(true)
                        .open("inside")
                        .expect("reopen new file")
                        .write_all(b" second")
                        .expect("append");
                    fs::rename("inside", "renamed").expect("rename newly created file");
                    fs::rename("renamed", "inside").expect("rename file back");
                    fs::write("existing", "overwritten").expect("modify existing worktree file");
                    fs::write(r"..\writable\allowed", "write allowed")
                        .expect("write to explicit writable");
                    assert!(fs::write(r"..\outside", "must be denied").is_err());
                    assert_eq!(
                        fs::read_to_string(r"..\readable\visible").expect("read exception"),
                        "allowed"
                    );
                    assert!(fs::write(r"..\readable\visible", "must be denied").is_err());
                    assert!(fs::read(r"..\readable\secret").is_err());
                    assert_eq!(
                        fs::read_to_string("locked").expect("read protected file"),
                        "keep"
                    );
                    assert!(fs::OpenOptions::new().write(true).open("locked").is_err());
                    assert!(fs::write("locked", "must be denied").is_err());
                    assert!(fs::remove_file("locked").is_err());
                }
                "network" => {
                    let address: SocketAddr = std::env::var("FACTORY_TEST_PEER")
                        .expect("peer address")
                        .parse()
                        .expect("socket address");
                    assert!(TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_err());
                }
                "io" => {
                    let mut stdin = Vec::new();
                    std::io::stdin()
                        .read_to_end(&mut stdin)
                        .expect("read stdin");
                    assert_eq!(stdin, b"explicit input");
                    assert!(std::env::var_os("PATH").is_none());
                    let oversized = vec![b'a'; crate::DEFAULT_MAX_OUTPUT_BYTES + 16384];
                    std::io::stdout().write_all(&oversized).expect("stdout");
                    std::io::stderr().write_all(&oversized).expect("stderr");
                }
                "tree" | "normal exit" => {
                    let child = spawn_descendant();
                    if mode == "tree" {
                        unsafe { WaitForSingleObject(child.as_raw_handle(), 30_000) };
                    } else {
                        while !Path::new("release").exists() {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
                _ => panic!("unknown fixture mode {mode}"),
            }
        }

        fn acl(path: &Path) -> String {
            let out = Command::new(
                system_directory()
                    .expect("system directory")
                    .join("icacls.exe"),
            )
            .arg(path)
            .output()
            .expect("query ACL");
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        #[tokio::test]
        async fn enforces_filesystem_policy() {
            let root = tempfile::tempdir().expect("root");
            let worktree = root.path().join("worktree");
            let readable = root.path().join("readable");
            let writable = root.path().join("writable");
            for dir in [&worktree, &readable, &writable] {
                fs::create_dir(dir).expect("test directory");
            }
            let secret = readable.join("secret");
            fs::write(&secret, "host secret").expect("secret");
            fs::write(readable.join("visible"), "allowed").expect("readable file");
            let locked = worktree.join("locked");
            fs::write(&locked, "keep").expect("protected file");
            fs::write(worktree.join("existing"), "original").expect("existing file");
            let original_acl = acl(&locked);
            let mut spec = spec(&worktree);
            spec.policy.readable.push(readable);
            spec.policy.writable.push(writable.clone());
            spec.policy.deny_read.push(secret);
            spec.policy.deny_write.push(locked.clone());

            let backend = WindowsRestrictedBackend::new().expect("native Windows backend");
            let output = backend
                .run(&spec, fixture_command(&worktree, "files"))
                .await
                .expect("run isolated test executable");
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                fs::read_to_string(worktree.join("inside")).expect("inside"),
                "first second"
            );
            assert_eq!(
                fs::read_to_string(writable.join("allowed")).expect("writable"),
                "write allowed"
            );
            assert_eq!(fs::read_to_string(&locked).expect("locked"), "keep");
            assert!(!root.path().join("outside").exists());
            assert_eq!(acl(&locked), original_acl);
            assert!(!acl(&worktree.join("inside")).contains("S-1-15-2-"));
        }

        #[tokio::test]
        async fn denied_network_cannot_reach_host_loopback_listener() {
            let listener = TcpListener::bind("127.0.0.1:0").expect("host listener");
            let address = listener.local_addr().expect("listen address");
            let worktree = tempfile::tempdir().expect("worktree");
            let mut command = fixture_command(worktree.path(), "network");
            command
                .env
                .insert("FACTORY_TEST_PEER".into(), address.to_string());
            let backend = WindowsRestrictedBackend::new().expect("native Windows backend");
            let out = backend
                .run(&spec(worktree.path()), command)
                .await
                .expect("run isolated network probe");
            assert!(out.status.success(), "{out:?}");
        }

        #[tokio::test]
        async fn redirects_stdio_and_drains_past_both_capture_limits() {
            let worktree = tempfile::tempdir().expect("worktree");
            let backend = WindowsRestrictedBackend::new().expect("native Windows backend");
            let mut command = fixture_command(worktree.path(), "io");
            command.env.remove("PATH");
            command.env.remove("Path");
            command.stdin = Some(b"explicit input".to_vec());
            let out = backend
                .run(&spec(worktree.path()), command)
                .await
                .expect("run isolated I/O");
            assert!(out.status.success(), "exit status {}", out.status);
            assert_eq!(out.stdout.len(), crate::DEFAULT_MAX_OUTPUT_BYTES);
            assert_eq!(out.stderr.len(), crate::DEFAULT_MAX_OUTPUT_BYTES);
        }

        async fn descendant(worktree: &Path) -> std::os::windows::io::OwnedHandle {
            let pid_file = worktree.join("pid");
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(pid) = fs::read_to_string(&pid_file)
                        .ok()
                        .and_then(|s| s.parse().ok())
                    {
                        // SAFETY: PID was produced by our fixture; SYNCHRONIZE permits waiting only.
                        return process::owned(unsafe { OpenProcess(SYNCHRONIZE, 0, pid) })
                            .expect("open live descendant");
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("descendant recorded PID")
        }

        fn assert_reaped(process: &std::os::windows::io::OwnedHandle) {
            // SAFETY: the fixture process handle remains valid and waits at most five seconds.
            assert_eq!(
                unsafe { WaitForSingleObject(process.as_raw_handle(), 5000) },
                WAIT_OBJECT_0
            );
        }

        #[tokio::test]
        async fn timeout_reaps_process_tree() {
            let worktree = tempfile::tempdir().expect("worktree");
            let spec = spec(worktree.path());
            let backend = WindowsRestrictedBackend::new().expect("native Windows backend");
            let mut command = fixture_command(worktree.path(), "tree");
            command.timeout = Duration::from_secs(2);
            let (result, process) =
                tokio::join!(backend.run(&spec, command), descendant(worktree.path()));
            assert!(matches!(result, Err(SandboxError::Timeout)), "{result:?}");
            assert_reaped(&process);
        }

        #[tokio::test]
        async fn cancellation_reaps_process_tree() {
            let worktree = tempfile::tempdir().expect("worktree");
            let spec = spec(worktree.path());
            let backend = WindowsRestrictedBackend::new().expect("native Windows backend");
            let process = tokio::select! {
                result = backend.run(&spec, fixture_command(worktree.path(), "tree")) => panic!("exited early: {result:?}"),
                process = descendant(worktree.path()) => process,
            };
            assert_reaped(&process);
        }

        #[tokio::test]
        async fn normal_exit_reaps_background_descendant() {
            let worktree = tempfile::tempdir().expect("worktree");
            let spec = spec(worktree.path());
            let backend = WindowsRestrictedBackend::new().expect("native Windows backend");
            let command = fixture_command(worktree.path(), "normal exit");
            let (result, process) = tokio::join!(backend.run(&spec, command), async {
                let process = descendant(worktree.path()).await;
                fs::write(worktree.path().join("release"), []).expect("signal leader");
                process
            });
            let result = result.expect("normal exit");
            assert!(result.status.success(), "{result:?}");
            assert_reaped(&process);
        }
    }
}
