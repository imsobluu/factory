use crate::Result;
use std::{io::Write, path::Path};

#[cfg(unix)]
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
const IO_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(unix)]
const MAX_RESPONSE_BYTES: usize = 65_536;

#[cfg(unix)]
#[derive(Serialize)]
struct BrokerTokenRequest<'a> {
    nonce: &'a str,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct BrokerTokenResponse {
    token: String,
}

#[cfg(unix)]
fn validate_socket_path(socket_path: &Path) -> Result<()> {
    if socket_path.as_os_str().is_empty() || !socket_path.is_absolute() {
        return Err("broker socket path must be a non-empty absolute path".into());
    }
    Ok(())
}

#[cfg(unix)]
fn validate_nonce(nonce: &str) -> Result<()> {
    if nonce.is_empty() || nonce.chars().any(char::is_control) {
        return Err("broker nonce must be non-empty and contain no control characters".into());
    }
    Ok(())
}

#[cfg(unix)]
fn validate_token(token: &str) -> Result<()> {
    if token.is_empty() || token.chars().any(char::is_control) {
        return Err("token broker returned invalid token".into());
    }
    Ok(())
}

#[cfg(unix)]
pub fn fetch_token(socket_path: &Path, nonce: &str) -> Result<String> {
    use std::io::{BufRead, BufReader, ErrorKind, Read};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;

    validate_socket_path(socket_path)?;
    validate_nonce(nonce)?;

    let mut stream = UnixStream::connect(socket_path)
        .map_err(|err| format!("failed to connect to token broker socket: {err}"))?;
    stream
        .set_read_timeout(Some(IO_TIMEOUT))
        .map_err(|err| format!("failed to configure broker read timeout: {err}"))?;
    stream
        .set_write_timeout(Some(IO_TIMEOUT))
        .map_err(|err| format!("failed to configure broker write timeout: {err}"))?;

    let mut request = serde_json::to_string(&BrokerTokenRequest { nonce })
        .map_err(|_| "failed to serialize token broker request")?;
    request.push('\n');
    stream
        .write_all(request.as_bytes())
        .map_err(|err| format!("failed to send token broker request: {err}"))?;
    stream
        .flush()
        .map_err(|err| format!("failed to flush token broker request: {err}"))?;
    if let Err(err) = stream.shutdown(Shutdown::Write)
        && err.kind() != ErrorKind::NotConnected
        && err.kind() != ErrorKind::BrokenPipe
    {
        return Err(format!("failed to finalize token broker request: {err}").into());
    }

    let mut reader = BufReader::new(stream.take((MAX_RESPONSE_BYTES + 1) as u64));
    let mut raw = Vec::new();
    reader
        .read_until(b'\n', &mut raw)
        .map_err(|err| format!("failed to read token broker response: {err}"))?;

    if raw.is_empty() {
        return Err("token broker closed connection without returning a token".into());
    }
    if raw.len() > MAX_RESPONSE_BYTES {
        return Err("token broker response exceeded 64 KiB limit".into());
    }

    let line = std::str::from_utf8(&raw)
        .map_err(|_| "token broker response was not valid UTF-8")?
        .trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return Err("token broker returned empty response".into());
    }

    let response: BrokerTokenResponse =
        serde_json::from_str(line).map_err(|_| "token broker returned invalid JSON response")?;
    validate_token(&response.token)?;
    Ok(response.token)
}

#[cfg(not(unix))]
pub fn fetch_token(_socket_path: &Path, _nonce: &str) -> Result<String> {
    Err("__broker-token requires Unix domain sockets".into())
}

pub fn run(socket_path: &Path, nonce: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    run_to_writer(socket_path, nonce, &mut stdout)
}

