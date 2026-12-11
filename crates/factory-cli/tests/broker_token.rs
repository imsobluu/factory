#![cfg(unix)]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::Command,
    thread,
};

#[test]
fn broker_token_binary_outputs_raw_token_ignoring_ambient_env() {
    let dir = tempfile::Builder::new()
        .prefix("ftok-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket_path = dir.path().join("s");
    assert!(socket_path.as_os_str().len() <= 100);

    let listener = UnixListener::bind(&socket_path).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let req: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(req["nonce"], "cli-e2e-nonce-0001");
        stream
            .write_all(b"{\"token\":\"oauth-test-access-0001\"}\n")
            .unwrap();
        stream.flush().unwrap();
    });

    let output = Command::new(env!("CARGO_BIN_EXE_factory"))
        .args([
            "__broker-token",
            socket_path.to_str().unwrap(),
            "cli-e2e-nonce-0001",
        ])
        .env("FACTORY_SERVER", "http://127.0.0.1:1")
        .env("FACTORY_SERVER_TOKEN", "dummy-env-token")
        .env("FACTORY_ROOT", "/nonexistent/factory-root")
        .env("RUST_LOG", "trace")
        .output()
        .unwrap();

    server.join().unwrap();

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"oauth-test-access-0001");
    assert!(output.stderr.is_empty());
}

#[test]
fn broker_token_binary_fails_cleanly_without_leaking_nonce() {
    let dir = tempfile::Builder::new()
        .prefix("ftok-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket_path = dir.path().join("s");
    assert!(socket_path.as_os_str().len() <= 100);

    let listener = UnixListener::bind(&socket_path).unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        drop(stream);
    });

    let output = Command::new(env!("CARGO_BIN_EXE_factory"))
        .args([
            "__broker-token",
            socket_path.to_str().unwrap(),
            "cli-e2e-bad-nonce-0002",
        ])
        .env("FACTORY_SERVER", "http://127.0.0.1:1")
        .output()
        .unwrap();

    server.join().unwrap();

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("cli-e2e-bad-nonce-0002"));
}
