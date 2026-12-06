use crate::{Result, VerifyError};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

pub(crate) fn command(dir: &Path, program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(dir).stdin(Stdio::null());
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

pub(crate) fn checked(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(VerifyError::Command {
            program: cmd.get_program().to_string_lossy().into_owned(),
            code: out.status.code(),
        });
    }
    Ok(out.stdout)
}

pub(crate) fn text(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| VerifyError::Invalid("non-UTF-8 command output".into()))
}

pub(crate) fn clean_env() -> BTreeMap<String, String> {
    [
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "PATHEXT",
    ]
    .into_iter()
    .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_owned(), v)))
    .collect()
}

pub(crate) fn available(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| {
            d.join(program).is_file()
                || (cfg!(windows)
                    && ["exe", "cmd", "bat"]
                        .iter()
                        .any(|ext| d.join(program).with_extension(ext).is_file()))
        })
    })
}

async fn tail(mut pipe: impl AsyncRead + Unpin, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut result = std::collections::VecDeque::new();
    let mut buf = [0; 8192];
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            return Ok(result.into());
        }
        result.extend(&buf[..n]);
        result.drain(..result.len().saturating_sub(limit));
    }
}

struct Group(u32);
impl Drop for Group {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            unsafe extern "C" {
                fn kill(pid: i32, sig: i32) -> i32;
            }
            // Child is the leader of a private group. Kill descendants on cancellation too.
            if let Ok(pid) = i32::try_from(self.0) {
                unsafe {
                    if kill(-pid, 15) == 0 {
                        std::thread::sleep(Duration::from_millis(50));
                        kill(-pid, 9);
                    }
                }
            }
        }
        #[cfg(windows)]
        {
            let _ = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &self.0.to_string()])
                .output();
        }
    }
}

pub(crate) async fn run(
    cmd: &mut tokio::process::Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    limit: usize,
) -> Result<std::process::Output> {
    cmd.kill_on_drop(true)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn()?;
    let _group = child.id().map(Group);
    let writer = child.stdin.take();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| VerifyError::Invalid("missing stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| VerifyError::Invalid("missing stderr".into()))?;
    let write = async move {
        if let (Some(mut w), Some(input)) = (writer, stdin) {
            w.write_all(input).await?;
        }
        Ok::<_, std::io::Error>(())
    };
    let (_, stdout, stderr, status) = tokio::time::timeout(timeout, async {
        tokio::try_join!(
            write,
            tail(stdout, limit),
            tail(stderr, limit),
            child.wait()
        )
    })
    .await
    .map_err(|_| VerifyError::Timeout)??;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

pub(crate) fn arg(path: &Path) -> Result<&str> {
    path.as_os_str().to_str().ok_or_else(|| {
        VerifyError::Invalid(format!(
            "unsupported non-UTF-8 path: {:?}",
            OsStr::new(path)
        ))
    })
}
