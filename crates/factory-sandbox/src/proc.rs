//! Process-group spawning with bounded output and full-group reaping.
use factory_core::SandboxError;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// Default capture bound for each of stdout and stderr.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
const TERM_GRACE: Duration = Duration::from_millis(500);
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Kills the whole process group on drop: covers timeouts, cancellation (future dropped) and
/// grandchildren left behind after the leader exits. While the leader is still alive (`live`),
/// cleanup also walks its descendant tree so children that escaped the group via `setsid()` die.
#[cfg(unix)]
struct GroupGuard {
    pid: Option<u32>,
    live: bool,
}

#[cfg(unix)]
impl GroupGuard {
    /// Signal the group plus every pid in `tree`.
    fn signal(&self, sig: i32, tree: &[i32]) {
        if let Some(pgid) = self
            .pid
            .and_then(|p| i32::try_from(p).ok())
            .filter(|p| *p > 1)
        {
            // SAFETY: kill(2) has no memory-safety preconditions; a negative pid targets the
            // process group created for this child via setpgid(0, 0).
            unsafe {
                libc::kill(-pgid, sig);
            }
            for pid in tree.iter().filter(|p| **p > 1) {
                // SAFETY: as above; these pids were snapshotted as descendants of our child.
                unsafe {
                    libc::kill(*pid, sig);
                }
            }
        }
    }

    /// Descendants of the leader, snapshotted while it is still alive.
    fn tree(&self) -> Vec<i32> {
        match self.pid {
            Some(pid) if self.live => descendants(pid),
            _ => Vec::new(),
        }
    }
}

#[cfg(unix)]
impl Drop for GroupGuard {
    fn drop(&mut self) {
        self.signal(libc::SIGKILL, &self.tree());
    }
}

/// All transitive children of `root` from one `ps` snapshot. Empty when `ps` is unavailable.
// ponytail: pids are signalled after the snapshot, so a pid recycled within the TERM grace could
// be hit; a pidfd/cgroup-based reaper would close that window.
#[cfg(unix)]
fn descendants(root: u32) -> Vec<i32> {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let pairs: Vec<(i32, i32)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace().map(str::parse::<i32>);
            Some((it.next()?.ok()?, it.next()?.ok()?))
        })
        .collect();
    let Ok(root) = i32::try_from(root) else {
        return Vec::new();
    };
    let mut found = vec![root];
    let mut i = 0;
    while let Some(&parent) = found.get(i) {
        for (pid, _) in pairs.iter().filter(|(_, pp)| *pp == parent) {
            if !found.contains(pid) {
                found.push(*pid);
            }
        }
        i += 1;
    }
    found.remove(0);
    found
}

pub(crate) async fn read_bounded(mut r: impl AsyncRead + Unpin, max: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    // Keep draining past the cap so the child never blocks on a full pipe.
    while let Ok(n @ 1..) = r.read(&mut buf).await {
        let take = n.min(max.saturating_sub(out.len()));
        out.extend_from_slice(&buf[..take]);
    }
    out
}