fn run_to_writer(socket_path: &Path, nonce: &str, out: &mut impl Write) -> Result<()> {
    let token = fetch_token(socket_path, nonce)?;
    out.write_all(token.as_bytes())
        .map_err(|err| format!("failed to write broker token: {err}"))?;
    out.flush()
        .map_err(|err| format!("failed to flush broker token: {err}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Cli, Command};
    use clap::{CommandFactory, Parser};
    use std::path::PathBuf;

    #[test]
    fn cli_parses_hidden_broker_token_subcommand() {
        let cli = Cli::try_parse_from(["factory", "__broker-token", "/tmp/s", "nonce123"]).unwrap();
        match cli.command {
            Command::BrokerToken { socket_path, nonce } => {
                assert_eq!(socket_path, PathBuf::from("/tmp/s"));
                assert_eq!(nonce, "nonce123");
            }
            _ => panic!("expected Command::BrokerToken"),
        }

        let cli_with_server = Cli::try_parse_from([
            "factory",
            "--server",
            "http://127.0.0.1:8787",
            "--token",
            "dummy-server-token",
            "__broker-token",
            "/tmp/s",
            "nonce123",
        ])
        .unwrap();
        assert_eq!(
            cli_with_server.server.as_deref(),
            Some("http://127.0.0.1:8787")
        );
        assert!(matches!(
            cli_with_server.command,
            Command::BrokerToken {
                ref socket_path,
                ref nonce
            } if socket_path == Path::new("/tmp/s") && nonce == "nonce123"
        ));

        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("__broker-token"));
    }

    #[cfg(unix)]
    mod unix_tests {
        use super::*;
        use std::{
            io::{BufRead, BufReader, Write},
            os::unix::net::UnixListener,
            thread,
        };
        use tempfile::TempDir;

        fn short_socket_dir() -> (TempDir, PathBuf) {
            let dir = tempfile::Builder::new()
                .prefix("ftok-")
                .tempdir_in("/tmp")
                .unwrap();
            let socket_path = dir.path().join("s");
            assert!(
                socket_path.as_os_str().len() <= 100,
                "socket path too long: {}",
                socket_path.display()
            );
            (dir, socket_path)
        }

        fn spawn_single_server(
            socket_path: &Path,
            handler: impl FnOnce(String, &mut std::os::unix::net::UnixStream) + Send + 'static,
        ) -> thread::JoinHandle<()> {
            let listener = UnixListener::bind(socket_path).unwrap();
            thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                handler(line, &mut stream);
            })
        }

        #[test]
        fn happy_path_validates_nonce_and_writes_raw_token() {
            let (_dir, socket_path) = short_socket_dir();
            let handle = spawn_single_server(&socket_path, |line, stream| {
                let req: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
                assert_eq!(req["nonce"], "test-nonce-0001");
                stream
                    .write_all(b"{\"token\":\"oauth-test-access-0001\"}\n")
                    .unwrap();
                stream.flush().unwrap();
            });

            let mut out = Vec::new();
            run_to_writer(&socket_path, "test-nonce-0001", &mut out).unwrap();
            handle.join().unwrap();

            assert_eq!(out, b"oauth-test-access-0001");
        }

        #[test]
        fn rejects_empty_token() {
            let (_dir, socket_path) = short_socket_dir();
            let handle = spawn_single_server(&socket_path, |_line, stream| {
                stream.write_all(b"{\"token\":\"\"}\n").unwrap();
                stream.flush().unwrap();
            });

            let err = fetch_token(&socket_path, "test-nonce-0002").unwrap_err();
            handle.join().unwrap();
            assert!(err.to_string().contains("invalid token"));
        }

        #[test]
        fn rejects_control_characters_in_token_without_leaking_value() {
            let (_dir, socket_path) = short_socket_dir();
            let bad_token = "oauth-test-bad\nsecret-0001";
            let payload = serde_json::json!({ "token": bad_token }).to_string() + "\n";
            let handle = spawn_single_server(&socket_path, move |_line, stream| {
                stream.write_all(payload.as_bytes()).unwrap();
                stream.flush().unwrap();
            });

            let err = fetch_token(&socket_path, "test-nonce-0003").unwrap_err();
            handle.join().unwrap();
            let msg = err.to_string();
            assert!(!msg.contains("oauth-test-bad"));
            assert!(!msg.contains("secret-0001"));
        }

        #[test]
        fn rejects_oversized_response() {
            let (_dir, socket_path) = short_socket_dir();
            let handle = spawn_single_server(&socket_path, |_line, stream| {
                let padding = "a".repeat(MAX_RESPONSE_BYTES + 16);
                let payload = format!("{{\"token\":\"{padding}\"}}\n");
                let _ = stream.write_all(payload.as_bytes());
                let _ = stream.flush();
            });

            let err = fetch_token(&socket_path, "test-nonce-0004").unwrap_err();
            handle.join().unwrap();
            assert!(err.to_string().contains("64 KiB"));
        }

        #[test]
        fn rejects_invalid_json_without_leaking_body() {
            let (_dir, socket_path) = short_socket_dir();
            let handle = spawn_single_server(&socket_path, |_line, stream| {
                stream
                    .write_all(b"not-valid-json-oauth-leak-check\n")
                    .unwrap();
                stream.flush().unwrap();
            });

            let err = fetch_token(&socket_path, "test-nonce-0005").unwrap_err();
            handle.join().unwrap();
            let msg = err.to_string();
            assert!(msg.contains("invalid JSON"));
            assert!(!msg.contains("oauth-leak-check"));
        }

        #[test]
        fn rejects_control_chars_and_empty_nonce_without_leaking_nonce() {
            for bad_nonce in [
                "",
                "nonce\nline2",
                "nonce\rline2",
                "nonce\0nul",
                "nonce\ttab",
            ] {
                let err =
                    fetch_token(Path::new("/tmp/nonexistent-broker.sock"), bad_nonce).unwrap_err();
                let msg = err.to_string();
                assert!(msg.contains("nonce"));
                if !bad_nonce.is_empty() {
                    assert!(!msg.contains(bad_nonce));
                }
            }
        }

        #[test]
        fn rejects_relative_and_empty_socket_path() {
            for bad_path in ["", "relative/socket", "./s"] {
                let err = fetch_token(Path::new(bad_path), "test-nonce-0006").unwrap_err();
                assert!(err.to_string().contains("absolute path"));
            }
        }

        #[test]
        fn rejects_closed_socket_without_response() {
            let (_dir, socket_path) = short_socket_dir();
            let handle = spawn_single_server(&socket_path, |_line, _stream| {
                // Simulate broker dropping connection on nonce mismatch without writing bytes.
            });

            let err = fetch_token(&socket_path, "test-nonce-0007").unwrap_err();
            handle.join().unwrap();
            let msg = err.to_string();
            assert!(msg.contains("without returning a token"));
            assert!(!msg.contains("test-nonce-0007"));
        }
    }
}
