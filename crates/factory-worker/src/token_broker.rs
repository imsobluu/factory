//! Local `0o600` Unix-domain-socket token broker for Coordinator-managed Codex OAuth turns.
//!
//! Matches T3 Code Nightly's `__managed-chatgpt-token` / `openai_token_sharing` pattern:
//! the short-lived OAuth access token never touches disk and is handed out over a per-turn
//! `0o600` Unix socket gated by a 256-bit random nonce.

use crate::{Result, WorkerError};
use std::{
    fmt,
    path::{Path, PathBuf},
};

#[cfg(unix)]
use std::{
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    sync::Arc,
    time::Duration,
};

#[cfg(unix)]
const MAX_SOCKET_PATH_BYTES: usize = 100;
#[cfg(unix)]
const MAX_REQUEST_LINE_BYTES: usize = 1024;
#[cfg(unix)]
const MAX_RESPONSE_LINE_BYTES: usize = 64 * 1024;
#[cfg(unix)]
const IO_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const MAX_CONCURRENT_CONNECTIONS: usize = 16;

#[cfg(unix)]
#[derive(serde::Deserialize)]
struct BrokerTokenRequest {
    nonce: String,
}

#[cfg(unix)]
#[derive(serde::Serialize)]
struct BrokerTokenResponse<'a> {
    token: &'a str,
}

/// Guard owning a per-turn `0o600` Unix socket token broker and its `0o700` temp directory.
///
/// Dropping the guard signals cancellation, aborts the accept loop, and removes the socket
/// and temporary directory.
pub struct ManagedTokenBrokerGuard {
    #[cfg(unix)]
    socket_dir_path: PathBuf,
    #[cfg(unix)]
    socket_path: PathBuf,
    #[cfg(unix)]
    nonce: String,
    #[cfg(unix)]
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    #[cfg(unix)]
    task: Option<tokio::task::JoinHandle<()>>,
    #[cfg(unix)]
    _dir: tempfile::TempDir,
    #[cfg(not(unix))]
    _unsupported: PathBuf,
}

impl fmt::Debug for ManagedTokenBrokerGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(unix)]
        {
            f.debug_struct("ManagedTokenBrokerGuard")
                .field("socket_path", &self.socket_path)
                .field("nonce", &"[REDACTED]")
                .finish()
        }
        #[cfg(not(unix))]
        {
            f.debug_struct("ManagedTokenBrokerGuard").finish()
        }
    }
}

impl ManagedTokenBrokerGuard {
    /// Start a per-turn Unix-socket token broker serving `access_token` only to callers that
    /// present the generated 256-bit nonce.
    #[cfg(unix)]
    pub fn start(access_token: impl Into<String>) -> Result<Self> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let access_token = access_token.into();
        if access_token.is_empty() || access_token.chars().any(|c| c.is_control()) {
            return Err(WorkerError::Invalid(
                "managed access token must be non-empty and free of control characters".into(),
            ));
        }

        let response_line = format!(
            "{}\n",
            serde_json::to_string(&BrokerTokenResponse {
                token: &access_token,
            })?
        );
        if response_line.len() > MAX_RESPONSE_LINE_BYTES {
            return Err(WorkerError::Invalid(
                "managed access token exceeds broker response size limit".into(),
            ));
        }

        let (dir, socket_dir_path) = create_broker_dir()?;
        let socket_path = socket_dir_path.join("s");
        if socket_path.as_os_str().as_bytes().len() > MAX_SOCKET_PATH_BYTES {
            return Err(WorkerError::Invalid(
                "token broker Unix socket path exceeds 100-byte limit".into(),
            ));
        }

        let listener = tokio::net::UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;

        let nonce = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let expected_nonce = Arc::new(nonce.clone());
        let response_bytes = Arc::new(response_line.into_bytes());
        let permits = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            break;
                        };
                        let Ok(permit) = permits.clone().try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let expected_nonce = expected_nonce.clone();
                        let response_bytes = response_bytes.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            let (read_half, mut write_half) = stream.into_split();
                            let mut reader = BufReader::new(
                                read_half.take((MAX_REQUEST_LINE_BYTES + 1) as u64),
                            );
                            let mut line = Vec::new();
                            let read_res = tokio::time::timeout(
                                IO_TIMEOUT,
                                reader.read_until(b'\n', &mut line),
                            )
                            .await;
                            let Ok(Ok(n)) = read_res else {
                                return;
                            };
                            if n == 0
                                || line.len() > MAX_REQUEST_LINE_BYTES
                                || !line.ends_with(b"\n")
                            {
                                return;
                            }
                            let Ok(req) = serde_json::from_slice::<BrokerTokenRequest>(&line) else {
                                return;
                            };
                            if !factory_proxy::constant_time_eq(
                                req.nonce.as_bytes(),
                                expected_nonce.as_bytes(),
                            ) {
                                return;
                            }
                            let _ = tokio::time::timeout(IO_TIMEOUT, async {
                                write_half.write_all(&response_bytes).await?;
                                write_half.flush().await?;
                                write_half.shutdown().await
                            })
                            .await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            socket_dir_path,
            socket_path,
            nonce,
            shutdown_tx: Some(shutdown_tx),
            task: Some(task),
            _dir: dir,
        })
    }

    #[cfg(not(unix))]
    pub fn start(_access_token: impl Into<String>) -> Result<Self> {
        Err(WorkerError::Invalid(
            "managed Codex token broker requires Unix domain sockets".into(),
        ))
    }

    /// Full path to the `0o600` Unix socket (`<dir>/s`).
    pub fn socket_path(&self) -> &Path {
        #[cfg(unix)]
        {
            &self.socket_path
        }
        #[cfg(not(unix))]
        {
            &self._unsupported
        }
    }

    /// Private `0o700` directory containing the Unix socket.
    pub fn socket_dir(&self) -> &Path {
        #[cfg(unix)]
        {
            &self.socket_dir_path
        }
        #[cfg(not(unix))]
        {
            &self._unsupported
        }
    }

    /// Per-turn 256-bit authentication nonce required by the broker.
    pub fn nonce(&self) -> &str {
        #[cfg(unix)]
        {
            &self.nonce
        }
        #[cfg(not(unix))]
        {
            ""
        }
    }
}