/// Run `program` in its own process group with an explicit environment.
///
/// On timeout the group gets SIGTERM, then SIGKILL after a short grace. After a normal exit any
/// remaining group members are SIGKILLed. Each output stream is truncated to `max_output_bytes`.
pub async fn run_process_group(
    program: impl AsRef<OsStr>,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    cwd: &Path,
    env: &BTreeMap<String, String>,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_output_bytes: usize,
) -> Result<Output, SandboxError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd.spawn()?;
    #[cfg(unix)]
    let mut guard = GroupGuard {
        pid: child.id(),
        live: true,
    };

    if let (Some(mut pipe), Some(bytes)) = (child.stdin.take(), stdin) {
        tokio::spawn(async move {
            // A child that exits without reading stdin yields EPIPE; that is not our error.
            let _ = pipe.write_all(&bytes).await;
            // Dropping the pipe closes it so the child sees EOF.
        });
    }
    let out = child
        .stdout
        .take()
        .map(|p| tokio::spawn(read_bounded(p, max_output_bytes)));
    let err = child
        .stderr
        .take()
        .map(|p| tokio::spawn(read_bounded(p, max_output_bytes)));

    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => status?,
        Err(_) => {
            // Snapshot before signalling: once the leader dies, setsid() children reparent to init.
            #[cfg(unix)]
            let tree = guard.tree();
            #[cfg(unix)]
            guard.signal(libc::SIGTERM, &tree);
            if tokio::time::timeout(TERM_GRACE, child.wait())
                .await
                .is_err()
            {
                // kill_on_drop covers non-unix.
                let _ = child.start_kill();
            }
            #[cfg(unix)]
            guard.signal(libc::SIGKILL, &tree);
            #[cfg(unix)]
            {
                guard.live = false;
            }
            for task in out.iter().chain(err.iter()) {
                task.abort();
            }
            #[cfg(unix)]
            drop(guard);
            let _ = child.wait().await;
            return Err(SandboxError::Timeout);
        }
    };
    // ponytail: SIGKILL right after reaping the leader; a recycled pgid in that microsecond window
    // is theoretically possible. Upgrade to waitid(WNOWAIT) if it ever matters.
    #[cfg(unix)]
    {
        guard.live = false;
    }
    #[cfg(unix)]
    drop(guard);

    async fn collect(task: Option<tokio::task::JoinHandle<Vec<u8>>>) -> Vec<u8> {
        let Some(task) = task else { return Vec::new() };
        let abort = task.abort_handle();
        match tokio::time::timeout(DRAIN_GRACE, task).await {
            Ok(Ok(bytes)) => bytes,
            _ => {
                // A process that escaped the group (setsid) still holds the pipe.
                abort.abort();
                Vec::new()
            }
        }
    }
    Ok(Output {
        status,
        stdout: collect(out).await,
        stderr: collect(err).await,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

    fn env() -> BTreeMap<String, String> {
        BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())])
    }

    #[tokio::test]
    async fn captures_output_and_stdin_eof() {
        let out = run_process_group(
            "/bin/sh",
            ["-c", "cat; echo err >&2"],
            Path::new("/"),
            &env(),
            Some(b"hello".to_vec()),
            Duration::from_secs(10),
            1024,
        )
        .await
        .expect("run");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hello");
        assert_eq!(out.stderr, b"err\n");
    }

    #[tokio::test]
    async fn env_is_explicit() {
        let out = run_process_group(
            "/bin/sh",
            ["-c", "echo \"${HOME:-unset}\""],
            Path::new("/"),
            &env(),
            None,
            Duration::from_secs(10),
            1024,
        )
        .await
        .expect("run");
        assert_eq!(out.stdout, b"unset\n");
    }

    #[tokio::test]
    async fn bounds_output() {
        let out = run_process_group(
            "/bin/sh",
            ["-c", "yes | head -c 1000000"],
            Path::new("/"),
            &env(),
            None,
            Duration::from_secs(10),
            100,
        )
        .await
        .expect("run");
        assert_eq!(out.stdout.len(), 100);
    }

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only probes for existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[tokio::test]
    async fn timeout_reaps_grandchildren() {
        let dir = tempfile::tempdir().expect("tmp");
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let start = Instant::now();
        let res = run_process_group(
            "/bin/sh",
            ["-c", &script],
            Path::new("/"),
            &env(),
            None,
            Duration::from_millis(300),
            1024,
        )
        .await;
        assert!(matches!(res, Err(SandboxError::Timeout)));
        assert!(start.elapsed() < Duration::from_secs(5));
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .expect("pid")
            .trim()
            .parse()
            .expect("int");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!alive(pid), "grandchild {pid} survived");
    }

    async fn read_pid(path: &Path) -> i32 {
        for _ in 0..100 {
            if let Some(pid) = std::fs::read_to_string(path)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("pid file never written");
    }

    async fn wait_dead(pid: i32) -> bool {
        for _ in 0..50 {
            if !alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    /// Use a snapshot of the fixture's actual PIDs when the host refuses to launch ps.
    fn setsid_script(pidfile: &Path, env: &mut BTreeMap<String, String>) -> Option<String> {
        crate::find_on_path("perl")?;
        const SNAPSHOT: &str = "FACTORY_TEST_PS_SNAPSHOT";
        if let Ok(snapshot) = std::env::var(SNAPSHOT) {
            env.insert(SNAPSHOT.into(), snapshot);
        } else if cfg!(target_os = "macos")
            && std::process::Command::new("/bin/ps")
                .args(["-p", &std::process::id().to_string(), "-o", "pid=,ppid="])
                .output()
                .is_err_and(|e| e.raw_os_error() == Some(libc::EPERM))
        {
            use std::os::unix::fs::PermissionsExt;

            let dir = pidfile.parent().expect("fixture directory");
            let ps = dir.join("ps");
            let snapshot = dir.join("processes");
            std::fs::write(
                &ps,
                "#!/bin/sh\nexec /bin/cat \"$FACTORY_TEST_PS_SNAPSHOT\"\n",
            )
            .expect("ps fixture");
            std::fs::set_permissions(&ps, std::fs::Permissions::from_mode(0o700))
                .expect("ps fixture permissions");
            let host_path = std::env::var_os("PATH").expect("PATH");
            let path = std::env::join_paths(
                std::iter::once(dir.to_owned()).chain(std::env::split_paths(&host_path)),
            )
            .expect("fixture PATH");
            let thread = std::thread::current();
            let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", thread.name().expect("test name")])
                .env("PATH", path)
                .env(SNAPSHOT, &snapshot)
                .output()
                .expect("run with fixture ps");
            assert!(
                out.status.success() && snapshot.is_file(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return None;
        }

        Some(format!(
            r#"perl -MPOSIX -e '
                setsid();
                if (my $path = $ENV{{{SNAPSHOT}}}) {{
                    open(my $ps, ">", $path) or die $!;
                    print $ps "$$ ", getppid(), "\n";
                    close($ps) or die $!;
                }}
                open(F, ">{}"); print F $$; close(F); exec("sleep", "30")
            ' & wait"#,
            pidfile.display()
        ))
    }

    #[tokio::test]
    async fn timeout_reaps_setsid_descendants() {
        let dir = tempfile::tempdir().expect("tmp");
        let pidfile = dir.path().join("pid");
        let mut env = env();
        let Some(script) = setsid_script(&pidfile, &mut env) else {
            return;
        };
        let run = run_process_group(
            "/bin/sh",
            ["-c", script.as_str()],
            Path::new("/"),
            &env,
            None,
            Duration::from_secs(1),
            1024,
        );
        let (res, pid) = tokio::join!(run, read_pid(&pidfile));
        assert!(matches!(res, Err(SandboxError::Timeout)));
        assert!(
            wait_dead(pid).await,
            "setsid descendant {pid} survived timeout"
        );
    }

    #[tokio::test]
    async fn cancel_reaps_setsid_descendants() {
        let dir = tempfile::tempdir().expect("tmp");
        let pidfile = dir.path().join("pid");
        let mut env = env();
        let Some(script) = setsid_script(&pidfile, &mut env) else {
            return;
        };
        let run = run_process_group(
            "/bin/sh",
            ["-c", script.as_str()],
            Path::new("/"),
            &env,
            None,
            Duration::from_secs(60),
            1024,
        );
        let pid = tokio::select! {
            _ = run => panic!("should still be running"),
            pid = read_pid(&pidfile) => pid,
        };
        // `run` was dropped by select!: the guard must reap the escaped child.
        assert!(
            wait_dead(pid).await,
            "setsid descendant {pid} survived cancel"
        );
    }

    #[tokio::test]
    async fn normal_exit_reaps_background_stragglers() {
        let dir = tempfile::tempdir().expect("tmp");
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 30 & echo $! > {}", pidfile.display());
        let start = Instant::now();
        let out = run_process_group(
            "/bin/sh",
            ["-c", &script],
            Path::new("/"),
            &env(),
            None,
            Duration::from_secs(20),
            1024,
        )
        .await
        .expect("run");
        assert!(out.status.success());
        assert!(start.elapsed() < Duration::from_secs(5));
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .expect("pid")
            .trim()
            .parse()
            .expect("int");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!alive(pid), "straggler {pid} survived");
    }
}
