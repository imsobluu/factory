use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use factory_core::{DEFAULT_BUILD_ID, RELEASE_ASSETS, ReleaseManifest, sha256};
use std::{
    fs,
    io::ErrorKind,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, process::Command};

// On Linux, parallel tests that copy an executable and immediately fork/exec can
// transiently hit ETXTBSY while a sibling thread's forked child closes inherited
// O_CLOEXEC descriptors (rust-lang/rust#114554). On Windows, Defender real-time
// scanning can briefly hold a sharing lock (ERROR_SHARING_VIOLATION = 32) on a
// freshly copied `.exe`.
fn is_transient_spawn_busy(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::ExecutableFileBusy
        || (cfg!(windows)
            && (err.raw_os_error() == Some(32) || err.kind() == ErrorKind::PermissionDenied))
}

async fn spawn_retrying_busy(cmd: &mut Command) -> tokio::process::Child {
    for _ in 0..100 {
        match cmd.spawn() {
            Ok(child) => return child,
            Err(err) if is_transient_spawn_busy(&err) => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(err) => panic!("failed to spawn fixture binary: {err}"),
        }
    }
    cmd.spawn().unwrap()
}

fn platform_asset() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => RELEASE_ASSETS[0],
        ("linux", "x86_64") if cfg!(target_env = "gnu") => RELEASE_ASSETS[1],
        ("linux", "aarch64") if cfg!(target_env = "gnu") => RELEASE_ASSETS[2],
        ("windows", "x86_64") => RELEASE_ASSETS[3],
        _ => return None,
    })
}

#[tokio::test]
async fn upgrade_cli_verifies_and_swaps_its_running_executable() {
    let Some(asset) = platform_asset() else {
        return;
    };
    let current_build_id = option_env!("FACTORY_BUILD_ID").unwrap_or(DEFAULT_BUILD_ID);
    let next_version = "fixture-next-build";
    assert_ne!(current_build_id, next_version);
    let next = "verified fixture executable";
    let good = Arc::new(AtomicBool::new(false));
    let manifest = move |State(good): State<Arc<AtomicBool>>| async move {
        let expected = if good.load(Ordering::Relaxed) {
            next
        } else {
            "other fixture"
        };
        Json(ReleaseManifest {
            target_version: next_version.into(),
            sha256: [(asset.into(), sha256(expected.as_bytes()))].into(),
        })
    };
    let binary = move |headers: axum::http::HeaderMap| async move {
        if headers
            .get("authorization")
            .is_some_and(|value| value == "Bearer fixture-token")
        {
            (StatusCode::OK, next)
        } else {
            (StatusCode::UNAUTHORIZED, "")
        }
    };
    let app = Router::new()
        .route("/api/v1/release", get(manifest))
        .route(
            &format!("/api/v1/release/{next_version}/{asset}"),
            get(binary),
        )
        .with_state(good.clone());
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let installed = dir
        .path()
        .join(format!("factory{}", std::env::consts::EXE_SUFFIX));
    let source = env!("CARGO_BIN_EXE_factory");
    fs::copy(source, &installed).unwrap();
    let run = || async {
        let mut cmd = Command::new(&installed);
        cmd.args(["upgrade", "--server", &url])
            .env("FACTORY_SERVER_TOKEN", "fixture-token")
            .env("FACTORY_ROOT", dir.path().join("missing-root"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        spawn_retrying_busy(&mut cmd)
            .await
            .wait_with_output()
            .await
            .unwrap()
    };

    let version_out = spawn_retrying_busy(
        Command::new(&installed)
            .arg("--version")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .await
    .wait_with_output()
    .await
    .unwrap();
    assert!(version_out.status.success(), "{version_out:?}");
    assert_eq!(
        String::from_utf8_lossy(&version_out.stdout).trim(),
        format!("factory {current_build_id}")
    );

    let output = run().await;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("SHA256 mismatch"));
    assert_eq!(
        fs::metadata(source).unwrap().len(),
        fs::metadata(&installed).unwrap().len()
    );

    good.store(true, Ordering::Relaxed);
    let output = run().await;
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(fs::read_to_string(&installed).unwrap(), next);
    server.abort();
}

#[tokio::test]
async fn upgrade_worker_exits_after_installing_an_idle_offer() {
    use axum::routing::post;
    use serde_json::json;
    use tokio::sync::Notify;

    let Some(asset) = platform_asset() else {
        return;
    };
    let installed_bytes = "new automated worker fixture";
    let update = json!({
        "target_version": "idle-fixture",
        "sha256": {asset: sha256(installed_bytes.as_bytes())}
    });
    let ready = Arc::new(AtomicBool::new(false));
    let polled = Arc::new(Notify::new());
    let app = Router::new()
        .route(
            "/api/v1/workers/register",
            post(|| async { StatusCode::OK }),
        )
        .route(
            "/api/v1/workers/worker/heartbeat",
            post({
                let ready = ready.clone();
                move || {
                    let update = update.clone();
                    let ready = ready.clone();
                    async move {
                        Json(json!({
                            "leases": [], "lost_run_ids": [], "lease_ttl_sec": 90,
                            "update": ready.load(Ordering::Relaxed).then_some(update),
                        }))
                    }
                }
            }),
        )
        .route(
            "/api/v1/workers/worker/claim",
            post({
                let polled = polled.clone();
                move || {
                    let polled = polled.clone();
                    async move {
                        polled.notify_one();
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        )
        .route(
            &format!("/api/v1/release/idle-fixture/{asset}"),
            get(move || async move { installed_bytes }),
        );
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("factory.toml"),
        include_str!("../../../factory.toml"),
    )
    .unwrap();
    let installed = dir
        .path()
        .join(format!("factory{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_factory"), &installed).unwrap();

    let mut cmd = Command::new(&installed);
    cmd.args([
        "worker",
        "--server",
        &url,
        "--worker-id",
        "worker",
        "--poll-ms",
        "20",
    ])
    .env("FACTORY_ROOT", dir.path())
    .env_remove("FACTORY_SERVER_TOKEN")
    .kill_on_drop(true);
    let mut child = spawn_retrying_busy(&mut cmd).await;
    tokio::time::timeout(Duration::from_secs(30), polled.notified())
        .await
        .unwrap();
    assert!(child.try_wait().unwrap().is_none());
    ready.store(true, Ordering::Relaxed);
    let status = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success());
    assert_eq!(fs::read_to_string(installed).unwrap(), installed_bytes);
    server.abort();
}