#[cfg(unix)]
impl Drop for ManagedTokenBrokerGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(unix)]
fn create_broker_dir() -> Result<(tempfile::TempDir, PathBuf)> {
    let candidates = [PathBuf::from("/tmp"), std::env::temp_dir()];
    let mut last_err: Option<WorkerError> = None;

    for parent in candidates {
        let dir = match tempfile::Builder::new().prefix("ftok-").tempdir_in(&parent) {
            Ok(dir) => dir,
            Err(err) => {
                last_err = Some(err.into());
                continue;
            }
        };
        if let Err(err) =
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
        {
            last_err = Some(err.into());
            continue;
        }
        let chosen = match dir.path().canonicalize() {
            Ok(real) if real.join("s").as_os_str().as_bytes().len() <= MAX_SOCKET_PATH_BYTES => {
                Some(real)
            }
            _ if dir.path().join("s").as_os_str().as_bytes().len() <= MAX_SOCKET_PATH_BYTES => {
                Some(dir.path().to_path_buf())
            }
            _ => None,
        };
        if let Some(dir_path) = chosen {
            return Ok((dir, dir_path));
        }
        last_err = Some(WorkerError::Invalid(format!(
            "token broker socket path in {} exceeds {MAX_SOCKET_PATH_BYTES}-byte limit",
            parent.display()
        )));
    }

    Err(last_err.unwrap_or_else(|| {
        WorkerError::Invalid("failed to create private token broker directory".into())
    }))
}

