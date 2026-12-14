#![cfg(unix)]
#[path = "../../test_support/seatbelt.rs"]
mod seatbelt;

use factory_core::{
    AccountKind, AgentCli, FactoryConfig, ProviderInstanceRecord, ProviderSecretPayload, RunPhase,
    RunStatus, StateStore, Uuid,
};
use factory_server::{ServerOptions, start_server};
use factory_store::{ServerSecretStore, SqliteStore};
use reqwest::{Client, StatusCode};
use seatbelt::{SEATBELT_REJECTION, seatbelt_blocked};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Arc,
    time::Duration,
};
use tempfile::TempDir;

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
fn checked(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn git(repo: &Path, args: &[&str]) -> String {
    checked(
        Command::new("git")
            .current_dir(repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .unwrap(),
    )
    .trim()
    .into()
}

// Managed OAuth for strict runs, or a coordinator-proxied fixture key when a
// budget cap or an explicit sandbox override precludes OAuth.
fn connect(
    db: &SqliteStore,
    secrets: &ServerSecretStore,
    provider: AgentCli,
    proxy_upstream: Option<&str>,
) {
    let id = format!("{}_fixture", provider.binary());
    let now = chrono::Utc::now().timestamp();
    let (auth_kind, expires_at, payload) = match proxy_upstream {
        Some(base_url) => (
            AccountKind::ApiKey,
            None,
            ProviderSecretPayload::ApiKey {
                api_key: "fixture-provider-key".into(),
                base_url: Some(base_url.into()),
            },
        ),
        None => {
            let expiry = Some(now + 3600);
            (
                AccountKind::OAuth,
                expiry,
                ProviderSecretPayload::OAuth {
                    access_token: "fixture-access".into(),
                    refresh_token: None,
                    id_token: None,
                    account_id: None,
                    expires_at: expiry,
                    extra: Default::default(),
                },
            )
        }
    };
    secrets.put(provider, &id, &payload).unwrap();
    db.upsert_provider_instance(&ProviderInstanceRecord {
        id: id.clone(),
        provider,
        label: id,
        display_name: None,
        accent_color: None,
        auth_kind,
        account_fingerprint: None,
        display_identity: None,
        priority: 1,
        enabled: true,
        expires_at,
        cooldown_until: None,
        last_error: None,
        last_refreshed_at: None,
        created_at: now,
        updated_at: now,
    })
    .unwrap();
}

struct Fixture {
    _temp: TempDir,
    root: PathBuf,
    executable: PathBuf,
    repo: PathBuf,
    path: OsString,
    config: FactoryConfig,
}
impl Fixture {
    fn new() -> Self {
        // Linux workers have a private /tmp, so fixture executables must live outside it.
        let temp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("factory-root");
        let repo = base.join("checkout");
        let bin = base.join("bin");
        let holdouts = base.join("holdouts");
        for p in [
            &root,
            &repo.join("scripts"),
            &bin,
            &holdouts.join("factory"),
        ] {
            fs::create_dir_all(p).unwrap();
        }
        let executable = bin.join("factory");
        fs::hard_link(env!("CARGO_BIN_EXE_factory"), &executable)
            .or_else(|_| fs::copy(env!("CARGO_BIN_EXE_factory"), &executable).map(|_| ()))
            .unwrap();
        git(&repo, &["init", "-qb", "main"]);
        git(&repo, &["config", "user.email", "factory@example.invalid"]);
        git(&repo, &["config", "user.name", "Factory"]);
        fs::write(repo.join("value"), "base\n").unwrap();
        script(&repo.join("scripts/verify.sh"), "grep -qx feature value");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        git(&repo, &["remote", "add", "origin", repo.to_str().unwrap()]);
        script(
            &bin.join("codex"),
            r#"cat >/dev/null
printf 'feature\n' > value
printf '%s\n' '{"type":"thread.started","model":"gpt-fixture","reasoning_effort":"high"}'"#,
        );
        script(
            &bin.join("claude"),
            r#"cat >/dev/null
printf '%s\n' '{"structured_output":{"verdict":"PASS","summary":"Fixture change verified","findings":[]},"model":"claude-fixture","effort":"medium"}'"#,
        );
        script(
            &holdouts.join("factory/run.sh"),
            r#"grep -qx feature "$FACTORY_REPO_DIR/value"
printf '%s\n' verified > "$FACTORY_EVIDENCE_DIR/result.txt""#,
        );
        let mut config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
        config.repos.retain(|n, _| n == "factory");
        let r = config.repos.get_mut("factory").unwrap();
        r.path = repo.clone();
        r.required_tags = vec!["rust".into()];
        r.remote = None;
        config.factory.holdouts_dir = holdouts;
        config.factory.heartbeat_interval_sec = 1;
        config.factory.lease_ttl_sec = 9;
        // Let these tests exercise dispatch regardless of the host's resource usage.
        config.factory.scheduling.max_mem_usage_pct = 100;
        config.factory.scheduling.min_free_disk_pct = 0;
        config.proxy.enabled = true;
        config.factory.hydrate_worktrees = false;
        fs::write(root.join("factory.toml"), toml::to_string(&config).unwrap()).unwrap();
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        Self {
            _temp: temp,
            root,
            executable,
            repo,
            path: std::env::join_paths(paths).unwrap(),
            config,
        }
    }
    fn connect_local(&self, provider: AgentCli) {
        fs::create_dir_all(self.root.join("state")).unwrap();
        connect(
            &SqliteStore::open(self.root.join("state/factory.db")).unwrap(),
            &ServerSecretStore::new(self.root.join("state/secrets")),
            provider,
            seatbelt_blocked().then_some("http://127.0.0.1:1"),
        );
    }
    fn cli(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.executable);
        c.args(args)
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("FACTORY_SERVER")
            .env_remove("FACTORY_SERVER_TOKEN")
            .env("FACTORY_ROOT", &self.root)
            .env("PATH", &self.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", self._temp.path())
            .current_dir(&self.repo);
        c
    }
    fn run(&self, args: &[&str]) -> String {
        checked(self.cli(args).output().unwrap())
    }
}
#[test]
fn local_commands_and_dry_run() {
    let f = Fixture::new();
    let before = git(&f.repo, &["show-ref"]);
    let plan = f.run(&[
        "run",
        "factory",
        "add a feature",
        "--dry-run",
        "--branch",
        "test/change",
        "--timeout",
        "5m",
    ]);
    let plan: Value = serde_json::from_str(plan.split_once('\n').unwrap().1).unwrap();
    assert_eq!(plan["blueprint"], "feature");
    assert_eq!(plan["options"]["execution"]["timeout_sec"], 300);
    assert_eq!(plan["options"]["execution"]["branch"], "test/change");
    assert!(!f.root.join("state").exists());
    for (args, expected) in [
        (&["--help"][..], "compact"),
        (&["status"], "verify.sh"),
        (&["doctor"], "State DB"),
        (&["runs"], "RUN ID"),
        (&["stats"], "Top Recurring BLOCK Findings"),
        (&["worktrees"], "BRANCH"),
    ] {
        assert!(f.run(args).contains(expected));
    }
    assert_eq!(git(&f.repo, &["show-ref"]), before);
    assert!(git(&f.repo, &["status", "--porcelain"]).is_empty());
    assert!(!f.root.join("worktrees").exists());
    fs::write(
        f.root.join("factory.local.toml"),
        "[repos.factory]\npath = 'missing'\n",
    )
    .unwrap();
    assert!(!f.cli(&["doctor"]).output().unwrap().status.success());
}
#[test]
fn local_intake_deduplicates_and_proof_reports_pending() {
    let f = Fixture::new();
    let path = f.root.join("event.json");
    fs::write(&path,r#"{"repo":"factory","title":"Incorrect result","detail":"The output count was zero","path":"value"}"#).unwrap();
    let args = [
        "watch",
        "--source",
        "generic",
        "--payload",
        path.to_str().unwrap(),
        "--auto-enqueue",
    ];
    let first: Value = serde_json::from_str(&f.run(&args)).unwrap();
    let second: Value = serde_json::from_str(&f.run(&args)).unwrap();
    assert_eq!(first["queued"], true);
    assert_eq!(second["deduplicated"], true);
    assert_eq!(second["queued"], false);
    let id = first["run_id"].as_str().unwrap();
    let p: Value = serde_json::from_str(&f.run(&["proof", id, "--json"])).unwrap();
    assert_eq!(p["finalized"], false);
    assert_eq!(p["status"], "queued");
}

#[test]
fn local_run_does_not_use_ambient_credentials_without_a_connection() {
    let f = Fixture::new();
    let output = f
        .cli(&[
            "run",
            "factory",
            "write the feature",
            "--base",
            "HEAD",
            "--no-gate",
            "--no-commit",
        ])
        .env("OPENAI_API_KEY", "fixture-ambient")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let db = SqliteStore::open(f.root.join("state/factory.db")).unwrap();
    let runs = db.list_runs(None, None, 10, 0).unwrap();
    let id = runs[0].request.run_id;
    assert!(db.turns(id).unwrap().is_empty());
    assert!(
        db.events(id)
            .unwrap()
            .iter()
            .any(|event| event.message.contains("Settings > Providers"))
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn real_coordinator_worker_feature() {
    let f = Fixture::new();
    // Hold the builder turn open long enough for an active lease-renewal heartbeat.
    script(
        &f._temp.path().join("bin/codex"),
        r#"cat >/dev/null
sleep 2
printf 'feature\n' > value
printf '%s\n' '{"type":"thread.started","model":"gpt-fixture","reasoning_effort":"high"}'"#,
    );
    let db = Arc::new(SqliteStore::open(f.root.join("coordinator.db")).unwrap());
    let token = Uuid::new_v4().to_string();
    let mut opts = ServerOptions::new(
        f.config.clone(),
        db.clone(),
        f.root.join("coordinator-runs"),
    );
    opts.bind = "127.0.0.1:0".parse().unwrap();
    opts.server_token = Some(token.clone());
    let catalog_root = f.root.join("coordinator-config");
    fs::create_dir(&catalog_root).unwrap();
    let mut shared = f.config.clone();
    let worker_suite = f.config.factory.holdouts_dir.join("factory");
    let coordinator_root = catalog_root.join("holdouts");
    let coordinator_suite = coordinator_root.join("factory");
    fs::create_dir_all(&coordinator_suite).unwrap();
    fs::copy(
        worker_suite.join("run.sh"),
        coordinator_suite.join("run.sh"),
    )
    .unwrap();
    script(&worker_suite.join("run.sh"), "exit 3");
    shared.factory.holdouts_dir = coordinator_root;
    shared.repos.get_mut("factory").unwrap().path = "coordinator-checkout".into();
    let mut missing = shared.repos["factory"].clone();
    missing.host = factory_core::GitHost::Gitlab;
    missing.path.clear();
    shared.repos.insert("catalog-only".into(), missing);
    let mut device = shared.fleet.devices["oracle-arm64"].clone();
    device.tags = vec!["catalog-fixture".into()];
    shared.fleet.devices.insert("test-worker".into(), device);
    fs::write(
        catalog_root.join("factory.toml"),
        shared.catalog_toml().unwrap(),
    )
    .unwrap();
    let override_path = serde_json::to_string(&f.repo).unwrap();
    fs::write(
        f.root.join("factory.local.toml"),
        format!("[repos.factory]\npath = {override_path}\n[repos.catalog-only]\npath = 'future-checkout'\n"),
    )
    .unwrap();
    opts.config_root = Some(catalog_root);
    // Keep fixture credentials offline.
    opts.poll_provider_limits = false;
    let handle = start_server(opts).await.unwrap();
    for provider in [AgentCli::Codex, AgentCli::Claude] {
        connect(&db, &handle.state.secrets, provider, None);
    }
    let mut updates = handle.state.events.subscribe();
    let url = format!("http://{}", handle.addr);
    let client = Client::new();
    let html = client.get(&url).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("Proof Packet Inspector"));
    let endpoint = format!("{url}/api/v1/runs");
    assert_eq!(
        client
            .post(&endpoint)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let dry = checked(
        f.cli(&["run", "factory", "test", "--dry-run", "--server", &url])
            .env("FACTORY_SERVER_TOKEN", &token)
            .env("FACTORY_ROOT", f.root.join("absent"))
            .output()
            .unwrap(),
    );
    assert!(dry.contains("Dry run"));
    assert!(db.list_runs(None, None, 10, 0).unwrap().is_empty());
    let r=client.post(&endpoint).bearer_auth(&token).json(&json!({"repo":"factory","blueprint":"feature","task":"add a feature","required_tags":["fixture","catalog-fixture"]})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let record: Value = r.json().await.unwrap();
    let id: Uuid = serde_json::from_value(record["run_id"].clone()).unwrap();
    let worker_id = "test-worker";
    let cmd = f.cli(&[
        "worker",
        "--server",
        &url,
        "--worker-id",
        worker_id,
        "--tags",
        "fixture",
        "--poll-ms",
        "50",
    ]);
    let mut worker = tokio::process::Command::from(cmd)
        .env("FACTORY_SERVER_TOKEN", &token)
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let p = tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            assert!(
                worker.try_wait().unwrap().is_none(),
                "worker exited before completion"
            );
            let p: Value = client
                .get(format!("{endpoint}/{id}/proof"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            if p["finalized"] == true {
                break p;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await
    .expect("worker completion deadline");
    let sample = db
        .workers(9, 27)
        .unwrap()
        .into_iter()
        .find(|w| w.registration.worker_id == worker_id)
        .and_then(|w| w.resources)
        .expect("worker sent resource telemetry before claiming");
    assert!(sample.is_valid());
    let missing: Value = client
        .post(&endpoint)
        .bearer_auth(&token)
        .json(&json!({"repo":"catalog-only","blueprint":"feature","task":"missing checkout"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let missing_id = serde_json::from_value(missing["run_id"].clone()).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        while !db
            .get_run(missing_id)
            .unwrap()
            .unwrap()
            .status
            .is_terminal()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        db.get_run(missing_id).unwrap().unwrap().status,
        RunStatus::InfraError
    );
    let events = db.events(missing_id).unwrap();
    let [.., diagnostic, completion] = &events[..] else {
        panic!("missing coordinator failure events")
    };
    assert!(diagnostic.message.starts_with("infra error: "));
    assert!(diagnostic.message.contains("future-checkout"));
    assert!(diagnostic.message.contains("no remote_url is configured"));
    assert_eq!(completion.phase, RunPhase::Failed);
    if seatbelt_blocked() {
        assert_eq!(p["status"], "error", "{p}");
        assert_eq!(p["commit_sha"], Value::Null);
        assert_eq!(p["verify"]["mode"], "pending");
        assert_eq!(p["holdout"]["status"], "PENDING");
        let turns = db.turns(id).unwrap();
        assert_eq!(turns.len(), 1);
        let log = f
            .root
            .join(format!("runs/factory-{id}/turn-{}.log", turns[0].turn_id));
        assert!(
            fs::read_to_string(log)
                .unwrap()
                .contains(SEATBELT_REJECTION)
        );
        let worktree = f.root.join("worktrees/factory").join(id.to_string());
        assert_eq!(
            fs::read_to_string(worktree.join("value")).unwrap(),
            "base\n"
        );
        worker.kill().await.unwrap();
        handle.shutdown().await.unwrap();
        return;
    }
    assert_eq!(
        p["status"],
        "pass",
        "{p}\n{:?}",
        fs::read_to_string(f.root.join(format!("runs/factory-{id}/report.md")))
    );
    assert_eq!(
        fs::read(worker_suite.join("run.sh")).unwrap(),
        fs::read(coordinator_suite.join("run.sh")).unwrap()
    );
    assert_eq!(p["verify"]["ok"], true);
    assert_eq!(p["verify"]["tamper_ok"], true);
    assert_eq!(p["verify"]["secrets_ok"], true);
    assert!(!p["verify"]["steps"].as_array().unwrap().is_empty());
    let commit = p["commit_sha"].as_str().unwrap();
    let tree = p["verified_tree_sha"].as_str().unwrap();
    assert_eq!(git(&f.repo, &["cat-file", "-t", commit]), "commit");
    assert_eq!(
        git(&f.repo, &["rev-parse", &format!("{commit}^{{tree}}")]),
        tree
    );
    assert_eq!(p["holdout"]["status"], "PASS");
    assert_eq!(p["holdout"]["evidence"][0]["filename"], "result.txt");
    let uploaded = client
        .get(format!("{endpoint}/{id}/evidence/result.txt"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(uploaded, "verified\n");
    assert_eq!(p["review"]["ok"], true);
    let events = db.events(id).unwrap();
    for phase in [
        RunPhase::WorktreeReady,
        RunPhase::Building,
        RunPhase::Verifying,
        RunPhase::Holdout,
        RunPhase::Reviewing,
        RunPhase::Committed,
    ] {
        assert!(events.iter().any(|e| e.phase == phase), "{phase:?} missing");
    }
    assert!(
        db.workers(9, 27)
            .unwrap()
            .iter()
            .any(|w| w.registration.worker_id == worker_id
                && w.registration.tags.contains(&"fixture".to_owned()))
    );
    let mut beats = 0usize;
    loop {
        match updates.try_recv() {
            Ok(e) if e.kind == "worker_heartbeat" && e.data["worker_id"] == worker_id => {
                beats += 1;
            }
            Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(
                tokio::sync::broadcast::error::TryRecvError::Empty
                | tokio::sync::broadcast::error::TryRecvError::Closed,
            ) => break,
        }
    }
    if beats < 2 {
        tokio::time::timeout(Duration::from_secs(10), async {
            while beats < 2 {
                match updates.recv().await {
                    Ok(e) if e.kind == "worker_heartbeat" && e.data["worker_id"] == worker_id => {
                        beats += 1;
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        })
        .await
        .expect("expected registration heartbeat and an active lease renewal");
    }
    assert!(
        beats >= 2,
        "expected registration heartbeat and an active lease renewal"
    );
    let turns = db.turns(id).unwrap();
    assert!(turns.len() >= 2);
    for turn in turns {
        let expected = format!("coord:{}_fixture", turn.cli.binary());
        assert_eq!(turn.account_id.as_deref(), Some(expected.as_str()));
    }
    assert_eq!(db.get_run(id).unwrap().unwrap().status, RunStatus::Pass);
    let human = checked(
        f.cli(&["proof", &id.to_string(), "--server", &url])
            .env("FACTORY_SERVER_TOKEN", &token)
            .output()
            .unwrap(),
    );
    assert!(human.contains(tree));
    assert!(human.contains("Turn  builder (codex)  [Model gpt-fixture] [Effort high]"));
    assert!(human.contains("Turn  change (claude)  [Model claude-fixture] [Effort medium]"));
    assert_eq!(git(&f.repo, &["show", "HEAD:value"]), "base");
    checked(
        Command::new("kill")
            .args(["-TERM", &worker.id().unwrap().to_string()])
            .output()
            .unwrap(),
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(15), worker.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let queued = checked(
        f.cli(&["run", "factory", "queued from CLI", "--server", &url])
            .env("FACTORY_SERVER_TOKEN", &token)
            .output()
            .unwrap(),
    );
    let pending = db.list_runs(None, Some(RunStatus::Queued), 5, 0).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(queued.contains(&format!("{url}/#run={}", pending[0].request.run_id)));
    handle.shutdown().await.unwrap();
}

#[test]
fn failed_run_resumes_on_same_branch_and_clean_preserves_dirty_work() {
    let f = Fixture::new();
    f.connect_local(AgentCli::Codex);
    let holdout = f.config.factory.holdouts_dir.join("factory/run.sh");
    script(
        &holdout,
        "echo fixture-failure > \"$FACTORY_SYMPTOM_FILE\"; exit 1",
    );
    let mut args = vec![
        "run",
        "factory",
        "write the feature",
        "--base",
        "HEAD",
        "--branch",
        "fixture/selected",
        "--no-commit",
        "--no-gate",
        "--max-repairs",
        "0",
    ];
    if seatbelt_blocked() {
        args.push("--unsafe-no-sandbox");
    }
    assert!(!f.cli(&args).output().unwrap().status.success());
    let db = SqliteStore::open(f.root.join("state/factory.db")).unwrap();
    let runs = db.list_runs(None, None, 10, 0).unwrap();
    assert_eq!(runs.len(), 1);
    let id = runs[0].request.run_id;
    assert_eq!(runs[0].status, RunStatus::FailVerify);
    assert_eq!(
        db.turns(id).unwrap()[0].account_id.as_deref(),
        Some("coord:codex_fixture")
    );
    let wt = f.root.join("worktrees/factory").join(id.to_string());
    let tree = git(&wt, &["rev-parse", "HEAD^{tree}"]);
    for flags in [
        vec!["--renew-verification", &tree],
        vec!["--draft-pr"],
        vec!["--renew-verification", &tree, "--draft-pr"],
    ] {
        let result = f
            .cli(&["resume", &id.to_string()])
            .args(flags)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert_eq!(db.get_run(id).unwrap().unwrap().attempts, 1);
    }
    script(&holdout, "grep -qx feature value");
    f.run(&["resume", &id.to_string()]);
    let record = db.get_run(id).unwrap().unwrap();
    let p = record.proof_packet.unwrap();
    assert_eq!(record.attempts, 2);
    assert_eq!(p.status, RunStatus::Pass);
    assert_eq!(p.branch.as_deref(), Some("fixture/selected"));
    assert!(p.commit_sha.is_none());
    assert!(p.review.results.is_empty());
    assert!(p.verify.ok && p.holdout.ok);
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        git(&f.repo, &["rev-parse", "HEAD"])
    );
    assert!(f.run(&["worktrees"]).contains("fixture/selected"));
    f.run(&["clean"]);
    assert!(wt.is_dir());
    let mut competing = record.request.clone();
    competing.run_id = Uuid::new_v4();
    let worker = record.assigned_worker_id.as_deref().unwrap();
    let lease = db
        .start_local_attempt(&competing, worker, 90, false)
        .unwrap();
    f.run(&["clean", "--force"]);
    assert!(wt.is_dir(), "cleanup removed a leased worktree");
    db.complete_run(&lease, RunStatus::Interrupted, None)
        .unwrap();
    f.run(&["clean", "--force", "--delete-branch"]);
    assert!(!wt.exists());
    assert!(git(&f.repo, &["branch", "--list", "fixture/selected"]).is_empty());
}

#[test]
fn fleet_keeps_the_managed_connection_for_each_local_lease() {
    if seatbelt_blocked() {
        return;
    }
    let f = Fixture::new();
    f.connect_local(AgentCli::Codex);
    script(
        &f.executable.with_file_name("codex"),
        r#"cat >/dev/null
grep -Fq fixture-access "$CODEX_HOME/auth.json"
printf '%s\n' '{"type":"thread.started","model":"gpt-fixture"}'"#,
    );
    let tasks = f.root.join("tasks.json");
    fs::write(
        &tasks,
        r#"[{"repo":"factory","task":"first"},{"repo":"factory","task":"second"}]"#,
    )
    .unwrap();
    f.run(&["fleet", tasks.to_str().unwrap(), "--concurrency", "1"]);
    let db = SqliteStore::open(f.root.join("state/factory.db")).unwrap();
    let usage = db.get_usage(factory_store::UsageWindow::All).unwrap();
    assert_eq!(usage.totals.run_count, 2);
    assert_eq!(usage.accounts.len(), 1);
    assert_eq!(usage.accounts[0].account_id, "codex:coord:codex_fixture");
}

#[test]
fn standalone_gate_uses_checkout_root_and_can_skip_holdout() {
    let f = Fixture::new();
    fs::write(f.repo.join("value"), "feature\n").unwrap();
    script(
        &f.config.factory.holdouts_dir.join("factory/run.sh"),
        "exit 1",
    );
    let scripts = f.repo.join("scripts");
    let mut args = vec![
        "gate",
        "--cwd",
        scripts.to_str().unwrap(),
        "--base",
        "HEAD",
        "--skip-holdout",
    ];
    if seatbelt_blocked() {
        let strict = f.cli(&args).output().unwrap();
        assert!(!strict.status.success());
        assert!(String::from_utf8_lossy(&strict.stderr).contains(SEATBELT_REJECTION));
        args.push("--unsafe-no-sandbox");
    }
    let unconnected = f
        .cli(&args)
        .env("ANTHROPIC_API_KEY", "fixture-ambient")
        .output()
        .unwrap();
    assert!(!unconnected.status.success());
    assert!(String::from_utf8_lossy(&unconnected.stdout).contains("Settings > Providers"));

    f.connect_local(AgentCli::Claude);
    let text = f.run(&args);
    assert!(text.contains("Verified tree"));
    assert!(text.contains("Fixture change verified"));
}

#[cfg(target_os = "macos")]
#[test]
fn standalone_gate_runs_antigravity_in_the_native_sandbox() {
    if seatbelt_blocked() {
        return;
    }
    let f = Fixture::new();
    f.connect_local(AgentCli::Antigravity);
    fs::write(f.repo.join("value"), "feature\n").unwrap();
    let settings_dir = f._temp.path().join(".gemini/antigravity-cli");
    fs::create_dir_all(&settings_dir).unwrap();
    fs::write(settings_dir.join("settings.json"), "{}\n").unwrap();
    script(
        &f.executable.with_file_name("agy"),
        r#"
test "$1" = -p
test "$3" = --output-format
test "$4" = json
test "$5" = --json-schema
test "$7" = --disable-slash-commands
test -z "${GEMINI_API_KEY-}${OPENAI_API_KEY-}${ANTHROPIC_API_KEY-}${FACTORY_PROXY_NONCE-}"
grep -qx feature value
test "$AGY_ACP_FORCE_FILE_STORAGE" = 1
grep -Fq fixture-access "$GEMINI_HOME/antigravity-acp/antigravity-oauth-token"
test ! -r "$HOME/.gemini/antigravity-cli/settings.json"
if ( : > forbidden-write ) 2>/dev/null; then exit 23; fi
printf '%s\n' '{"status":"SUCCESS","response":"","structured_output":{"verdict":"PASS","summary":"Native Antigravity fixture verified","findings":[]}}'
"#,
    );
    assert!(
        f.run(&["doctor"])
            .lines()
            .any(|line| line.starts_with("agy") && line.ends_with("/agy"))
    );
    let text = f.run(&[
        "gate",
        "--base",
        "HEAD",
        "--skip-holdout",
        "--reviewer-cli",
        "agy",
    ]);
    assert!(text.contains("Native Antigravity fixture verified"));
    assert!(text.contains("Verified tree"));
    assert!(!f.repo.join("forbidden-write").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn seatbelt_holdout_confines_candidate_and_allows_evidence() {
    let mut f = Fixture::new();
    let home = f._temp.path();
    let mut sibling = f.config.repos["factory"].clone();
    sibling.path = home.join("sibling");
    f.config.repos.insert("sibling".into(), sibling);
    fs::write(
        f.root.join("factory.toml"),
        toml::to_string(&f.config).unwrap(),
    )
    .unwrap();
    for path in [
        "sibling/nested/.env.test",
        "sibling/nested/.secrets/archive",
        "sibling/nested/credentials/sentinel",
        ".ssh/sentinel",
        ".cargo/credentials.backup",
        "holdouts/other/private",
        "factory-root/state/db",
    ] {
        let path = home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "private fixture").unwrap();
    }
    let fixtures = f.config.factory.holdouts_dir.join("factory");
    fs::write(fixtures.join("expected"), "fixture").unwrap();
    script(
        &fixtures.join("run.sh"),
        r#"mkdir -p "$FACTORY_EVIDENCE_DIR"
cat "$(dirname "$0")/expected" > "$FACTORY_EVIDENCE_DIR/result"
sh "$FACTORY_REPO_DIR/probe.sh"
printf checked > "$FACTORY_SYMPTOM_FILE"
test "$(cat "$FACTORY_SYMPTOM_FILE")" = checked"#,
    );
    script(
        &f.repo.join("probe.sh"),
        r#"for file in "$HOME/.ssh/sentinel" "$HOME/.cargo/credentials.backup" "$HOME/holdouts/other/private" "$FACTORY_ROOT/state/db" "$HOME/sibling/nested/.env.test" "$HOME/sibling/nested/.secrets/archive" "$HOME/sibling/nested/credentials/sentinel"; do
    if cat "$file" >/dev/null 2>&1; then exit 21; fi
done
for file in "$HOME/outside" "$FACTORY_ROOT/outside" "$HOME/holdouts/factory/outside" "$FACTORY_REPO_DIR/.git/outside"; do
    if touch "$file" 2>/dev/null; then exit 22; fi
done
touch inside"#,
    );
    let evidence = f.root.join("runs/fixture/evidence");
    let out = f
        .cli(&[
            "holdout",
            "factory",
            "--evidence",
            evidence.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let unsafe_dir = home.join(".ssh/output");
    assert!(
        !f.cli(&[
            "holdout",
            "factory",
            "--evidence",
            unsafe_dir.to_str().unwrap()
        ])
        .output()
        .unwrap()
        .status
        .success()
    );
    assert!(!unsafe_dir.exists());
    if seatbelt_blocked() {
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("Holdout FAIL"));
        assert!(!f.repo.join("inside").exists());
        assert!(!evidence.join("result").exists());
        return;
    }
    assert!(checked(out).contains("Holdout PASS"));
    assert!(f.repo.join("inside").exists());
    assert!(!home.join("outside").exists());
    assert_eq!(
        fs::read_to_string(evidence.join("result")).unwrap(),
        "fixture"
    );
}

#[tokio::test]
async fn status_displays_worker_rollout_resources_and_host_pressure() {
    use axum::{Json, Router, routing::get};

    let target = "1234567abc";
    let routes = Router::new()
        .route(
            "/api/v1/status",
            get(move || async move {
                Json(json!({"repos": [], "coordinator_build_id": "abcdef0123", "target_version": target}))
            }),
        )
        .route(
            "/api/v1/workers",
            get(move || async move {
                let resources = json!({
                    "cpu_cores": 8, "cpu_usage_pct": 12.5,
                    "mem_used_bytes": 4u64 << 30, "mem_total_bytes": 16u64 << 30,
                    "disk_free_bytes": 5u64 << 30, "disk_total_bytes": 100u64 << 30,
                });
                Json(json!([
                    {
                        "worker_id": "current", "build_id": target, "status": "online", "resources": resources,
                        "host_group": "desktop",
                        "resource_pressure": {"worker_id": "windows-host", "resource": "disk"}
                    },
                    {"worker_id": "older", "build_id": "1234567def", "status": "offline", "resources": resources},
                    {"worker_id": "legacy", "status": "online"}
                ]))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_factory"))
        .args(["--server", &url, "status"])
        .env_remove("FACTORY_SERVER_TOKEN")
        .output()
        .await
        .unwrap();
    server.abort();
    let stdout = checked(output);
    assert!(stdout.contains("Coordinator build abcdef0\tRollout target 1234567abc"));
    assert!(
        stdout.lines().any(|line| {
            line.starts_with("current\t")
                && line.contains(
                    "\tdesktop\tonline (new runs paused: disk pressure from windows-host)\t",
                )
        }),
        "{stdout}"
    );
    for (id, suffix) in [
        (
            "current\t",
            "\t1234567abc\tup-to-date\tCPU 12.5% / 8c · RAM 4.0/16.0 GiB · Disk 95.0/100.0 GiB used",
        ),
        ("older\t", "\t1234567def\toutdated\t-"),
        ("legacy\t", "\t-\tbuild unknown\t-"),
    ] {
        assert!(
            stdout
                .lines()
                .any(|line| line.starts_with(id) && line.ends_with(suffix)),
            "{stdout}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn reassigned_worker_inherits_acknowledged_turn_spend() {
    use factory_core::{
        BlueprintKind, NewRun, RiskTier, Turn, TurnRole, UsageMetrics, WorkerRegistration,
    };
    let f = Fixture::new();
    let db = Arc::new(SqliteStore::open(f.root.join("coordinator.db")).unwrap());
    let mut options = ServerOptions::new(f.config.clone(), db.clone(), f.root.join("runs"));
    options.bind = ([127, 0, 0, 1], 0).into();
    let handle = start_server(options).await.unwrap();
    // The capped worker must bill the coordinator relay, even when the CLI
    // exits unsuccessfully. 50,000 input tokens at $5 per million cost $0.25.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new().route(
        "/v1/messages",
        axum::routing::post(|headers: axum::http::HeaderMap| async move {
            assert_eq!(headers["x-api-key"], "fixture-provider-key");
            axum::Json(json!({
                "model": "claude-opus-5",
                "usage": { "input_tokens": 50_000, "output_tokens": 0 }
            }))
        }),
    );
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    connect(
        &db,
        &handle.state.secrets,
        AgentCli::Claude,
        Some(&upstream),
    );
    let url = format!("http://{}", handle.addr);
    let client = Client::new();
    db.register_worker(&WorkerRegistration {
        worker_id: "first".into(),
        build_id: None,
        label: "first".into(),
        os: "fixture".into(),
        arch: "fixture".into(),
        tags: vec![],
        t3_environment_id: None,
        max_concurrency: 2,
    })
    .unwrap();
    let mut runs = vec![];
    for spent in [0.75, 1.] {
        let mut run = NewRun::new(
            "factory",
            "budget fixture",
            BlueprintKind::Feature,
            RiskTier::T1,
            AgentCli::Claude,
        );
        run.max_attempts = 2;
        run.options.budget.max_budget_usd = Some(1.);
        run.options.execution.no_gate = true;
        db.enqueue(&run).unwrap();
        let lease = db.acquire_lease(run.run_id, "first", 30).unwrap().unwrap();
        let turn = Turn {
            account_id: None,
            turn_id: Uuid::new_v4(),
            role: TurnRole::Reviewer(factory_core::ReviewRole::Change),
            cli: AgentCli::Claude,
            model: "fixture".into(),
            effort: None,
            verdict: Some(factory_core::ReviewVerdict::Block),
            usage: UsageMetrics {
                cost_usd: spent,
                ..Default::default()
            },
        };
        let endpoint = format!("{url}/api/v1/runs/{}/turns", run.run_id);
        let finding = json!({"severity":"BLOCK","file":"value","line":1,"title":"fixture","detail":"fixture"});
        let body = json!({"lease":lease,"turn":turn,"findings":[finding]});
        for _ in 0..2 {
            let response = client.post(&endpoint).json(&body).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.json::<UsageMetrics>().await.unwrap().cost_usd,
                spent
            );
        }
        assert_eq!(
            db.findings(None, Some(run.run_id), None, 10).unwrap().len(),
            1
        );
        db.renew_lease(&lease, 1).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while db.get_run(run.run_id).unwrap().unwrap().status != RunStatus::Queued {
                db.reap_expired_leases().unwrap();
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            client
                .post(&endpoint)
                .json(&body)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        runs.push(run.run_id);
    }
    // The second worker has a fresh local database. Its real CLI must see exactly the remainder.
    script(
        &f._temp.path().join("bin/claude"),
        r#"case " $* " in *' --max-budget-usd 0.25 '*) ;; *) exit 22 ;; esac
cat >/dev/null
test "$ANTHROPIC_API_KEY" = "$FACTORY_PROXY_NONCE"
curl -fsS --noproxy '*' -H "x-api-key: $ANTHROPIC_API_KEY" -H 'Content-Type: application/json' \
    -d '{"model":"claude-opus-5","messages":[]}' "$ANTHROPIC_BASE_URL/v1/messages" >/dev/null
exit 1"#,
    );
    let mut worker = tokio::process::Command::from(f.cli(&[
        "worker",
        "--server",
        &url,
        "--worker-id",
        "second",
        "--poll-ms",
        "30",
    ]))
    .kill_on_drop(true)
    .spawn()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        for (&id, count) in runs.iter().zip([2, 1]) {
            loop {
                let record = db.get_run(id).unwrap().unwrap();
                if record.status.is_terminal() {
                    assert_eq!(record.attempts, 2);
                    let turns = db.turns(id).unwrap();
                    assert_eq!(turns.len(), count);
                    if count == 2 && (cfg!(target_os = "linux") || seatbelt_blocked()) {
                        // A capped run requires proxy-only egress. Both sandbox denials
                        // must leave the previous worker's spend intact.
                        let builder = turns.iter().find(|t| t.role == TurnRole::Builder).unwrap();
                        let log = f
                            .root
                            .join(format!("runs/factory-{id}/turn-{}.log", builder.turn_id));
                        let log = fs::read_to_string(log).unwrap();
                        assert!(log.contains("\"--max-budget-usd\", \"0.25\""), "{log}");
                        if cfg!(target_os = "linux") {
                            assert_eq!(record.status, RunStatus::InfraError);
                            assert!(log.contains("proxy-only egress"), "{log}");
                        } else {
                            assert_eq!(record.status, RunStatus::Error);
                            assert!(log.contains(SEATBELT_REJECTION), "{log}");
                        }
                        assert_eq!(record.usage.cost_usd, 0.75);
                    } else {
                        assert_eq!(record.status, RunStatus::BudgetExceeded);
                        assert_eq!(record.usage.cost_usd, 1.);
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
    })
    .await
    .unwrap();
    worker.kill().await.unwrap();
    handle.shutdown().await.unwrap();
    mock.abort();
}

#[test]
fn dispatcher_deduplicates_and_freezes_the_selected_issue() {
    let mut f = Fixture::new();
    f.config.repos.get_mut("factory").unwrap().risk_tier = factory_core::RiskTier::T1;
    fs::write(
        f.root.join("factory.toml"),
        toml::to_string(&f.config).unwrap(),
    )
    .unwrap();
    script(
        &f.executable.with_file_name("gh"),
        r#"if [ "$1" = api ]; then echo '[{"event":"labeled","id":4,"label":{"name":"approved"},"actor":{"id":9,"login":"owner"}}]'; exit; fi
echo '[{"number":14,"state":"OPEN","title":"Repeated order","body":"Repeat checkout after response loss","labels":[{"name":"approved"}],"url":"https://fixture.invalid/14"}]'"#,
    );
    let args = [
        "dispatch",
        "factory",
        "--approver",
        "owner",
        "--label",
        "approved",
        "--max-budget-usd",
        "2",
    ];
    let mut wrong = args;
    wrong[3] = "other";
    assert!(f.run(&wrong).contains("No new"));
    assert!(f.run(&args).contains("Queued"));
    assert!(f.run(&args).contains("No new"));
    let store = SqliteStore::open(f.root.join("state/factory.db")).unwrap();
    let runs = store.list_runs(None, None, 10, 0).unwrap();
    assert_eq!(runs.len(), 1);
    let request = &runs[0].request;
    assert!(!request.options.draft_pr);
    let issue = request.issue.as_ref().unwrap();
    assert_eq!(issue["number"], 14);
    assert_eq!(
        issue["approval"],
        json!({"actor":"owner","actor_id":9,"event_id":4})
    );
    assert_eq!(request.options.budget.max_budget_usd, Some(2.));
}

#[test]
fn discovery_replays_twice_without_touching_source() {
    if seatbelt_blocked() {
        return;
    }
    let f = Fixture::new();
    let before = git(&f.repo, &["show-ref"]);
    script(
        &f.config.factory.holdouts_dir.join("factory/qa.sh"),
        r#"[ "$FACTORY_QA_PLAN" = '{"seed":17}' ] || exit 3
echo 'checkout failed' > "$FACTORY_SYMPTOM_FILE"
exit 1"#,
    );
    let result = f.run(&[
        "qa",
        "factory",
        "--base",
        "HEAD",
        "--plan-json",
        r#"{"seed":17}"#,
    ]);
    assert!(result.contains("confirmed"), "{result}");
    assert_eq!(before, git(&f.repo, &["show-ref"]));
    assert_eq!(fs::read_dir(f.root.join("runs")).unwrap().count(), 2);
}

#[test]
fn protected_policy_and_mutants_apply_even_with_a_repository_hook() {
    if seatbelt_blocked() {
        return;
    }
    let f = Fixture::new();
    fs::write(f.repo.join(".factory-policy.json"),r#"{
      "version":1,"sources":["*.js"],"protected_tests":["*.test.cjs"],
      "mutations":[{"id":"boundary","path":"price.js","command":"node","from":"n >= 10","to":"n > 10"}]
    }"#).unwrap();
    fs::write(f.repo.join("price.js"), "module.exports = n => n > 10").unwrap();
    fs::write(
        f.repo.join("price.test.cjs"),
        "require('node:assert')(require('./price')(11))",
    )
    .unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-qm", "freeze weak test and policy"]);
    fs::write(f.repo.join("value"), "feature\n").unwrap();
    fs::write(f.repo.join("price.js"), "module.exports = n => n >= 10").unwrap();
    let verify = || f.cli(&["verify", "factory"]).output().unwrap();
    let weak = verify();
    assert!(!weak.status.success());
    assert!(
        String::from_utf8_lossy(&weak.stdout).contains("Survived"),
        "{weak:?}"
    );
    fs::write(
        f.repo.join("boundary.test.cjs"),
        "require('node:assert')(require('./price')(10))",
    )
    .unwrap();
    assert!(checked(verify()).contains("Killed"));
    fs::write(
        f.repo.join("view.js"),
        "import {useEffect as go} from 'react'",
    )
    .unwrap();
    let bad = verify();
    assert!(!bad.status.success() && String::from_utf8_lossy(&bad.stderr).contains("REACT_EFFECT"));
}

#[test]
fn supervised_issue_pins_content_and_preserves_risk() {
    let f = Fixture::new();
    script(
        &f.executable.with_file_name("gh"),
        r#"echo '{"number":14,"state":"OPEN","title":"Incorrect value","body":"Regression","labels":["approved"],"url":"https://fixture.invalid/issues/14"}'"#,
    );
    let args = [
        "run",
        "factory",
        "--issue",
        "14",
        "--issue-label",
        "approved",
        "--issue-path",
        "value",
        "--dry-run",
    ];
    let output = f.run(&args);
    let plan: Value = serde_json::from_str(output.split_once('\n').unwrap().1).unwrap();
    assert_eq!(plan["risk_tier"], "t2");
    assert_eq!(plan["blueprint"], "bugfix");
    assert_eq!(plan["issue"]["body"], "Regression");
    assert_eq!(plan["options"]["execution"]["full"], true);
    assert_eq!(plan["options"]["draft_pr"], false);
    let pinned: factory_verify::SupervisedIssue =
        serde_json::from_value(plan["issue"].clone()).unwrap();
    let repo = &f.config.repos["factory"];
    let deadline = pinned.supervision.deadline;
    assert!(!pinned.eligible(repo, &pinned.issue, deadline));
    for (field, value) in [
        ("state", serde_json::json!("CLOSED")),
        ("title", serde_json::json!("Different task")),
        ("body", serde_json::json!("Different scope")),
        ("labels", serde_json::json!([])),
        ("number", serde_json::json!(15)),
        ("url", serde_json::json!("https://fixture.invalid/pull/14")),
    ] {
        let mut live = plan["issue"].clone();
        live[field] = value;
        assert!(!pinned.eligible(repo, &serde_json::from_value(live).unwrap(), deadline - 1));
    }
    let permitted = || {
        let tree = git(&f.repo, &["write-tree"]);
        pinned.permits_tree(&f.repo, "HEAD", &tree).unwrap()
    };
    assert!(!permitted());
    fs::write(f.repo.join("value"), "updated").unwrap();
    git(&f.repo, &["add", "value"]);
    assert!(permitted());
    git(&f.repo, &["update-index", "--chmod=+x", "value"]);
    assert!(!permitted());
    git(&f.repo, &["update-index", "--chmod=-x", "value"]);
    fs::write(f.repo.join("extra"), "unexpected").unwrap();
    git(&f.repo, &["add", "extra"]);
    assert!(!permitted());
    git(&f.repo, &["rm", "-f", "extra", "value"]);
    assert!(!permitted());
    std::os::unix::fs::symlink("scripts/verify.sh", f.repo.join("value")).unwrap();
    git(&f.repo, &["add", "value"]);
    assert!(!permitted());
    for forbidden in ["../value", "scripts/verify.sh", "src/token.js", "value*"] {
        let mut invalid = args;
        invalid[7] = forbidden;
        assert!(!f.cli(&invalid).output().unwrap().status.success());
    }
    for flag in [
        "--no-gate",
        "--no-ui",
        "--skip-holdout",
        "--unsafe-no-sandbox",
        "--allow-config-edit",
    ] {
        assert!(!f.cli(&args).arg(flag).output().unwrap().status.success());
    }
}

#[test]
fn discovery_json_pairs_independent_evidence_and_rejects_flaky_observations() {
    if seatbelt_blocked() {
        return;
    }
    let f = Fixture::new();
    let script_path = f.config.factory.holdouts_dir.join("factory/qa.sh");
    script(
        &script_path,
        r#"printf '{}' > "$FACTORY_EVIDENCE_DIR/qa.json"
printf '%s' "$FACTORY_REPO_DIR" > "$FACTORY_SYMPTOM_FILE"
exit 1"#,
    );
    let result = f.run(&["qa", "factory", "--base", "HEAD", "--json"]);
    let report: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(report["status"], "flaky");
    assert!(report["intake"].is_null());
    let attempts = report["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_ne!(attempts[0]["id"], attempts[1]["id"]);
    for attempt in attempts {
        assert_eq!(attempt["evidence"][0]["filename"], "qa.json");
        assert_eq!(
            attempt["evidence"][0]["sha256"],
            factory_core::sha256(b"{}")
        );
        assert!(attempt.get("symptom").is_none());
    }
    script(&script_path, "exit 3");
    assert!(
        !f.cli(&["qa", "factory", "--base", "HEAD", "--json"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn protected_assessment_qualifies_only_the_pinned_local_draft() {
    let mut f = Fixture::new();
    let repo = f.config.repos.get_mut("factory").unwrap();
    repo.remote_pattern = Some("example/project".into());
    repo.security_globs = vec!["src/**".into()];
    fs::write(
        f.root.join("factory.toml"),
        toml::to_string(&f.config).unwrap(),
    )
    .unwrap();
    script(
        &f.executable.with_file_name("gh"),
        r#"echo '{"number":14,"state":"OPEN","title":"Incorrect value","body":"Regression","labels":["approved"],"url":"https://github.com/example/project/issues/14"}'"#,
    );
    fs::create_dir(f.repo.join("src")).unwrap();
    fs::write(f.repo.join("src/value.rs"), "fn value() {}").unwrap();
    fs::write(
        f.repo.join("feature-map.json"),
        r#"{"flows":[{"name":"health","paths":["src/**"],"checks":["smoke"]}]}"#,
    )
    .unwrap();
    fs::write(f.repo.join(".factory-policy.json"),json!({
        "version":1,"suite":"fixture-v1","verifier_key":"00".repeat(32),"required":["smoke"],
        "journeys":[{"id":"smoke","flow":"health","profiles":["linux"],"entries":["http"],"variants":["ok"]}]
    }).to_string()).unwrap();
    git(&f.repo, &["add", "."]);
    git(&f.repo, &["commit", "-qm", "policy"]);
    let base = git(&f.repo, &["rev-parse", "HEAD"]);
    let assess = [
        "assess",
        "factory",
        "--base",
        &base,
        "--path",
        "src/value.rs",
        "--path",
        "tests/value.rs",
        "--issue",
        "14",
        "--label",
        "approved",
    ];
    let policy: Value = serde_json::from_str(&f.run(&assess)).unwrap();
    assert_eq!(policy["automatic"], false);
    assert_eq!(policy["route"], "security_review");
    let digest = policy["approval"].as_str().unwrap();
    let args = [
        "run",
        "factory",
        "--issue",
        "14",
        "--issue-label",
        "approved",
        "--issue-path",
        "src/value.rs",
        "--issue-path",
        "tests/value.rs",
        "--dry-run",
        "--draft-pr",
        "--approve-scope",
        digest,
    ];
    let output = f.run(&args);
    let plan: Value = serde_json::from_str(output.split_once('\n').unwrap().1).unwrap();
    assert_eq!(plan["options"]["execution"]["base"], base);
    assert_eq!(plan["issue"]["supervision"]["approval"]["digest"], digest);
    assert!(!f.root.join("state/supervision").exists());
    assert!(!f.cli(&args[..12]).output().unwrap().status.success());
    git(&f.repo, &["commit", "--allow-empty", "-qm", "advance"]);
    for cmd in [&assess[..], &args[..]] {
        assert!(!f.cli(cmd).output().unwrap().status.success());
    }
}

#[test]
fn automation_pause_survives_restart_and_resume_is_idempotent() {
    let f = Fixture::new();
    for (command, paused) in [
        ("status", false),
        ("pause", true),
        ("pause", true),
        ("status", true),
        ("resume", false),
        ("resume", false),
        ("status", false),
    ] {
        let state: Value = serde_json::from_str(&f.run(&["automation", command])).unwrap();
        assert_eq!(state["paused"], paused);
        if paused {
            let result = f
                .cli(&["qa", "factory", "--base", "HEAD"])
                .output()
                .unwrap();
            assert!(!result.status.success());
            assert!(String::from_utf8_lossy(&result.stderr).contains("automation paused"));
        }
    }
    let report: Value = serde_json::from_str(&f.run(&["qualify", "factory"])).unwrap();
    assert_eq!(report["consecutive"], 0);
    assert_eq!(report["publication_authorized"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn draft_survives_worker_loss_after_push_and_after_request() {
    if seatbelt_blocked() {
        return;
    }
    for (after_request, uncertain) in [(false, false), (true, false), (true, true)] {
        let first = Fixture::new();
        let next = Fixture::new();
        let bare = first.root.join("remote.git");
        git(
            &first.repo,
            &["clone", "--bare", ".", bare.to_str().unwrap()],
        );
        let requests = bare.join("requests");
        let ready = bare.join("ready");
        if !after_request {
            script(&bare.join("hooks/post-receive"), "touch ready; sleep 4");
        }
        for f in [&first, &next] {
            git(
                &f.repo,
                &["remote", "set-url", "origin", bare.to_str().unwrap()],
            );
            fs::write(
                f.root.join("factory.local.toml"),
                format!(
                    "[repos.factory]\npath = {}\n",
                    serde_json::to_string(&f.repo).unwrap()
                ),
            )
            .unwrap();
            script(
                &f._temp.path().join("bin/gh"),
                &format!(
                    r#"
remote='{}'
case "$*" in
'pr create --draft '*)
echo request >> "$remote/requests"
{}
echo https://fixture.invalid/pull/1 ;;
'pr list '*)
if ! test -f "$remote/requests"; then echo '[]'; exit 0; fi
branch=$(git for-each-ref --format='%(refname:short)' refs/heads/factory | head -1)
echo "[{{\"headRefName\":\"$branch\",\"baseRefName\":\"main\",\"headRefOid\":\"$(git rev-parse "$branch")\",\"isCrossRepository\":false,\"isDraft\":true,\"state\":\"OPEN\",\"url\":\"https://fixture.invalid/pull/1\"}}]" ;;
*) exit 1;; esac"#,
                    bare.display(),
                    if after_request {
                        "touch \"$remote/ready\"; sleep 4"
                    } else {
                        ":"
                    }
                ),
            );
        }
        if uncertain {
            script(
                &next._temp.path().join("bin/gh"),
                r#"case "$*" in 'pr list '*) echo '[]';; *) exit 1;; esac"#,
            );
        }
        script(&next._temp.path().join("bin/codex"), "exit 72");
        let db = Arc::new(SqliteStore::open(first.root.join("coordinator.db")).unwrap());
        let token = Uuid::new_v4().to_string();
        let mut opts = ServerOptions::new(
            first.config.clone(),
            db.clone(),
            first.root.join("coordinator-runs"),
        );
        opts.bind = "127.0.0.1:0".parse().unwrap();
        opts.server_token = Some(token.clone());
        opts.poll_provider_limits = false;
        let handle = start_server(opts).await.unwrap();
        for provider in [AgentCli::Codex, AgentCli::Claude] {
            connect(&db, &handle.state.secrets, provider, None);
        }
        let url = format!("http://{}", handle.addr);
        let mut run = factory_core::NewRun::new(
            "factory",
            "change value",
            factory_core::BlueprintKind::Feature,
            first.config.repos["factory"].risk_tier,
            AgentCli::Codex,
        );
        run.max_attempts = 2;
        run.options.draft_pr = true;
        run.required_tags
            .push(factory_core::DELIVERY_CAPABILITY.into());
        let id = run.run_id;
        db.enqueue(&run).unwrap();
        let start = |f: &Fixture, name: &str| {
            tokio::process::Command::from(f.cli(&[
                "worker",
                "--server",
                &url,
                "--worker-id",
                name,
                "--poll-ms",
                "50",
            ]))
            .env("FACTORY_SERVER_TOKEN", &token)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
        };
        for (f, name) in [(&first, "first"), (&next, "next")] {
            let mut child = start(f, name);
            tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    assert!(child.try_wait().unwrap().is_none());
                    db.reap_expired_leases().unwrap();
                    let record = db.get_run(id).unwrap().unwrap();
                    if record.status.is_terminal() {
                        if uncertain {
                            assert_eq!(name, "next");
                            assert_eq!(record.status, RunStatus::InfraError);
                            assert!(
                                db.events(id)
                                    .unwrap()
                                    .iter()
                                    .any(|e| e.message.contains("draft request outcome uncertain"))
                            );
                            break;
                        }
                        assert_eq!(
                            record.status,
                            RunStatus::Pass,
                            "{:?}",
                            db.events(id).unwrap()
                        );
                        assert_eq!(name, "next");
                        assert_eq!(record.attempts, 2);
                        assert_eq!(
                            record.proof_packet.unwrap().pr_url.as_deref(),
                            Some("https://fixture.invalid/pull/1")
                        );
                        break;
                    }
                    if name == "first" && ready.exists() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{:?}", db.events(id).unwrap()));
            child.kill().await.unwrap();
        }
        assert_eq!(fs::read_to_string(requests).unwrap(), "request\n");
    }
}