/// Build the Codex `-c` override arguments enabling the `openai_token_sharing` auth provider
/// backed by `factory __broker-token <socket_path> <nonce>`.
pub fn codex_managed_cli_args(
    exe_path: &Path,
    socket_path: &Path,
    nonce: &str,
) -> Result<Vec<String>> {
    let exe = exe_path
        .to_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| WorkerError::Invalid("non-UTF-8 or empty factory executable path".into()))?;
    let socket = socket_path
        .to_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| WorkerError::Invalid("non-UTF-8 or empty broker socket path".into()))?;
    if nonce.is_empty() || nonce.chars().any(|c| c.is_control()) {
        return Err(WorkerError::Invalid(
            "broker nonce must be non-empty and free of control characters".into(),
        ));
    }

    let exe_q = serde_json::to_string(exe)?;
    let subcmd_q = serde_json::to_string("__broker-token")?;
    let socket_q = serde_json::to_string(socket)?;
    let nonce_q = serde_json::to_string(nonce)?;

    let provider_table = format!(
        "model_providers.openai_token_sharing={{name=\"OpenAI Token Sharing\",base_url=\"https://api.openai.com/v1\",model_catalog_url=\"https://api.openai.com/v1/models\",wire_api=\"responses\",requires_openai_auth=false,supports_websockets=false,auth={{command={exe_q},args=[{subcmd_q},{socket_q},{nonce_q}],timeout_ms=80000,refresh_interval_ms=30000}}}}"
    );

    Ok(vec![
        "-c".into(),
        "model_provider=\"openai_token_sharing\"".into(),
        "-c".into(),
        provider_table,
        "-c".into(),
        "features.api_key_model_discovery=true".into(),
        "-c".into(),
        "features.multi_agent=false".into(),
        "-c".into(),
        "agents.enabled=false".into(),
    ])
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };

    #[tokio::test]
    async fn broker_serves_valid_nonce_rejects_wrong_nonce_and_cleans_up_on_drop() {
        let token = "oauth-test-access-0001";
        let broker = ManagedTokenBrokerGuard::start(token).unwrap();

        let socket_path = broker.socket_path().to_path_buf();
        let socket_dir = broker.socket_dir().to_path_buf();
        let nonce = broker.nonce().to_owned();

        assert_eq!(nonce.len(), 64);
        assert!(
            socket_path.as_os_str().as_bytes().len() <= MAX_SOCKET_PATH_BYTES,
            "socket path too long: {}",
            socket_path.display()
        );
        assert_eq!(
            std::fs::metadata(&socket_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(&socket_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(!format!("{broker:?}").contains(&nonce));

        // 1. Valid nonce returns exact JSON token line.
        {
            let mut stream = UnixStream::connect(&socket_path).await.unwrap();
            let req = format!("{}\n", serde_json::json!({ "nonce": nonce }));
            stream.write_all(req.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            let mut buf = String::new();
            stream.read_to_string(&mut buf).await.unwrap();
            assert!(buf.ends_with('\n'));
            let parsed: serde_json::Value = serde_json::from_str(buf.trim_end()).unwrap();
            assert_eq!(parsed, serde_json::json!({ "token": token }));
        }

        async fn assert_closed_without_bytes(stream: &mut UnixStream, label: &str) {
            let mut buf = Vec::new();
            match stream.read_to_end(&mut buf).await {
                Ok(_) => {}
                // Linux reports ECONNRESET when the peer closes a Unix socket with unread bytes
                // still queued in its receive buffer (e.g. after rejecting an oversized frame).
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(err) => panic!("unexpected read error on {label}: {err}"),
            }
            assert!(buf.is_empty(), "expected empty response on {label}");
        }

        // 2. Wrong nonce closes connection without writing any bytes.
        {
            let mut stream = UnixStream::connect(&socket_path).await.unwrap();
            let req = format!("{}\n", serde_json::json!({ "nonce": "wrong-nonce-value" }));
            stream.write_all(req.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            assert_closed_without_bytes(&mut stream, "wrong nonce").await;
        }

        // 3. Malformed JSON closes connection without writing any bytes.
        {
            let mut stream = UnixStream::connect(&socket_path).await.unwrap();
            stream.write_all(b"{not-json\n").await.unwrap();
            stream.flush().await.unwrap();
            assert_closed_without_bytes(&mut stream, "malformed JSON").await;
        }

        // 4. Oversized line closes connection without writing any bytes.
        {
            let mut stream = UnixStream::connect(&socket_path).await.unwrap();
            let huge = format!("{}\n", "a".repeat(MAX_REQUEST_LINE_BYTES + 64));
            let _ = stream.write_all(huge.as_bytes()).await;
            assert_closed_without_bytes(&mut stream, "oversized line").await;
        }

        // 5. Drop cleans up socket and directory.
        drop(broker);
        assert!(!socket_path.exists());
        assert!(!socket_dir.exists());
    }

    #[test]
    fn broker_rejects_empty_or_control_char_tokens() {
        assert!(ManagedTokenBrokerGuard::start("").is_err());
        assert!(ManagedTokenBrokerGuard::start("tok\nline2").is_err());
    }

    #[test]
    fn codex_managed_cli_args_produces_valid_toml_with_special_paths() {
        let exe = Path::new("/tmp/my \"factory\" dir/factory");
        let sock = Path::new("/tmp/ftok-abc123/s");
        let nonce = "0123456789abcdef";
        let args = codex_managed_cli_args(exe, sock, nonce).unwrap();

        assert_eq!(args.len(), 10);
        assert_eq!(args[0], "-c");
        assert_eq!(args[1], "model_provider=\"openai_token_sharing\"");
        assert_eq!(args[2], "-c");
        assert_eq!(args[4], "-c");
        assert_eq!(args[5], "features.api_key_model_discovery=true");
        assert_eq!(args[6], "-c");
        assert_eq!(args[7], "features.multi_agent=false");
        assert_eq!(args[8], "-c");
        assert_eq!(args[9], "agents.enabled=false");

        let parsed: toml::Value = toml::from_str(&args[3]).unwrap();
        let provider = &parsed["model_providers"]["openai_token_sharing"];
        assert_eq!(provider["name"].as_str(), Some("OpenAI Token Sharing"));
        assert_eq!(
            provider["base_url"].as_str(),
            Some("https://api.openai.com/v1")
        );
        assert_eq!(
            provider["model_catalog_url"].as_str(),
            Some("https://api.openai.com/v1/models")
        );
        assert_eq!(provider["wire_api"].as_str(), Some("responses"));
        assert_eq!(provider["requires_openai_auth"].as_bool(), Some(false));
        assert_eq!(provider["supports_websockets"].as_bool(), Some(false));
        let auth = &provider["auth"];
        assert_eq!(auth["command"].as_str(), exe.to_str());
        assert_eq!(auth["timeout_ms"].as_integer(), Some(80_000));
        assert_eq!(auth["refresh_interval_ms"].as_integer(), Some(30_000));
        let auth_args: Vec<&str> = auth["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            auth_args,
            vec!["__broker-token", "/tmp/ftok-abc123/s", nonce]
        );
    }
}
