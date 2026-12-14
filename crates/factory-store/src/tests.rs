use super::*;
use std::{
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
};
use tempfile::{TempDir, tempdir};

struct Fixture {
    _dir: TempDir,
    path: PathBuf,
    store: SqliteStore,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let store = SqliteStore::open(&path).unwrap();
        Self {
            _dir: dir,
            path,
            store,
        }
    }
    fn claimed(&self) -> (NewRun, Lease) {
        let run = new_run("factory");
        self.store.enqueue(&run).unwrap();
        self.store.register_worker(&worker("w", 2)).unwrap();
        let lease = self
            .store
            .acquire_lease(run.run_id, "w", 90)
            .unwrap()
            .unwrap();
        (run, lease)
    }
    fn expire(&self, lease: &Lease) {
        self.store
            .connection()
            .unwrap()
            .execute(
                "UPDATE leases
                SET acquired_at=unixepoch()-100, expires_at=unixepoch()
                WHERE token=?",
                [lease.token.to_string()],
            )
            .unwrap();
    }
}

fn new_run(repo: &str) -> NewRun {
    NewRun::new(
        repo,
        "fix build",
        BlueprintKind::Bugfix,
        RiskTier::T1,
        AgentCli::Codex,
    )
}
fn worker(id: &str, capacity: u32) -> WorkerRegistration {
    WorkerRegistration {
        worker_id: id.into(),
        build_id: None,
        label: id.into(),
        os: "linux".into(),
        arch: "arm64".into(),
        tags: vec!["rust".into(), "os:linux".into()],
        t3_environment_id: None,
        max_concurrency: capacity,
    }
}
fn turn(role: TurnRole) -> Turn {
    Turn {
        account_id: None,
        turn_id: Uuid::new_v4(),
        role,
        cli: AgentCli::Claude,
        model: "test".into(),
        effort: Some("high".into()),
        verdict: None,
        usage: UsageMetrics {
            cost_usd: 0.25,
            input_tokens: 40,
            cached_input_tokens: 30,
            output_tokens: 5,
        },
    }
}
fn finding() -> StructuredFinding {
    StructuredFinding {
        severity: FindingSeverity::Block,
        file: "src/lib.rs".into(),
        line: 10,
        title: "missing validation".into(),
        detail: "check input".into(),
    }
}
fn proof(run: &NewRun, status: RunStatus) -> ProofPacket {
    serde_json::from_value(serde_json::json!({
        "run_id":run.run_id,"repo":run.repo,"blueprint":run.blueprint,"risk_tier":run.risk_tier,"status":status,
        "branch":"fix","base_sha":"base","verified_tree_sha":"tree","commit_sha":"commit","pr_url":null,
        "repro":{"required":true,"base_failed":true,"patched_passed":true,"test_command":"cargo test","excerpt":null},
        "verify":{"ok":true,"mode":"strict","tamper_ok":true,"secrets_ok":true,"steps":[{"name":"unit","ok":true,"duration_ms":2,"exit_code":0}]},
        "holdout":{"ok":true,"skipped":false,"infra_error":false,"status":"PASS","duration_ms":10,"symptom_summary":null,"evidence":[]},
        "review":{"ok":true,"results":[]},"cost":{"total_usd":0.0,"input_tokens":0,"output_tokens":0,"budget_usd":null},"diff_stat":"+3"
    })).unwrap()
}

#[test]
fn pragmas_persistence_and_rejection_of_unrecognized_databases() {
    let f = Fixture::new();
    let db = f.store.connection().unwrap();
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    for (pragma, expected) in [("PRAGMA foreign_keys", 1), ("PRAGMA busy_timeout", 5000)] {
        assert_eq!(
            db.query_row(pragma, [], |r| r.get::<_, u64>(0)).unwrap(),
            expected
        );
    }
    drop(db);
    let mut run = new_run("factory");
    run.issue = Some(serde_json::json!({"number":7}));
    run.options.budget.max_budget_usd = Some(2.0);
    f.store.enqueue(&run).unwrap();
    let reopened = SqliteStore::open(&f.path).unwrap();
    assert_eq!(reopened.get_run(run.run_id).unwrap().unwrap().request, run);
    let other = f.path.with_extension("foreign");
    let db = Connection::open(&other).unwrap();
    db.execute("CREATE TABLE foreign_data(value TEXT)", [])
        .unwrap();
    assert!(SqliteStore::open(&other).is_err());
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table'",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        1
    );
}

#[test]
fn worker_build_id_migrates_existing_rows_and_persists_registration_updates() {
    let f = Fixture::new();
    f.store
        .connection()
        .unwrap()
        .execute_batch(
            "ALTER TABLE workers DROP COLUMN build_id;
             INSERT INTO workers(worker_id, label, os, arch, tags_json, max_concurrency, last_heartbeat_at)
             VALUES('w', 'legacy worker', 'linux', 'arm64', '[]', 1, unixepoch());",
        )
        .unwrap();
    let migrated = SqliteStore::open(&f.path).unwrap();
    let workers = migrated.workers(90, 270).unwrap();
    assert_eq!(workers[0].registration.label, "legacy worker");
    assert_eq!(workers[0].registration.build_id, None);

    let mut registration = worker("w", 1);
    for build_id in [Some("0123456789"), Some("0123456abc"), None] {
        registration.build_id = build_id.map(str::to_owned);
        migrated.register_worker(&registration).unwrap();
        let reopened = SqliteStore::open(&f.path).unwrap();
        let workers = reopened.workers(90, 270).unwrap();
        assert_eq!(workers.len(), 1);
        assert_eq!(workers[0].registration, registration);
    }
}

#[test]
fn limits_ignore_legacy_worker_samples_and_retain_budgets_and_burn() {
    let f = Fixture::new();
    let (run, lease) = f.claimed();
    f.store
        .connection()
        .unwrap()
        .execute_batch(
            "ALTER TABLE workers ADD COLUMN accounts_json TEXT;
             ALTER TABLE workers ADD COLUMN accounts_sampled_at INTEGER;
             ALTER TABLE workers ADD COLUMN plan_limits_json TEXT;
             ALTER TABLE workers ADD COLUMN plan_limits_sampled_at INTEGER;
             UPDATE workers SET accounts_json='old data', accounts_sampled_at=unixepoch(),
                plan_limits_json='old data', plan_limits_sampled_at=unixepoch();",
        )
        .unwrap();
    let store = SqliteStore::open(&f.path).unwrap();
    store.heartbeat("w", None).unwrap();
    assert_eq!(store.workers(90, 270).unwrap().len(), 1);
    assert!(store.get_limits().unwrap().provider_instances.is_empty());
    for id in ["blue", "green"] {
        store
            .upsert_provider_instance(&provider_record(
                id,
                AgentCli::Codex,
                AccountKind::OAuth,
                1,
                10,
            ))
            .unwrap();
    }
    let mut turn = turn(TurnRole::Builder);
    turn.usage.cost_usd = 2.0;
    store.record_turn(&lease, &turn, &[]).unwrap();
    store
        .connection()
        .unwrap()
        .execute("UPDATE turns SET created_at=unixepoch()-2*86400", [])
        .unwrap();
    let limits = serde_json::to_value(store.get_limits().unwrap()).unwrap();
    assert_eq!(limits["managed_only"], true);
    assert!(limits.get("providers").is_none());
    assert!(limits.get("workers").is_none());
    let instances = limits["provider_instances"].as_array().unwrap();
    assert_eq!(instances.len(), 2);
    assert!(
        instances
            .iter()
            .all(|instance| instance.get("plan_limits").is_none()
                && instance.get("rate_limits").is_none())
    );
    assert_eq!(limits["active_runs"][0]["run_id"], run.run_id.to_string());
    assert_eq!(limits["active_runs"][0]["spent_usd"], 2.0);
    assert!(limits["active_runs"][0]["cap_usd"].is_null());
    assert_eq!(limits["burn"]["cost_24h_usd"], 0.0);
    assert_eq!(limits["burn"]["cost_7d_usd"], 2.0);
    f.expire(&lease);
    assert!(store.get_limits().unwrap().active_runs.is_empty());
}

#[test]
fn usage_migrates_legacy_turns_and_keeps_worker_attribution_across_retries() {
    let f = Fixture::new();
    let mut run = new_run("fixture");
    run.max_attempts = 2;
    f.store.enqueue(&run).unwrap();
    f.store.register_worker(&worker("first", 1)).unwrap();
    let first = f
        .store
        .acquire_lease(run.run_id, "first", 90)
        .unwrap()
        .unwrap();
    let mut legacy = turn(TurnRole::Builder);
    legacy.usage.cached_input_tokens = 0;
    f.store.record_turn(&first, &legacy, &[]).unwrap();
    f.store
        .connection()
        .unwrap()
        .execute_batch(
            "ALTER TABLE turns DROP COLUMN cached_input_tokens;
         ALTER TABLE turns DROP COLUMN worker_id;
         ALTER TABLE turns DROP COLUMN account_id;
         ALTER TABLE runs DROP COLUMN cached_input_tokens;
         DROP TABLE transcript_usage;
         UPDATE turns SET created_at = unixepoch() - 91 * 86400;",
        )
        .unwrap();

    let store = SqliteStore::open(&f.path).unwrap();
    assert_eq!(store.turns(run.run_id).unwrap(), [legacy.clone()]);
    for (id, cli) in [("primary", AgentCli::Claude), ("other", AgentCli::Codex)] {
        store
            .upsert_provider_instance(&provider_record(id, cli, AccountKind::OAuth, 1, 10))
            .unwrap();
    }
    let mut recent = turn(TurnRole::Builder);
    recent.account_id = Some("coord:primary".into());
    for _ in 0..2 {
        store.record_turn(&first, &recent, &[]).unwrap();
    }
    let mut invalid = turn(TurnRole::Builder);
    invalid.usage.cached_input_tokens = 41;
    assert!(store.record_turn(&first, &invalid, &[]).is_err());
    f.expire(&first);
    assert_eq!(store.reap_expired_leases().unwrap(), 1);
    store.register_worker(&worker("second", 1)).unwrap();
    let second = store
        .acquire_lease(run.run_id, "second", 90)
        .unwrap()
        .unwrap();
    let mut other = turn(TurnRole::Builder);
    other.cli = AgentCli::Codex;
    other.account_id = Some("coord:other".into());
    store.record_turn(&second, &other, &[]).unwrap();
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE turns SET created_at = unixepoch() - 8 * 86400 WHERE turn_id = ?",
            [recent.turn_id.to_string()],
        )
        .unwrap();
    store
        .complete_run(&second, RunStatus::NoChanges, None)
        .unwrap();
    let now: i64 = store
        .connection()
        .unwrap()
        .query_row("SELECT unixepoch()", [], |r| r.get(0))
        .unwrap();
    for (t, worker_id, ts, sha) in [
        (&legacy, "", now - 91 * 86400, "a".repeat(64)),
        (&recent, "first", now - 8 * 86400, "b".repeat(64)),
        (&other, "second", now, "c".repeat(64)),
    ] {
        assert!(
            store
                .upsert_transcript_usage(&crate::TranscriptUsageRecord {
                    turn_id: t.turn_id,
                    run_id: run.run_id,
                    repo: "factory".into(),
                    worker_id: worker_id.into(),
                    cli: t.cli,
                    model: t.model.clone(),
                    effort: t.effort.clone(),
                    reported_cost_usd: None,
                    cache_creation_1h_tokens: 0,
                    speed: None,
                    cost_usd: t.usage.cost_usd,
                    cache_savings_usd: 0.0,
                    fast_usd: 0.0,
                    ultrafast_usd: 0.0,
                    input_tokens: t.usage.input_tokens,
                    cached_input_tokens: t.usage.cached_input_tokens,
                    cache_write_tokens: 0,
                    output_tokens: t.usage.output_tokens,
                    transcript_sha256: sha,
                    created_at: Some(ts),
                })
                .unwrap()
        );
    }
    // Upgrade existing transcript rows without treating estimated cost as a provider bill.
    store
        .connection()
        .unwrap()
        .execute_batch(
            "ALTER TABLE transcript_usage DROP COLUMN reported_cost_usd;
         ALTER TABLE transcript_usage DROP COLUMN cache_creation_1h_tokens;
         ALTER TABLE transcript_usage DROP COLUMN speed;",
        )
        .unwrap();
    drop(store);

    let reopened = SqliteStore::open(&f.path).unwrap();
    let legacy_rows: i64 = reopened
        .connection()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM transcript_usage
         WHERE reported_cost_usd IS NULL AND cache_creation_1h_tokens=0 AND speed IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy_rows, 3);
    assert_eq!(
        reopened
            .get_run(run.run_id)
            .unwrap()
            .unwrap()
            .usage
            .cached_input_tokens,
        60
    );
    for (window, count, step) in [
        (UsageWindow::Day, 1, 3600),
        (UsageWindow::Week, 1, 86400),
        (UsageWindow::Month, 2, 86400),
        (UsageWindow::Quarter, 2, 86400),
        (UsageWindow::All, 2, 86400),
    ] {
        let usage = reopened.get_usage(window).unwrap();
        assert_eq!(usage.bucket_seconds, step);
        assert_eq!(usage.totals.run_count, 1);
        assert_eq!(usage.totals.turn_count, count);
        assert_eq!(
            usage
                .buckets
                .iter()
                .map(|b| b.totals.turn_count)
                .sum::<u64>(),
            count
        );
        assert!(usage.buckets.iter().all(|b| b.start_at % step == 0));
    }

    let daily = reopened.get_usage(UsageWindow::Day).unwrap();
    assert!(
        daily
            .buckets
            .iter()
            .any(|bucket| bucket.totals.turn_count == 0)
    );
    assert_eq!(daily.breakdowns.worker[0].name.as_deref(), Some("second"));
    let all = reopened.get_usage(UsageWindow::All).unwrap();
    assert_eq!(all.breakdowns.account.len(), 2);
    assert_eq!(all.accounts[0].account_id, "claude:coord:primary");
    assert_eq!(all.accounts[1].account_id, "codex:coord:other");
    let historical = reopened
        .get_account_usage(
            UsageWindow::All,
            &AgentCli::ALL,
            Some("claude:unattributed"),
        )
        .unwrap();
    assert_eq!(historical.totals.turn_count, 0);
    assert!(historical.breakdowns.worker.is_empty());
    assert_eq!(reopened.turns(run.run_id).unwrap().len(), 3);
    assert!(
        reopened
            .transcript_usage_sha(legacy.turn_id)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        (
            all.totals.input_tokens,
            all.totals.cached_input_tokens,
            all.totals.output_tokens
        ),
        (80, 60, 10)
    );
    assert_eq!(all.totals.cache_hit_rate_pct, 75.0);
    assert_eq!(all.totals.total_usd, 0.5);
    let workers: Vec<_> = all
        .breakdowns
        .worker
        .iter()
        .map(|row| (row.name.as_deref(), row.totals.turn_count))
        .collect();
    assert_eq!(workers, [(Some("first"), 1), (Some("second"), 1)]);
    assert_eq!(
        all.breakdowns.model.len(),
        2,
        "same model name across providers"
    );
    // Unknown models also need separate series for each provider.
    reopened.connection().unwrap().execute(
        "UPDATE transcript_usage SET model = CASE cli WHEN 'claude' THEN ' UnKnOwN ' ELSE '' END",
        [],
    ).unwrap();
    let unknown = reopened.get_usage(UsageWindow::All).unwrap();
    let series: Vec<_> = unknown
        .breakdowns
        .model
        .iter()
        .map(|model| {
            assert!(model.name.is_none());
            assert_eq!(model.buckets.len(), 1);
            (model.provider.as_deref(), model.buckets[0].start_at)
        })
        .collect();
    assert_eq!(
        series,
        [
            (Some("claude"), all.buckets[0].start_at),
            (Some("codex"), all.buckets[1].start_at),
        ]
    );
}

#[test]
fn legacy_account_sources_cannot_be_recorded_or_counted_as_managed_usage() {
    let f = Fixture::new();
    let (run, lease) = f.claimed();
    f.store
        .upsert_provider_instance(&provider_record(
            "blue",
            AgentCli::Claude,
            AccountKind::OAuth,
            1,
            10,
        ))
        .unwrap();
    let mut t = turn(TurnRole::Builder);
    for id in ["pool:blue", "ambient:acct_0123456789abcdef", "default"] {
        t.turn_id = Uuid::new_v4();
        t.account_id = Some(id.into());
        assert!(matches!(
            f.store.record_turn(&lease, &t, &[]),
            Err(StoreError::Invalid("invalid turn account ID"))
        ));
        // Simulate a row persisted by an older binary.
        t.account_id = None;
        f.store.record_turn(&lease, &t, &[]).unwrap();
        f.store
            .connection()
            .unwrap()
            .execute(
                "UPDATE turns SET account_id=? WHERE turn_id=?",
                [id, &t.turn_id.to_string()],
            )
            .unwrap();
    }
    f.store.connection().unwrap().execute(
        "INSERT INTO transcript_usage(turn_id, run_id, repo, worker_id, cli, model, cost_usd, input_tokens, transcript_sha256)
         SELECT turn_id, run_id, ?, worker_id, cli, model, cost_usd, input_tokens, 'old' FROM turns",
        [&run.repo],
    ).unwrap();
    let report = f.store.get_usage(UsageWindow::All).unwrap();
    assert!(report.accounts.is_empty());
    assert!(report.buckets.is_empty());
    assert_eq!(report.totals.turn_count, 0);
    assert_eq!(f.store.turns(run.run_id).unwrap().len(), 3);
    assert_eq!(
        f.store.get_run(run.run_id).unwrap().unwrap().usage.cost_usd,
        0.75
    );
}

#[test]
fn account_usage_preserves_credential_choice_through_retries_renames_and_rescans() {
    let f = Fixture::new();
    let (run, lease) = f.claimed();
    let store = &f.store;
    let hour: i64 = store
        .connection()
        .unwrap()
        .query_row("SELECT unixepoch() / 3600 * 3600", [], |r| r.get(0))
        .unwrap();
    let mut record = provider_record("blue", AgentCli::Claude, AccountKind::OAuth, 1, 10);
    store.upsert_provider_instance(&record).unwrap();
    let mut other = record.clone();
    other.id = "green".into(); // Identical labels must not merge accounts.
    store.upsert_provider_instance(&other).unwrap();
    store
        .upsert_provider_instance(&provider_record(
            "red",
            AgentCli::Codex,
            AccountKind::OAuth,
            1,
            10,
        ))
        .unwrap();
    for (id, n) in [
        ("coord:blue", 1),
        ("coord:green", 2),
        ("coord:blue", 3),
        ("coord:red", 4), // Same ID, wrong provider.
    ] {
        let mut t = turn(TurnRole::Builder);
        t.account_id = Some(id.into());
        t.usage.input_tokens = n * 100;
        t.usage.cost_usd = n as f64;
        store.record_turn(&lease, &t, &[]).unwrap();
        store.record_turn(&lease, &t, &[]).unwrap();
        let mut conflict = t.clone();
        conflict.account_id = Some("coord:different".into());
        assert!(store.record_turn(&lease, &conflict, &[]).is_err());
        let mut usage = TranscriptUsageRecord {
            turn_id: t.turn_id,
            run_id: run.run_id,
            repo: run.repo.clone(),
            worker_id: lease.worker_id.clone(),
            cli: t.cli,
            model: t.model.clone(),
            effort: t.effort.clone(),
            input_tokens: t.usage.input_tokens,
            cached_input_tokens: 30,
            output_tokens: 5,
            cache_write_tokens: 7,
            reported_cost_usd: None,
            cache_creation_1h_tokens: 0,
            speed: None,
            cost_usd: t.usage.cost_usd,
            cache_savings_usd: 0.5,
            fast_usd: 0.0,
            ultrafast_usd: 0.0,
            transcript_sha256: "a".repeat(64),
            created_at: Some(hour - if n == 1 { 3 * 3600 } else { 3600 }),
        };
        assert!(store.upsert_transcript_usage(&usage).unwrap());
        usage.transcript_sha256 = "b".repeat(64);
        usage.worker_id = "later-worker".into();
        assert!(store.upsert_transcript_usage(&usage).unwrap());
        assert!(!store.upsert_transcript_usage(&usage).unwrap());
        if n == 3 {
            // Repricing a speed tier alone must refresh the cached transcript.
            usage.fast_usd = 0.75;
            assert!(store.upsert_transcript_usage(&usage).unwrap());
            usage.ultrafast_usd = 1.25;
            assert!(store.upsert_transcript_usage(&usage).unwrap());
            assert!(!store.upsert_transcript_usage(&usage).unwrap());

            // A richer parser can recover metadata without changing SHA or budget.
            usage.reported_cost_usd = Some(0.42);
            assert!(store.upsert_transcript_usage(&usage).unwrap());
            usage.cache_creation_1h_tokens = 3;
            assert!(store.upsert_transcript_usage(&usage).unwrap());
            usage.speed = Some("fast".to_owned());
            assert!(store.upsert_transcript_usage(&usage).unwrap());
            assert!(!store.upsert_transcript_usage(&usage).unwrap());
            let raw: (f64, u64, String, f64) = store
                .connection()
                .unwrap()
                .query_row(
                    "SELECT reported_cost_usd, cache_creation_1h_tokens, speed, turns.cost_usd
                 FROM transcript_usage JOIN turns USING (turn_id) WHERE turn_id=?",
                    [t.turn_id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .unwrap();
            assert_eq!(raw, (0.42, 3, "fast".into(), t.usage.cost_usd));
            assert_eq!(
                store.get_run(run.run_id).unwrap().unwrap().usage.cost_usd,
                6.0
            );
        }
    }
    let mut invalid = turn(TurnRole::Builder);
    invalid.account_id = Some("coord:/home/user/key".into());
    assert!(store.record_turn(&lease, &invalid, &[]).is_err());
    let report = store.get_usage(UsageWindow::Day).unwrap();
    assert_eq!(report.totals.run_count, 1);
    assert_eq!(serde_json::to_value(&report).unwrap()["managed_only"], true);
    assert_eq!(report.totals.total_usd, 6.0);
    assert_eq!(report.breakdowns.account.len(), 2);
    assert_eq!(report.accounts.len(), 2);
    assert_eq!(report.accounts[0].name, report.accounts[1].name);
    assert_eq!(report.breakdowns.worker[0].name.as_deref(), Some("w"));
    let models = &report.breakdowns.model;
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].totals.run_count, 1); // One run spans both occupied hours.
    assert_eq!(models[0].buckets.len(), 2);
    assert_eq!(models[0].buckets[1].totals.turn_count, 2);
    assert_eq!(models[0].buckets[1].totals.total_usd, 5.0);
    let wire = serde_json::to_value(&report.breakdowns).unwrap();
    for dimension in ["provider", "worker", "repo", "account"] {
        assert!(wire[dimension][0].get("buckets").is_none());
    }
    assert_eq!(wire["model"][0]["buckets"][1]["fast_usd"], 0.75);
    assert_eq!(wire["model"][0]["buckets"][1]["ultrafast_usd"], 1.25);
    // Match the original worker, even after a rescan on a different machine.
    for (ids, usd, accounts) in [
        (vec![], 0.0, 0),
        (vec!["later-worker"], 0.0, 0),
        (vec!["w"], 6.0, 2),
    ] {
        let environments = ids.into_iter().map(String::from).collect::<Vec<_>>();
        let scoped = store
            .get_scoped_usage(UsageWindow::Day, &AgentCli::ALL, None, Some(&environments))
            .unwrap();
        assert_eq!(scoped.totals.total_usd, usd);
        assert_eq!(scoped.accounts.len(), accounts);
        assert_eq!(scoped.breakdowns.account.len(), accounts);
        assert_eq!(
            scoped
                .breakdowns
                .model
                .iter()
                .flat_map(|m| &m.buckets)
                .map(|b| b.totals.total_usd)
                .sum::<f64>(),
            usd
        );
        assert_eq!(
            scoped
                .buckets
                .iter()
                .map(|b| b.totals.total_usd)
                .sum::<f64>(),
            usd
        );
    }
    let excluded = store
        .get_scoped_usage(
            UsageWindow::Day,
            &[AgentCli::Claude],
            Some("claude:pool:blue:w"),
            Some(&["w".into()]),
        )
        .unwrap();
    assert_eq!(excluded.totals.turn_count, 0);
    assert_eq!(excluded.accounts.len(), 2);
    record.label = "New label".into();
    store.upsert_provider_instance(&record).unwrap();
    let selected = store
        .get_account_usage(
            UsageWindow::Day,
            &[AgentCli::Claude],
            Some("claude:coord:blue"),
        )
        .unwrap();
    assert_eq!(selected.accounts.len(), 2);
    assert_eq!(selected.breakdowns.account.len(), 1);
    assert_eq!(
        selected.breakdowns.account[0].name.as_deref(),
        Some("New label")
    );
    assert_eq!(selected.totals.run_count, 1);
    assert_eq!(selected.totals.turn_count, 2);
    assert_eq!(selected.totals.input_tokens, 400);
    assert_eq!(selected.totals.output_tokens, 10);
    assert_eq!(selected.totals.cache_savings_usd, 1.0);
    assert_eq!(selected.breakdowns.model[0].totals.total_usd, 4.0);
    let series = &selected.breakdowns.model[0].buckets;
    assert_eq!(series.len(), 2);
    assert_eq!(series[0].start_at, hour - 3 * 3600);
    assert_eq!(series[1].start_at, hour - 3600);
    assert_eq!(series[1].totals.input_tokens, 300);
    assert_eq!(series[1].totals.output_tokens, 5);
    assert_eq!(series[1].totals.cache_hit_rate_pct, 10.0);
    assert_eq!(series[1].totals.total_usd, 3.0);
    assert_eq!(selected.totals.fast_usd, 0.75);
    assert_eq!(selected.totals.ultrafast_usd, 1.25);
    assert_eq!(
        selected
            .buckets
            .iter()
            .map(|b| b
                .tokens_by_provider
                .get("claude")
                .copied()
                .unwrap_or_default())
            .sum::<u64>(),
        410
    );
    assert_eq!(
        selected
            .buckets
            .iter()
            .map(|b| b.totals.total_usd)
            .sum::<f64>(),
        4.0
    );
    let patch = ProviderInstancePatch {
        display_name: Some("Work".into()),
        accent_color: Some("#2563eb".into()),
        ..Default::default()
    };
    store.update_provider_instance("blue", &patch).unwrap();
    let renamed = store.get_usage(UsageWindow::Day).unwrap();
    assert_eq!(renamed.accounts[0].name.as_deref(), Some("Work"));
    assert_eq!(renamed.accounts[1].name, report.accounts[1].name);
    assert_eq!(renamed.breakdowns.account[0].name.as_deref(), Some("Work"));
    assert_eq!(renamed.accounts[0].accent_color, patch.accent_color);
    assert_eq!(
        renamed.breakdowns.account[0].accent_color,
        patch.accent_color
    );
    assert!(renamed.accounts[1].accent_color.is_none());
    assert!(renamed.breakdowns.provider[0].accent_color.is_none());
    assert_eq!(renamed.accounts[0].account_id, "claude:coord:blue");
    assert_eq!(renamed.totals.total_usd, report.totals.total_usd);
    store.delete_provider_instance("blue").unwrap();
    let deleted = store.get_usage(UsageWindow::Day).unwrap();
    assert_eq!(deleted.accounts.len(), 1);
    assert_eq!(deleted.accounts[0].account_id, "claude:coord:green");
    assert_eq!(deleted.totals.total_usd, 2.0);
    assert_eq!(store.turns(run.run_id).unwrap().len(), 4);
    assert_eq!(
        store.get_run(run.run_id).unwrap().unwrap().usage.cost_usd,
        10.0
    );
}

#[test]
fn worker_resources_migrate_and_retain_the_latest_sample() {
    let f = Fixture::new();
    f.store.register_worker(&worker("w", 1)).unwrap();
    f.store
        .connection()
        .unwrap()
        .execute_batch(
            "ALTER TABLE workers DROP COLUMN resources_json;
            ALTER TABLE workers DROP COLUMN claim_tags_json;
            ALTER TABLE workers DROP COLUMN accepts_pull;",
        )
        .unwrap();
    let migrated = SqliteStore::open(&f.path).unwrap();
    assert_eq!(migrated.workers(90, 270).unwrap()[0].resources, None);

    let sample = WorkerResources {
        cpu_cores: 8,
        cpu_usage_pct: None,
        mem_used_bytes: 1024,
        mem_total_bytes: 8192,
        disk_free_bytes: 4096,
        disk_total_bytes: 32768,
    };
    migrated.heartbeat("w", Some(&sample)).unwrap();
    let reopened = SqliteStore::open(&f.path).unwrap();
    assert_eq!(
        reopened.workers(90, 270).unwrap()[0].resources,
        Some(sample.clone())
    );

    let latest = WorkerResources {
        cpu_usage_pct: Some(2.5),
        disk_free_bytes: 0,
        ..sample
    };
    reopened.heartbeat("w", Some(&latest)).unwrap();
    reopened.heartbeat("w", None).unwrap();
    reopened
        .connection()
        .unwrap()
        .execute("UPDATE workers SET last_heartbeat_at=0", [])
        .unwrap();
    let invalid = WorkerResources {
        cpu_cores: 0,
        ..latest.clone()
    };
    reopened.heartbeat("w", Some(&invalid)).unwrap();
    let workers = reopened.workers(90, 270).unwrap();
    assert_eq!(workers[0].status, WorkerStatus::Online);
    assert_eq!(workers[0].resources, Some(latest));
}

#[test]
fn claims_use_all_registered_and_reported_tags_capacity_and_worktree_exclusivity() {
    let f = Fixture::new();
    let store = &f.store;
    store.register_worker(&worker("w", 2)).unwrap();
    let mut gpu = new_run("gpu");
    gpu.required_tags = vec!["gpu".into()];
    let mut rust = new_run("rust");
    rust.required_tags = vec!["os:linux".into(), "rust".into()];
    let mut sibling = new_run("other");
    sibling.worktree_key = rust.worktree_key.clone();
    let last = new_run("last");
    for r in [&gpu, &rust, &sibling, &last] {
        store.enqueue(r).unwrap();
    }
    assert!(store.acquire_lease(gpu.run_id, "w", 90).unwrap().is_none());
    assert!(matches!(
        store.claim_next_run("missing", &[], 90),
        Err(StoreError::UnknownWorker)
    ));
    assert!(store.claim_next_run("w", &[], 0).is_err());
    let tags = vec!["gpu".into(), "rust".into(), "os:linux".into()];
    let first = store.claim_next_run("w", &tags, 90).unwrap().unwrap();
    assert_eq!(first.run.request, rust);
    assert!(
        store
            .acquire_lease(sibling.run_id, "w", 90)
            .unwrap()
            .is_none()
    );
    let second = store.claim_next_run("w", &tags, 90).unwrap().unwrap();
    assert_eq!(second.run.request, last);
    assert!(store.claim_next_run("w", &tags, 90).unwrap().is_none());
    assert_eq!(
        store.workers(30, 90).unwrap()[0].active_run_id,
        Some(rust.run_id)
    );
    store
        .complete_run(&first.lease, RunStatus::NoChanges, None)
        .unwrap();
    assert_eq!(
        store.workers(30, 90).unwrap()[0].active_run_id,
        Some(last.run_id)
    );
    let third = store.claim_next_run("w", &[], 90).unwrap().unwrap();
    assert_eq!(third.run.request, sibling);
    store.cancel_run(third.run.request.run_id).unwrap();
    assert!(store.claim_next_run("w", &tags, 90).unwrap().is_none());
}

#[test]
fn pull_claims_balance_active_leases_relative_to_capacity() {
    let f = Fixture::new();
    let store = &f.store;
    store.register_worker(&worker("wide", 3)).unwrap();
    store.register_worker(&worker("narrow", 2)).unwrap();
    store.register_local_worker(&worker("local", 2)).unwrap();
    let runs = ["first", "second", "third", "fourth"].map(new_run);
    for run in &runs {
        store.enqueue(run).unwrap();
    }
    let claim = |worker| store.claim_next_run(worker, &[], 90).unwrap();
    assert_eq!(claim("wide").unwrap().run.request, runs[0]);
    assert!(claim("wide").is_none(), "the narrow worker is idle");
    assert_eq!(claim("narrow").unwrap().run.request, runs[1]);
    assert!(
        claim("narrow").is_none(),
        "one of three slots is less busy than one of two"
    );
    assert_eq!(claim("wide").unwrap().run.request, runs[2]);
    assert!(claim("wide").is_none());
    assert_eq!(claim("narrow").unwrap().run.request, runs[3]);
}

#[test]
fn pull_claim_pressure_defers_new_work_without_blocking_renewal() {
    let f = Fixture::new();
    let (running, lease) = f.claimed();
    let pending = new_run("pending");
    let store = &f.store;
    store.enqueue(&pending).unwrap();
    let mut sample = WorkerResources {
        cpu_cores: 4,
        cpu_usage_pct: None,
        mem_used_bytes: 86,
        mem_total_bytes: 100,
        disk_free_bytes: 10,
        disk_total_bytes: 100,
    };
    store.heartbeat("w", Some(&sample)).unwrap();
    assert!(store.claim_next_run("w", &[], 90).unwrap().is_none());
    let renewed = store.renew_lease(&lease, 120).unwrap();
    assert!(renewed.expires_at > lease.expires_at);
    assert_eq!(
        store.get_run(running.run_id).unwrap().unwrap().status,
        RunStatus::Running
    );

    sample.mem_used_bytes = 85;
    sample.disk_free_bytes = 9;
    store.heartbeat("w", Some(&sample)).unwrap();
    store.heartbeat("w", None).unwrap();
    assert!(store.claim_next_run("w", &[], 90).unwrap().is_none());
    assert_eq!(store.get_run(pending.run_id).unwrap().unwrap().attempts, 0);

    sample.disk_free_bytes = 10;
    store.heartbeat("w", Some(&sample)).unwrap();
    assert_eq!(
        store
            .claim_next_run("w", &[], 90)
            .unwrap()
            .unwrap()
            .run
            .request,
        pending
    );
}

#[test]
fn pull_claims_use_headroom_and_respect_peers_latest_live_tags() {
    let f = Fixture::new();
    let store = &f.store;
    let mut caller = worker("caller", 2);
    caller.tags.push("local".into());
    let peer = worker("peer", 2);
    for worker in [&caller, &peer] {
        store.register_worker(worker).unwrap();
    }
    let sample = WorkerResources {
        cpu_cores: 4,
        cpu_usage_pct: Some(60.0),
        mem_used_bytes: 60,
        mem_total_bytes: 100,
        disk_free_bytes: 50,
        disk_total_bytes: 100,
    };
    store.heartbeat("caller", Some(&sample)).unwrap();
    let mut shared = new_run("shared");
    shared.required_tags = vec!["rust".into()];
    store.enqueue(&shared).unwrap();
    let claim = || store.claim_next_run("caller", &caller.tags, 90).unwrap();
    for better in [
        WorkerResources {
            cpu_usage_pct: Some(20.0),
            ..sample.clone()
        },
        WorkerResources {
            mem_used_bytes: 20,
            ..sample.clone()
        },
    ] {
        store.heartbeat("peer", Some(&better)).unwrap();
        assert!(claim().is_none());
    }
    let mut exclusive = new_run("exclusive");
    exclusive.required_tags = vec!["local".into()];
    store.enqueue(&exclusive).unwrap();
    assert_eq!(claim().unwrap().run.request, exclusive);
    assert!(claim().is_none(), "leave the shared run for the peer");
    assert!(store.claim_next_run("peer", &[], 90).unwrap().is_none());
    assert_eq!(claim().unwrap().run.request, shared);
}

#[test]
fn pull_claim_weight_excludes_peers_at_the_heartbeat_deadline() {
    let f = Fixture::new();
    let store = &f.store;
    let config = FactoryConfig::parse(
        include_str!("../../../factory.toml"),
        Some("[fleet.devices.macbook-pro]\nweight=3"),
    )
    .unwrap();
    store.register_worker(&worker("macbook-pro", 2)).unwrap();
    store.register_worker(&worker("oracle-arm64", 2)).unwrap();
    let run = new_run("demo");
    store.enqueue(&run).unwrap();
    let claim = || {
        store
            .claim_scheduled_run("oracle-arm64", None, &config)
            .unwrap()
    };
    assert!(claim().is_none());
    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE workers SET last_heartbeat_at=unixepoch()-? WHERE worker_id='macbook-pro'",
            [config.factory.lease_ttl_sec],
        )
        .unwrap();
    assert_eq!(claim().unwrap().run.request, run);
}

#[test]
fn pull_claims_stop_deferring_to_a_peer_that_only_heartbeats() {
    let f = Fixture::new();
    let store = &f.store;
    let config = FactoryConfig::parse(
        include_str!("../../../factory.toml"),
        Some("[fleet.devices.macbook-pro]\nweight=3"),
    )
    .unwrap();
    store.register_worker(&worker("macbook-pro", 2)).unwrap();
    store.register_worker(&worker("caller", 2)).unwrap();
    let run = new_run("demo");
    store.enqueue(&run).unwrap();
    let claim = || store.claim_scheduled_run("caller", None, &config).unwrap();
    assert!(claim().is_none());

    store
        .connection()
        .unwrap()
        .execute(
            "UPDATE runs SET updated_at=unixepoch()-10 WHERE run_id=?",
            [run.run_id.to_string()],
        )
        .unwrap();
    store.heartbeat("macbook-pro", None).unwrap();
    assert_eq!(claim().unwrap().run.request, run);
}

const GROUPED_DEVICES: &str = "
[fleet.devices.windows-laptop]
host_group='desktop'
max_concurrency=1
[fleet.devices.linux-workstation]
host_group='desktop'
";

#[test]
fn concurrent_siblings_share_one_cap_across_store_connections() {
    let f = Fixture::new();
    let overlay = format!("{GROUPED_DEVICES}\n[factory.scheduling.host_groups]\ndesktop=1");
    let config =
        FactoryConfig::parse(include_str!("../../../factory.toml"), Some(&overlay)).unwrap();
    let ids = ["windows-laptop", "linux-workstation"];
    for (id, repo) in ids.into_iter().zip(["first", "second"]) {
        f.store.register_worker(&worker(id, 2)).unwrap();
        f.store.enqueue(&new_run(repo)).unwrap();
    }
    let gate = Barrier::new(2);
    let claims = thread::scope(|scope| {
        let handles = ids.map(|id| {
            let db = SqliteStore::open(&f.path).unwrap();
            let (gate, config) = (&gate, &config);
            scope.spawn(move || {
                gate.wait();
                db.claim_scheduled_run(id, None, config).unwrap()
            })
        });
        handles.map(|handle| handle.join().unwrap())
    });
    let winners: Vec<_> = claims.into_iter().flatten().collect();
    assert_eq!(winners.len(), 1);
    let lease = &winners[0].lease;
    let sibling = ids.into_iter().find(|id| *id != lease.worker_id).unwrap();
    f.store
        .connection()
        .unwrap()
        .execute(
            "UPDATE workers SET last_heartbeat_at=unixepoch()-? WHERE worker_id=?",
            params![config.factory.lease_ttl_sec, lease.worker_id],
        )
        .unwrap();
    let claim = || f.store.claim_scheduled_run(sibling, None, &config).unwrap();
    assert!(
        claim().is_none(),
        "stale workers still occupy slots while their leases are live"
    );
    f.expire(lease);
    assert!(claim().is_some());
}

#[test]
fn default_host_capacity_is_the_largest_member_limit() {
    let f = Fixture::new();
    let config =
        FactoryConfig::parse(include_str!("../../../factory.toml"), Some(GROUPED_DEVICES)).unwrap();
    for (id, cap) in [
        ("windows-laptop", 1),
        ("linux-workstation", 2),
        ("outside", 1),
    ] {
        f.store.register_worker(&worker(id, cap)).unwrap();
    }
    for repo in ["first", "second", "third"] {
        f.store.enqueue(&new_run(repo)).unwrap();
    }
    let claim = |id| f.store.claim_scheduled_run(id, None, &config).unwrap();
    assert!(claim("windows-laptop").is_some());
    assert!(claim("linux-workstation").is_some());
    assert!(claim("linux-workstation").is_none());
    assert!(claim("outside").is_some());
}

#[test]
fn headroom_uses_both_worst_case_metrics_from_online_siblings() {
    let f = Fixture::new();
    let config =
        FactoryConfig::parse(include_str!("../../../factory.toml"), Some(GROUPED_DEVICES)).unwrap();
    let linux = "linux-workstation";
    let windows = "windows-laptop";
    let outside = "outside";
    let sample = |cpu, mem| WorkerResources {
        cpu_cores: 4,
        cpu_usage_pct: Some(cpu),
        mem_used_bytes: mem,
        mem_total_bytes: 100,
        disk_free_bytes: 50,
        disk_total_bytes: 100,
    };
    for (id, resources) in [
        (linux, sample(50.0, 0)),
        (windows, sample(0.0, 50)),
        (outside, sample(40.0, 40)),
    ] {
        if id == windows {
            f.store.register_local_worker(&worker(id, 1)).unwrap();
        } else {
            f.store.register_worker(&worker(id, 2)).unwrap();
        }
        f.store.heartbeat(id, Some(&resources)).unwrap();
    }
    let claim = |id| f.store.claim_scheduled_run(id, None, &config).unwrap();
    let fresh = new_run("first");
    f.store.enqueue(&fresh).unwrap();
    // Each sibling scores 75% alone, but the shared score is 50%, behind the outside worker's 60%.
    assert!(claim(linux).is_none());
    assert_eq!(claim(outside).unwrap().run.request, fresh);
    f.store.cancel_run(fresh.run_id).unwrap();

    f.store.heartbeat(windows, Some(&sample(0.0, 90))).unwrap();
    let next = new_run("second");
    f.store.enqueue(&next).unwrap();
    assert!(claim(linux).is_none());
    f.store
        .connection()
        .unwrap()
        .execute(
            "UPDATE workers SET last_heartbeat_at=unixepoch()-? WHERE worker_id=?",
            params![config.factory.lease_ttl_sec, windows],
        )
        .unwrap();
    assert_eq!(claim(linux).unwrap().run.request, next);
}

#[test]
fn concurrent_connections_cannot_claim_the_same_job() {
    let f = Fixture::new();
    let run = new_run("demo");
    f.store.enqueue(&run).unwrap();
    let mut sibling = new_run("sibling");
    sibling.worktree_key.clone_from(&run.worktree_key);
    f.store.enqueue(&sibling).unwrap();
    let gate = Arc::new(Barrier::new(5));
    let mut handles = Vec::new();
    for i in 0..4 {
        let id = format!("w{i}");
        f.store.register_worker(&worker(&id, 1)).unwrap();
        let db = SqliteStore::open(&f.path).unwrap();
        let gate = gate.clone();
        handles.push(thread::spawn(move || {
            gate.wait();
            db.claim_next_run(&id, &[], 60).unwrap()
        }));
    }
    gate.wait();
    let winners: Vec<_> = handles
        .into_iter()
        .filter_map(|h| h.join().unwrap())
        .collect();
    assert_eq!(winners.len(), 1);
    assert_eq!(winners[0].run.request.run_id, run.run_id);
    assert_eq!(winners[0].run.attempts, 1);
    assert_eq!(
        f.store.get_run(sibling.run_id).unwrap().unwrap().status,
        RunStatus::Queued
    );
}

#[test]
fn expired_attempts_are_fenced_even_after_reassignment_to_same_worker() {
    let f = Fixture::new();
    let store = &f.store;
    let mut run = new_run("factory");
    run.max_attempts = 2;
    store.enqueue(&run).unwrap();
    store.register_worker(&worker("w", 1)).unwrap();
    let a = store.acquire_lease(run.run_id, "w", 3).unwrap().unwrap();
    let renewed = store.renew_lease(&a, 60).unwrap();
    assert!(renewed.expires_at > a.expires_at);
    assert_eq!(store.reap_expired_leases().unwrap(), 0);
    f.expire(&a);
    assert!(matches!(
        store.renew_lease(&a, 60),
        Err(StoreError::LostLease)
    ));
    assert_eq!(store.reap_expired_leases().unwrap(), 1);
    let queued = store.get_run(run.run_id).unwrap().unwrap();
    assert_eq!(
        (queued.status, queued.phase, queued.assigned_worker_id),
        (RunStatus::Queued, RunPhase::Queued, None)
    );
    let b = store.acquire_lease(run.run_id, "w", 90).unwrap().unwrap();
    assert_ne!(a.token, b.token);
    assert!(matches!(
        store.release_lease(&a),
        Err(StoreError::LostLease)
    ));
    assert!(matches!(
        store.complete_run(&a, RunStatus::Error, None),
        Err(StoreError::LostLease)
    ));
    assert!(matches!(
        store.append_event(&a, RunPhase::Building, "old"),
        Err(StoreError::LostLease)
    ));
    assert!(matches!(
        store.record_turn(&a, &turn(TurnRole::Builder), &[]),
        Err(StoreError::LostLease)
    ));
    f.expire(&b);
    assert_eq!(store.reap_expired_leases().unwrap(), 1);
    assert_eq!(store.reap_expired_leases().unwrap(), 0);
    let failed = store.get_run(run.run_id).unwrap().unwrap();
    assert_eq!(
        (failed.status, failed.attempts),
        (RunStatus::Interrupted, 2)
    );
    assert!(store.workers(30, 90).unwrap()[0].active_run_id.is_none());
}

#[test]
fn cancellation_release_and_presence() {
    let f = Fixture::new();
    let store = &f.store;
    let (run, lease) = f.claimed();
    store.register_worker(&worker("w", 1)).unwrap();
    assert_eq!(
        store.workers(5, 10).unwrap()[0].active_run_id,
        Some(run.run_id)
    );
    for (age, expected) in [(5, WorkerStatus::Stale), (10, WorkerStatus::Offline)] {
        store
            .connection()
            .unwrap()
            .execute("UPDATE workers SET last_heartbeat_at=unixepoch()-?", [age])
            .unwrap();
        assert_eq!(store.workers(5, 10).unwrap()[0].status, expected);
    }
    store.heartbeat("w", None).unwrap();
    assert_eq!(
        store.workers(5, 10).unwrap()[0].status,
        WorkerStatus::Online
    );
    assert!(matches!(
        store.heartbeat("absent", None),
        Err(StoreError::UnknownWorker)
    ));
    store.release_lease(&lease).unwrap();
    assert!(!store.cancel_run(run.run_id).unwrap());
    let (run, lease) = f.claimed();
    assert!(store.cancel_run(run.run_id).unwrap());
    assert!(!store.cancel_run(run.run_id).unwrap());
    assert!(matches!(
        store.renew_lease(&lease, 30),
        Err(StoreError::LostLease)
    ));
    assert_eq!(
        store.events(run.run_id).unwrap().last().unwrap().message,
        "cancelled"
    );
}

#[test]
fn turn_replay_cost_updates_and_failure_rollback() {
    let f = Fixture::new();
    let store = &f.store;
    let (run, lease) = f.claimed();
    let mut t = turn(TurnRole::Reviewer(ReviewRole::Security));
    t.verdict = Some(ReviewVerdict::Block);
    let finding = finding();
    for _ in 0..2 {
        store
            .record_turn(&lease, &t, std::slice::from_ref(&finding))
            .unwrap();
    }
    assert_eq!(store.turns(run.run_id).unwrap(), [t.clone()]);
    let found = store
        .findings(
            Some("factory"),
            Some(run.run_id),
            Some(FindingSeverity::Block),
            1,
        )
        .unwrap();
    assert_eq!(found[0].finding, finding);
    assert!(store.record_turn(&lease, &t, &[]).is_err());
    let mut conflict = t.clone();
    conflict.model = "different".into();
    assert!(
        store
            .record_turn(&lease, &conflict, std::slice::from_ref(&finding))
            .is_err()
    );
    let mut bad = finding.clone();
    bad.line = u64::MAX;
    t.turn_id = Uuid::new_v4();
    assert!(
        store
            .record_turn(&lease, &t, &[finding.clone(), bad])
            .is_err()
    );
    assert_eq!(store.turns(run.run_id).unwrap().len(), 1);
    assert_eq!(store.get_run(run.run_id).unwrap().unwrap().usage, t.usage);
    assert_eq!(store.findings(None, None, None, 99).unwrap().len(), 1);
    t.verdict = Some(ReviewVerdict::Pass);
    assert!(store.record_turn(&lease, &t, &[finding]).is_err());
    t.usage.cost_usd = f64::NAN;
    assert!(store.record_turn(&lease, &t, &[]).is_err());
}

#[test]
fn proof_completion_and_stats_use_durable_accounting() {
    let f = Fixture::new();
    let store = &f.store;
    let (run, lease) = f.claimed();
    store
        .record_turn(&lease, &turn(TurnRole::Builder), &[])
        .unwrap();
    let packet = proof(&run, RunStatus::Pass);
    let mut wrong = packet.clone();
    wrong.repo = "other".into();
    assert!(
        store
            .complete_run(&lease, RunStatus::Pass, Some(&wrong))
            .is_err()
    );
    assert!(store.complete_run(&lease, RunStatus::Pass, None).is_err());
    store
        .complete_run(&lease, RunStatus::Pass, Some(&packet))
        .unwrap();
    let done = store.get_run(run.run_id).unwrap().unwrap();
    assert_eq!(done.phase, RunPhase::Done);
    assert_eq!(done.verified_tree_sha.as_deref(), Some("tree"));
    assert_eq!(done.proof_packet.unwrap().cost.total_usd, 0.25);
    let (blocked, b) = f.claimed();
    store.append_event(&b, RunPhase::Repairing, "fix").unwrap();
    store
        .append_event(&b, RunPhase::Repairing, "ongoing")
        .unwrap();
    for _ in 0..2 {
        let mut t = turn(TurnRole::Reviewer(ReviewRole::Qa));
        t.verdict = Some(ReviewVerdict::Block);
        store.record_turn(&b, &t, &[finding()]).unwrap();
    }
    store
        .append_event(&b, RunPhase::ReviewFixing, "fix review")
        .unwrap();
    store
        .append_event(&b, RunPhase::ReviewFixing, "progress")
        .unwrap();
    store.complete_run(&b, RunStatus::Block, None).unwrap();
    let s = store.get_stats(Some("factory"), 30).unwrap();
    assert_eq!(
        (
            s.completed,
            s.passed,
            s.pass_rate,
            s.pass_at_one,
            s.avg_repairs,
            s.avg_review_fixes
        ),
        (2, 1, 0.5, 0.5, 1.0, 0.5)
    );
    assert_eq!(
        (
            s.total_usage.cost_usd,
            s.total_usage.input_tokens,
            s.builder_cost_usd,
            s.reviewer_cost_usd
        ),
        (0.75, 120, 0.25, 0.5)
    );
    assert_eq!(s.reviewers[&ReviewRole::Qa].block_rate, 1.0);
    assert_eq!(
        store
            .top_recurring_block_findings(Some("factory"), 1, 1)
            .unwrap()[0]
            .occurrences,
        1,
        "multiple reviewers of one run are one incident"
    );
    assert!(
        store
            .top_recurring_block_findings(Some("other"), 1, 1)
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.get_stats(Some("other"), 30).unwrap().pass_rate, 0.0);
    let events = store.events(blocked.run_id).unwrap();
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence)
    );
    store
        .connection()
        .unwrap()
        .execute_batch(
            "UPDATE runs
        SET updated_at=0;UPDATE turns
        SET created_at=0;UPDATE findings
        SET created_at=0;",
        )
        .unwrap();
    assert_eq!(store.get_stats(None, 1).unwrap().completed, 0);
    assert!(
        store
            .top_recurring_block_findings(None, 1, 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn latest_by_repo_and_paginated_filters() {
    let f = Fixture::new();
    let store = &f.store;
    let a = new_run("a");
    let b = new_run("b");
    let later = new_run("a");
    for r in [&a, &b, &later] {
        store.enqueue(r).unwrap();
    }
    store.cancel_run(a.run_id).unwrap();
    let latest = store.get_latest_by_repo().unwrap();
    assert_eq!(
        latest.iter().map(|r| r.request.run_id).collect::<Vec<_>>(),
        [later.run_id, b.run_id]
    );
    assert_eq!(
        store
            .list_runs(Some("a"), Some(RunStatus::Queued), 5, 0)
            .unwrap()[0]
            .request,
        later
    );
    assert_eq!(store.list_runs(None, None, 1, 1).unwrap()[0].request, b);
    assert!(store.get_run(Uuid::new_v4()).unwrap().is_none());
}

#[test]
fn content_addressed_artifacts_and_cache_survive_reopen() {
    let f = Fixture::new();
    let store = &f.store;
    let hash = store.put_artifact("text/plain", b"proof").unwrap();
    assert_eq!(hash, sha256(b"proof"));
    assert_eq!(store.put_artifact("text/plain", b"proof").unwrap(), hash);
    assert_ne!(store.put_artifact("text/plain", b"other").unwrap(), hash);
    assert!(!store.has_clean_check("repo/sha/policy/version").unwrap());
    store.cache_clean_check("repo/sha/policy/version").unwrap();
    let db = SqliteStore::open(&f.path).unwrap();
    assert!(db.has_clean_check("repo/sha/policy/version").unwrap());
    assert!(!db.has_clean_check("repo/sha/new-policy/version").unwrap());
    assert_eq!(db.get_artifact(&hash).unwrap().unwrap().bytes, b"proof");
    assert!(db.get_artifact("missing").unwrap().is_none());
}

#[test]
fn intake_dedupe_and_candidate_enqueue_are_atomic_across_connections() {
    let f = Fixture::new();
    let event = IntakeEvent {
        source: IntakeSourceKind::Sentry,
        repo: "factory".into(),
        external_id: Some("issue-42".into()),
        title: "failure".into(),
        detail: "error".into(),
        affected_path: None,
    };
    let observed = f.store.record_intake(&event, None).unwrap();
    assert!(!observed.queued);
    let candidate = new_run("factory");
    f.store.enqueue(&candidate).unwrap();
    assert!(f.store.record_intake(&event, Some(&candidate)).is_err());
    let gate = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let store = SqliteStore::open(&f.path).unwrap();
        let gate = gate.clone();
        let event = event.clone();
        handles.push(thread::spawn(move || {
            let run = new_run("factory");
            gate.wait();
            store.record_intake(&event, Some(&run)).unwrap()
        }));
    }
    gate.wait();
    let mut decisions: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    decisions.sort_by_key(|d| d.occurrences);
    assert_eq!((decisions[0].occurrences, decisions[1].occurrences), (2, 3));
    assert!(decisions[0].queued);
    assert!(!decisions[1].queued);
    assert_eq!(decisions[0].last_run_id, decisions[1].last_run_id);
    assert_eq!(f.store.list_runs(None, None, 10, 0).unwrap().len(), 2);
}

#[test]
fn rejected_completion_never_partially_records_turns() {
    let f = Fixture::new();
    let store = &f.store;
    let (run, lease) = f.claimed();
    let turns = vec![
        (turn(TurnRole::Builder), vec![]),
        (turn(TurnRole::Reviewer(ReviewRole::Qa)), vec![finding()]),
    ];
    let untouched = |store: &SqliteStore| {
        assert!(store.turns(run.run_id).unwrap().is_empty());
        assert!(
            store
                .findings(None, Some(run.run_id), None, 10)
                .unwrap()
                .is_empty()
        );
        let r = store.get_run(run.run_id).unwrap().unwrap();
        assert_eq!(r.usage.cost_usd, 0.0);
        assert_eq!(r.status, RunStatus::Running);
    };
    // Mismatched proof, missing pass proof and non-terminal status are all rejected atomically.
    let mut wrong = proof(&run, RunStatus::Pass);
    wrong.repo = "other".into();
    for (status, p) in [
        (RunStatus::Pass, Some(&wrong)),
        (RunStatus::Pass, None),
        (RunStatus::Running, None),
    ] {
        assert!(
            store
                .complete_run_with_turns(&lease, status, p, &turns)
                .is_err()
        );
        untouched(store);
    }
    // A late invalid turn rolls back the valid turns recorded before it.
    let mut bad = turns.clone();
    let mut conflict = turn(TurnRole::Reviewer(ReviewRole::Qa));
    conflict.verdict = Some(ReviewVerdict::Pass);
    bad.push((conflict, vec![finding()]));
    let packet = proof(&run, RunStatus::Pass);
    assert!(
        store
            .complete_run_with_turns(&lease, RunStatus::Pass, Some(&packet), &bad)
            .is_err()
    );
    untouched(store);
    // A failure inside the transaction (turn ID reused with another payload) rolls back too.
    let mut reused = turns.clone();
    let mut dup = turns[0].0.clone();
    dup.model = "different".into();
    reused.push((dup, vec![]));
    assert!(
        store
            .complete_run_with_turns(&lease, RunStatus::Pass, Some(&packet), &reused)
            .is_err()
    );
    untouched(store);
    // A lost lease rejects too.
    f.expire(&lease);
    store.reap_expired_leases().unwrap();
    assert!(
        store
            .complete_run_with_turns(&lease, RunStatus::Pass, Some(&packet), &turns)
            .is_err()
    );
    assert!(store.turns(run.run_id).unwrap().is_empty());

    let (run, lease) = f.claimed();
    let packet = proof(&run, RunStatus::Pass);
    store
        .complete_run_with_turns(&lease, RunStatus::Pass, Some(&packet), &turns)
        .unwrap();
    let done = store.get_run(run.run_id).unwrap().unwrap();
    assert_eq!(done.status, RunStatus::Pass);
    assert_eq!(store.turns(run.run_id).unwrap().len(), 2);
    assert_eq!(done.proof_packet.unwrap().cost.total_usd, 0.5);
}

#[test]
fn server_secret_store_round_trip_permissions_and_delete() {
    let tmp = tempdir().unwrap();
    let secrets_dir = tmp.path().join("secrets");
    let store = ServerSecretStore::new(&secrets_dir);

    assert_eq!(store.dir(), secrets_dir.as_path());
    let expected_codex_path = secrets_dir.join(format!("{}.bin", sha256(b"codex:acct-1")));
    let expected_claude_path = secrets_dir.join(format!("{}.bin", sha256(b"claude:acct-1")));
    assert_eq!(
        store.secret_path(AgentCli::Codex, "acct-1"),
        expected_codex_path
    );
    assert_eq!(
        store.secret_path(AgentCli::Claude, "acct-1"),
        expected_claude_path
    );
    assert_ne!(expected_codex_path, expected_claude_path);

    // Reading/deleting before directory exists does not create the directory.
    assert!(store.get(AgentCli::Codex, "acct-1").unwrap().is_none());
    assert!(!store.delete(AgentCli::Codex, "acct-1").unwrap());
    assert!(!secrets_dir.exists());

    // Invalid IDs are rejected.
    for bad_id in ["", "../escape", "bad/id", "has space"] {
        assert!(matches!(
            store.get(AgentCli::Codex, bad_id),
            Err(SecretStoreError::InvalidInstanceId(_))
        ));
        assert!(matches!(
            store.delete(AgentCli::Codex, bad_id),
            Err(SecretStoreError::InvalidInstanceId(_))
        ));
    }

    let api_key_payload = ProviderSecretPayload::ApiKey {
        api_key: "sk-test-api-key-123".into(),
        base_url: Some("https://api.openai.com/v1".into()),
    };
    store
        .put(AgentCli::Codex, "acct-1", &api_key_payload)
        .unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::symlink_metadata(&secrets_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = std::fs::symlink_metadata(&expected_codex_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
    }

    // No temp files left behind.
    let entries: Vec<_> = std::fs::read_dir(&secrets_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1);

    let loaded = store.get(AgentCli::Codex, "acct-1").unwrap().unwrap();
    match loaded {
        ProviderSecretPayload::ApiKey { api_key, base_url } => {
            assert_eq!(api_key, "sk-test-api-key-123");
            assert_eq!(base_url.as_deref(), Some("https://api.openai.com/v1"));
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    // Overwrite atomically with an OAuth payload.
    let mut extra = BTreeMap::new();
    extra.insert("scope".into(), "openid".into());
    let oauth_payload = ProviderSecretPayload::OAuth {
        access_token: "at-123".into(),
        refresh_token: Some("rt-456".into()),
        id_token: Some("id-789".into()),
        account_id: Some("acct-xyz".into()),
        expires_at: Some(9_999_999),
        extra,
    };
    store
        .put(AgentCli::Codex, "acct-1", &oauth_payload)
        .unwrap();
    match store.get(AgentCli::Codex, "acct-1").unwrap().unwrap() {
        ProviderSecretPayload::OAuth {
            access_token,
            refresh_token,
            id_token,
            account_id,
            expires_at,
            extra,
        } => {
            assert_eq!(access_token, "at-123");
            assert_eq!(refresh_token.as_deref(), Some("rt-456"));
            assert_eq!(id_token.as_deref(), Some("id-789"));
            assert_eq!(account_id.as_deref(), Some("acct-xyz"));
            assert_eq!(expires_at, Some(9_999_999));
            assert_eq!(extra.get("scope").map(String::as_str), Some("openid"));
        }
        other => panic!("unexpected payload: {other:?}"),
    }

    assert!(store.delete(AgentCli::Codex, "acct-1").unwrap());
    assert!(!store.delete(AgentCli::Codex, "acct-1").unwrap());
    assert!(store.get(AgentCli::Codex, "acct-1").unwrap().is_none());
    assert!(!expected_codex_path.exists());
}

#[cfg(unix)]
#[test]
fn server_secret_store_rejects_symlinks_for_dir_and_files() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let real_dir = tmp.path().join("real-secrets");
    std::fs::create_dir_all(&real_dir).unwrap();
    let symlink_dir = tmp.path().join("link-secrets");
    symlink(&real_dir, &symlink_dir).unwrap();

    let payload = ProviderSecretPayload::ApiKey {
        api_key: "sk-secret".into(),
        base_url: None,
    };

    let dir_store = ServerSecretStore::new(&symlink_dir);
    assert!(matches!(
        dir_store.put(AgentCli::Codex, "a1", &payload),
        Err(SecretStoreError::SymlinkRejected(_))
    ));
    assert!(matches!(
        dir_store.get(AgentCli::Codex, "a1"),
        Err(SecretStoreError::SymlinkRejected(_))
    ));
    assert!(matches!(
        dir_store.delete(AgentCli::Codex, "a1"),
        Err(SecretStoreError::SymlinkRejected(_))
    ));

    // Symlink at the target .bin path inside a valid directory.
    let safe_dir = tmp.path().join("safe-secrets");
    std::fs::create_dir_all(&safe_dir).unwrap();
    let victim = tmp.path().join("victim.txt");
    std::fs::write(&victim, b"do-not-touch").unwrap();

    let file_store = ServerSecretStore::new(&safe_dir);
    let target_bin = file_store.secret_path(AgentCli::Claude, "sym-1");
    symlink(&victim, &target_bin).unwrap();

    assert!(matches!(
        file_store.put(AgentCli::Claude, "sym-1", &payload),
        Err(SecretStoreError::SymlinkRejected(_))
    ));
    assert!(matches!(
        file_store.get(AgentCli::Claude, "sym-1"),
        Err(SecretStoreError::SymlinkRejected(_))
    ));
    assert!(matches!(
        file_store.delete(AgentCli::Claude, "sym-1"),
        Err(SecretStoreError::SymlinkRejected(_))
    ));
    assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-touch");
}

fn provider_record(
    id: &str,
    provider: AgentCli,
    auth_kind: AccountKind,
    priority: i32,
    created_at: i64,
) -> ProviderInstanceRecord {
    ProviderInstanceRecord {
        id: id.into(),
        provider,
        label: format!("Label {id}"),
        display_name: None,
        accent_color: None,
        auth_kind,
        account_fingerprint: Some(format!("fp-{id}")),
        display_identity: Some(format!("{id}@example.com")),
        priority,
        enabled: true,
        expires_at: None,
        cooldown_until: None,
        last_error: None,
        last_refreshed_at: None,
        created_at,
        updated_at: created_at,
    }
}

#[test]
fn provider_display_overrides_survive_migration_and_renewal() {
    let f = Fixture::new();
    let original = provider_record("work", AgentCli::Codex, AccountKind::OAuth, 10, 100);
    f.store.upsert_provider_instance(&original).unwrap();
    f.store
        .connection()
        .unwrap()
        .execute_batch(
            "ALTER TABLE provider_instances DROP COLUMN display_name;
         ALTER TABLE provider_instances DROP COLUMN accent_color;",
        )
        .unwrap();
    let migrated = SqliteStore::open(&f.path).unwrap();
    assert_eq!(
        migrated.get_provider_instance("work").unwrap(),
        Some(original)
    );
    let patch = ProviderInstancePatch {
        display_name: Some("My account".into()),
        accent_color: Some("#abcdef".into()),
        ..Default::default()
    };
    migrated.update_provider_instance("work", &patch).unwrap();
    migrated
        .record_oauth_renewal("work", Some(5000), 1500, None, Some("work@example.com"))
        .unwrap();
    drop(migrated);
    let reopened = SqliteStore::open(&f.path).unwrap();
    let saved = reopened.get_provider_instance("work").unwrap().unwrap();
    assert_eq!(saved.display_name, patch.display_name);
    assert_eq!(saved.accent_color, patch.accent_color);
    assert_eq!(saved.display_identity.as_deref(), Some("work@example.com"));
}

#[test]
fn provider_instances_migrate_crud_ordering_and_health() {
    let f = Fixture::new();
    // Simulate an existing v1 database without provider_instances.
    f.store
        .connection()
        .unwrap()
        .execute("DROP TABLE provider_instances", [])
        .unwrap();
    let store = SqliteStore::open(&f.path).unwrap();
    assert_eq!(
        store
            .connection()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        1
    );

    assert!(store.list_provider_instances().unwrap().is_empty());
    assert!(store.get_provider_instance("missing").unwrap().is_none());

    // Invalid ID or blank label rejected.
    let mut bad = provider_record("bad id", AgentCli::Codex, AccountKind::ApiKey, 10, 100);
    assert!(store.upsert_provider_instance(&bad).is_err());
    bad.id = "valid-id".into();
    bad.label = "   ".into();
    assert!(store.upsert_provider_instance(&bad).is_err());

    let c2 = provider_record("codex-b", AgentCli::Codex, AccountKind::OAuth, 50, 200);
    let c1 = provider_record("codex-a", AgentCli::Codex, AccountKind::ApiKey, 10, 300);
    let c3 = provider_record("codex-c", AgentCli::Codex, AccountKind::OAuth, 50, 100);
    let cl = provider_record("claude-1", AgentCli::Claude, AccountKind::ApiKey, 20, 150);
    for rec in [&c2, &c1, &c3, &cl] {
        store.upsert_provider_instance(rec).unwrap();
    }

    // Ordered by provider ASC ("claude" < "codex"), priority ASC, created_at ASC.
    let listed: Vec<_> = store
        .list_provider_instances()
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(listed, ["claude-1", "codex-a", "codex-c", "codex-b"]);
    assert_eq!(
        store.get_provider_instance("codex-a").unwrap(),
        Some(c1.clone())
    );

    // Upsert updates existing row while preserving created_at.
    let mut updated_c1 = c1.clone();
    updated_c1.label = "Codex Primary".into();
    updated_c1.priority = 5;
    updated_c1.created_at = 999;
    updated_c1.updated_at = 400;
    store.upsert_provider_instance(&updated_c1).unwrap();
    let fetched = store.get_provider_instance("codex-a").unwrap().unwrap();
    assert_eq!(fetched.label, "Codex Primary");
    assert_eq!(fetched.priority, 5);
    assert_eq!(fetched.created_at, 300);
    assert_eq!(fetched.updated_at, 400);

    // Partial update & validation.
    let mut patch = ProviderInstancePatch {
        label: Some("  ".into()),
        ..Default::default()
    };
    assert!(store.update_provider_instance("codex-a", &patch).is_err());
    patch.label = Some("Renamed".into());
    patch.priority = Some(15);
    patch.enabled = Some(false);
    assert!(
        store
            .update_provider_instance("missing", &patch)
            .unwrap()
            .is_none()
    );
    let patched = store
        .update_provider_instance("codex-a", &patch)
        .unwrap()
        .unwrap();
    assert_eq!(patched.label, "Renamed");
    assert_eq!(patched.priority, 15);
    assert!(!patched.enabled);

    // Cooldown & health tracking.
    assert!(
        !store
            .record_provider_cooldown("missing", 5000, Some("429"))
            .unwrap()
    );
    assert!(
        store
            .record_provider_cooldown("codex-b", 5000, Some("429 rate limit"))
            .unwrap()
    );
    let cooled = store.get_provider_instance("codex-b").unwrap().unwrap();
    assert_eq!(cooled.cooldown_until, Some(5000));
    assert_eq!(cooled.last_error.as_deref(), Some("429 rate limit"));

    // Record health without clearing cooldown.
    assert!(
        store
            .record_provider_health("codex-b", Some("still failing"), 4500, false)
            .unwrap()
    );
    let health1 = store.get_provider_instance("codex-b").unwrap().unwrap();
    assert_eq!(health1.cooldown_until, Some(5000));
    assert_eq!(health1.last_error.as_deref(), Some("still failing"));
    assert_eq!(health1.last_refreshed_at, Some(4500));
    // A remote reset must not erase a concurrent health change or newer quota hit.
    assert!(!store.clear_provider_cooldown(&cooled).unwrap());
    store
        .record_provider_cooldown("codex-b", 6000, Some("still failing"))
        .unwrap();
    assert!(!store.clear_provider_cooldown(&health1).unwrap());
    let latest = store.get_provider_instance("codex-b").unwrap().unwrap();
    assert_eq!(latest.cooldown_until, Some(6000));

    // Record health clearing cooldown and error.
    assert!(
        !store
            .record_provider_health("missing", None, 4600, true)
            .unwrap()
    );
    assert!(
        store
            .record_provider_health("codex-b", None, 4600, true)
            .unwrap()
    );
    let health2 = store.get_provider_instance("codex-b").unwrap().unwrap();
    assert_eq!(health2.cooldown_until, None);
    assert_eq!(health2.last_error, None);
    assert_eq!(health2.last_refreshed_at, Some(4600));

    // Delete.
    assert!(store.delete_provider_instance("codex-b").unwrap());
    assert!(!store.delete_provider_instance("codex-b").unwrap());
    assert!(store.get_provider_instance("codex-b").unwrap().is_none());
}

#[test]
fn select_provider_instance_filters_priority_cooldown_expiry_and_tried_ids() {
    let f = Fixture::new();
    let store = &f.store;
    let now = 2000;

    // 1. Disabled high-priority instance -> skipped.
    let mut disabled = provider_record("p-disabled", AgentCli::Codex, AccountKind::ApiKey, 1, 10);
    disabled.enabled = false;
    store.upsert_provider_instance(&disabled).unwrap();

    // 2. Active cooldown instance -> skipped until cooldown expires.
    let mut cooling = provider_record("p-cooling", AgentCli::Codex, AccountKind::ApiKey, 2, 10);
    cooling.cooldown_until = Some(now + 60);
    store.upsert_provider_instance(&cooling).unwrap();

    // 3. Expired OAuth instance -> skipped.
    let mut expired_oauth = provider_record(
        "p-expired-oauth",
        AgentCli::Codex,
        AccountKind::OAuth,
        3,
        10,
    );
    expired_oauth.expires_at = Some(now);
    store.upsert_provider_instance(&expired_oauth).unwrap();

    // 4. Cooldown already elapsed -> eligible (priority 10).
    let mut elapsed_cool = provider_record(
        "p-elapsed-cool",
        AgentCli::Codex,
        AccountKind::OAuth,
        10,
        100,
    );
    elapsed_cool.cooldown_until = Some(now);
    elapsed_cool.expires_at = Some(now + 100);
    store.upsert_provider_instance(&elapsed_cool).unwrap();

    // 5. Same priority (10) created earlier -> beats p-elapsed-cool!
    let mut earlier = provider_record("p-earlier", AgentCli::Codex, AccountKind::ApiKey, 10, 50);
    // API keys do not expire via OAuth expires_at check.
    earlier.expires_at = Some(now - 500);
    store.upsert_provider_instance(&earlier).unwrap();

    // 6. Lower priority fallback (priority 20).
    let fallback = provider_record("p-fallback", AgentCli::Codex, AccountKind::OAuth, 20, 10);
    store.upsert_provider_instance(&fallback).unwrap();

    // 7. Different provider should never be picked for Codex.
    let claude = provider_record("c-only", AgentCli::Claude, AccountKind::ApiKey, 0, 1);
    store.upsert_provider_instance(&claude).unwrap();

    // First selection: p-earlier (priority 10, created_at 50).
    let pick1 = store
        .select_provider_instance(AgentCli::Codex, &[], now)
        .unwrap()
        .unwrap();
    assert_eq!(pick1.id, "p-earlier");

    // Skip p-earlier -> p-elapsed-cool.
    let pick2 = store
        .select_provider_instance(AgentCli::Codex, &["p-earlier".into()], now)
        .unwrap()
        .unwrap();
    assert_eq!(pick2.id, "p-elapsed-cool");

    // Skip both -> p-fallback.
    let pick3 = store
        .select_provider_instance(
            AgentCli::Codex,
            &["p-earlier".into(), "p-elapsed-cool".into()],
            now,
        )
        .unwrap()
        .unwrap();
    assert_eq!(pick3.id, "p-fallback");

    // Skip all eligible -> None.
    assert!(
        store
            .select_provider_instance(
                AgentCli::Codex,
                &[
                    "p-earlier".into(),
                    "p-elapsed-cool".into(),
                    "p-fallback".into(),
                ],
                now,
            )
            .unwrap()
            .is_none()
    );

    // Once time advances past cooling.cooldown_until, p-cooling (priority 2) wins.
    let pick_later = store
        .select_provider_instance(AgentCli::Codex, &[], now + 60)
        .unwrap()
        .unwrap();
    assert_eq!(pick_later.id, "p-cooling");
}

#[test]
fn has_active_lease_for_run_checks_worker_and_expiration() {
    let f = Fixture::new();
    let (run, lease) = f.claimed();
    let run_id = run.run_id.to_string();

    assert!(f.store.has_active_lease_for_run(&run_id, "w").unwrap());
    assert!(
        !f.store
            .has_active_lease_for_run(&run_id, "other-worker")
            .unwrap()
    );
    assert!(
        !f.store
            .has_active_lease_for_run(&Uuid::new_v4().to_string(), "w")
            .unwrap()
    );

    f.expire(&lease);
    assert!(!f.store.has_active_lease_for_run(&run_id, "w").unwrap());
}

#[test]
fn worker_model_catalog_merges_dedupes_sorts_and_ignores_stale() {
    let f = Fixture::new();
    f.store.register_worker(&worker("w1", 2)).unwrap();
    f.store.register_worker(&worker("w2", 2)).unwrap();
    f.store.register_worker(&worker("w-stale", 2)).unwrap();

    // Empty and invalid catalogs are ignored cleanly.
    f.store.record_worker_model_catalog("w1", &[]).unwrap();
    let invalid = ProviderModelCatalog {
        provider: AgentCli::Codex,
        models: vec![ProviderModelInfo {
            id: "bad\nid".into(),
            display_name: None,
            is_default: false,
            supported_efforts: vec![],
            default_effort: None,
        }],
        updated_at: 100,
    };
    f.store
        .record_worker_model_catalog("w1", &[invalid])
        .unwrap();
    assert!(f.store.aggregated_provider_models(300).unwrap().is_empty());

    // Unknown worker returns UnknownWorker for valid non-empty catalogs.
    let single = ProviderModelCatalog {
        provider: AgentCli::Claude,
        models: vec![ProviderModelInfo {
            id: "claude-opus-4-6".into(),
            display_name: Some("Claude Opus 4.6".into()),
            is_default: true,
            supported_efforts: vec!["low".into(), "high".into()],
            default_effort: Some("high".into()),
        }],
        updated_at: 100,
    };
    assert!(matches!(
        f.store.record_worker_model_catalog("ghost", &[single]),
        Err(StoreError::UnknownWorker)
    ));

    // Worker 1 reports Antigravity + older Codex sample.
    f.store
        .record_worker_model_catalog(
            "w1",
            &[
                ProviderModelCatalog {
                    provider: AgentCli::Antigravity,
                    models: vec![ProviderModelInfo {
                        id: "gemini-3-pro".into(),
                        display_name: Some("Gemini 3 Pro".into()),
                        is_default: true,
                        supported_efforts: vec!["low".into(), "high".into()],
                        default_effort: Some("high".into()),
                    }],
                    updated_at: 120,
                },
                ProviderModelCatalog {
                    provider: AgentCli::Codex,
                    models: vec![
                        ProviderModelInfo {
                            id: "gpt-5.4".into(),
                            display_name: Some("GPT-5.4".into()),
                            is_default: false,
                            supported_efforts: vec!["low".into(), "medium".into(), "low".into()],
                            default_effort: Some("medium".into()),
                        },
                        ProviderModelInfo {
                            id: "gpt-5.3-codex".into(),
                            display_name: Some("GPT-5.3 Codex".into()),
                            is_default: false,
                            supported_efforts: vec!["medium".into()],
                            default_effort: Some("medium".into()),
                        },
                    ],
                    updated_at: 100,
                },
            ],
        )
        .unwrap();

    // Worker 2 reports newer Codex sample (missing display_name, sets is_default + newer default_effort) + Claude.
    f.store
        .record_worker_model_catalog(
            "w2",
            &[
                ProviderModelCatalog {
                    provider: AgentCli::Claude,
                    models: vec![ProviderModelInfo {
                        id: "claude-sonnet-4-6".into(),
                        display_name: Some("Claude Sonnet 4.6".into()),
                        is_default: true,
                        supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
                        default_effort: Some("medium".into()),
                    }],
                    updated_at: 250,
                },
                ProviderModelCatalog {
                    provider: AgentCli::Codex,
                    models: vec![
                        ProviderModelInfo {
                            id: "gpt-5.4".into(),
                            display_name: None,
                            is_default: true,
                            supported_efforts: vec!["medium".into(), "high".into(), "xhigh".into()],
                            default_effort: Some("high".into()),
                        },
                        ProviderModelInfo {
                            id: "GPT-5.4".into(),
                            display_name: Some("Case Distinct".into()),
                            is_default: false,
                            supported_efforts: vec![],
                            default_effort: None,
                        },
                    ],
                    updated_at: 200,
                },
            ],
        )
        .unwrap();

    // Stale worker catalog must be ignored.
    f.store
        .record_worker_model_catalog(
            "w-stale",
            &[ProviderModelCatalog {
                provider: AgentCli::Codex,
                models: vec![ProviderModelInfo {
                    id: "stale-only-model".into(),
                    display_name: None,
                    is_default: false,
                    supported_efforts: vec![],
                    default_effort: None,
                }],
                updated_at: 999,
            }],
        )
        .unwrap();
    f.store
        .connection()
        .unwrap()
        .execute(
            "UPDATE workers SET model_catalog_sampled_at = unixepoch() - 600 WHERE worker_id = 'w-stale'",
            [],
        )
        .unwrap();

    // >8 catalogs rejected cleanly without overwriting w1's existing catalog.
    let too_many: Vec<ProviderModelCatalog> = (0..9)
        .map(|i| ProviderModelCatalog {
            provider: AgentCli::Codex,
            models: vec![ProviderModelInfo {
                id: format!("m-{i}"),
                display_name: None,
                is_default: false,
                supported_efforts: vec![],
                default_effort: None,
            }],
            updated_at: 500,
        })
        .collect();
    f.store
        .record_worker_model_catalog("w1", &too_many)
        .unwrap();

    let catalogs = f.store.aggregated_provider_models(300).unwrap();
    let providers: Vec<AgentCli> = catalogs.iter().map(|c| c.provider).collect();
    assert_eq!(
        providers,
        vec![AgentCli::Codex, AgentCli::Claude, AgentCli::Antigravity]
    );

    let codex = &catalogs[0];
    assert_eq!(codex.updated_at, 200);
    assert!(codex.models.iter().all(|m| m.id != "stale-only-model"));
    let gpt54 = codex.models.iter().find(|m| m.id == "gpt-5.4").unwrap();
    assert_eq!(gpt54.display_name.as_deref(), Some("GPT-5.4"));
    assert!(gpt54.is_default);
    assert_eq!(gpt54.default_effort.as_deref(), Some("high"));
    assert_eq!(gpt54.supported_efforts.len(), 4);
    for effort in ["low", "medium", "high", "xhigh"] {
        assert!(gpt54.supported_efforts.iter().any(|e| e == effort));
    }
    // Case-sensitive exact ID check.
    assert!(codex.models.iter().any(|m| m.id == "GPT-5.4"));
    assert!(codex.models.iter().any(|m| m.id == "gpt-5.3-codex"));

    // Re-registering clears cached model catalog telemetry.
    f.store.register_worker(&worker("w1", 2)).unwrap();
    let after_reregister = f.store.aggregated_provider_models(300).unwrap();
    let providers_after: Vec<AgentCli> = after_reregister.iter().map(|c| c.provider).collect();
    assert_eq!(providers_after, vec![AgentCli::Codex, AgentCli::Claude]);
}

#[test]
fn quota_defer_blocks_claim_and_auto_wakes_without_burning_attempt() {
    let f = Fixture::new();
    let mut run = new_run("factory");
    run.required_tags = vec!["rust".into()];
    f.store.enqueue(&run).unwrap();
    f.store.register_worker(&worker("w", 2)).unwrap();

    let claimed = f
        .store
        .claim_next_run("w", &["rust".into()], 90)
        .unwrap()
        .unwrap();
    assert_eq!(claimed.run.attempts, 1);
    assert_eq!(claimed.run.retry_after, None);

    // Mismatched run_id returns Invalid.
    assert!(matches!(
        f.store
            .defer_run_for_quota(Uuid::new_v4(), &claimed.lease, i64::MAX, "429"),
        Err(StoreError::Invalid(_))
    ));

    // Wrong lease token fails closed with LostLease.
    let mut bad_lease = claimed.lease.clone();
    bad_lease.token = Uuid::new_v4();
    assert!(matches!(
        f.store
            .defer_run_for_quota(run.run_id, &bad_lease, i64::MAX, "429"),
        Err(StoreError::LostLease)
    ));

    // Valid lease defers run, clamps retry_after to <= now + 86_400, releases lease, decrements attempts.
    let now: i64 = f
        .store
        .connection()
        .unwrap()
        .query_row("SELECT unixepoch()", [], |r| r.get(0))
        .unwrap();
    let clamped = f
        .store
        .defer_run_for_quota(
            run.run_id,
            &claimed.lease,
            now + 999_999,
            "rate limit\nhit\tfor codex",
        )
        .unwrap();
    assert!(clamped >= now + 86_400 && clamped <= now + 86_405);

    // Lease is gone, worker active_run_id is cleared, and run is queued with attempts=0 + retry_after.
    assert!(!f.store.has_active_leases(Some("w")).unwrap());
    let workers = f.store.workers(60, 120).unwrap();
    assert_eq!(workers[0].active_run_id, None);
    let deferred = f.store.get_run(run.run_id).unwrap().unwrap();
    assert_eq!(deferred.status, RunStatus::Queued);
    assert_eq!(deferred.phase, RunPhase::Queued);
    assert_eq!(deferred.attempts, 0);
    assert_eq!(deferred.assigned_worker_id, None);
    assert_eq!(deferred.retry_after, Some(clamped));

    // Deferring again with the already-released lease fails closed with LostLease.
    assert!(matches!(
        f.store
            .defer_run_for_quota(run.run_id, &claimed.lease, now + 60, "again"),
        Err(StoreError::LostLease)
    ));

    // Reap does not disturb deferred queued runs; wake returns 0 while retry_after is in the future.
    assert_eq!(f.store.reap_expired_leases().unwrap(), 0);
    assert_eq!(f.store.wake_quota_deferred_runs().unwrap(), 0);

    // claim_next_run returns None while retry_after > now.
    assert!(
        f.store
            .claim_next_run("w", &["rust".into()], 90)
            .unwrap()
            .is_none()
    );

    // Move retry_after into the past and wake.
    f.store
        .connection()
        .unwrap()
        .execute(
            "UPDATE runs SET retry_after = unixepoch() - 1 WHERE run_id = ?",
            [run.run_id.to_string()],
        )
        .unwrap();
    assert_eq!(f.store.wake_quota_deferred_runs().unwrap(), 1);
    assert_eq!(f.store.wake_quota_deferred_runs().unwrap(), 0);

    let woken = f.store.get_run(run.run_id).unwrap().unwrap();
    assert_eq!(woken.retry_after, None);
    assert_eq!(woken.status, RunStatus::Queued);

    let events = f.store.events(run.run_id).unwrap();
    assert!(events.iter().any(|e| {
        e.phase == RunPhase::Queued
            && e.message
                .starts_with(&format!("[quota] waiting for provider quota reset (retry_after={clamped}): rate limit hit for codex"))
    }));
    assert!(events.iter().any(|e| {
        e.phase == RunPhase::Queued
            && e.message == "[quota] quota reset reached; re-queued for execution"
    }));

    // Immediately claimable after wake, with attempts incremented back to 1.
    let reclaimed = f
        .store
        .claim_next_run("w", &["rust".into()], 90)
        .unwrap()
        .unwrap();
    assert_eq!(reclaimed.run.request.run_id, run.run_id);
    assert_eq!(reclaimed.run.attempts, 1);
    assert_eq!(reclaimed.run.retry_after, None);

    // Also verify lower-bound clamping (retry_after in the past clamps to now + 1),
    // fallback message for blank reasons, start_local_attempt resume clearing retry_after,
    // and expired lease failing closed with LostLease.
    let past_clamped = f
        .store
        .defer_run_for_quota(run.run_id, &reclaimed.lease, 0, "   ")
        .unwrap();
    assert!(past_clamped > now);
    let events_after = f.store.events(run.run_id).unwrap();
    assert!(
        events_after
            .last()
            .unwrap()
            .message
            .ends_with(": provider quota exhausted")
    );

    let resumed_lease = f.store.start_local_attempt(&run, "w", 90, true).unwrap();
    assert_eq!(
        f.store.get_run(run.run_id).unwrap().unwrap().retry_after,
        None
    );

    f.expire(&resumed_lease);
    assert!(matches!(
        f.store
            .defer_run_for_quota(run.run_id, &resumed_lease, now + 60, "expired"),
        Err(StoreError::LostLease)
    ));
}

#[test]
fn rollback_safe_migration_adds_m2b_columns_without_bumping_user_version() {
    let f = Fixture::new();
    f.store
        .connection()
        .unwrap()
        .execute_batch(
            "ALTER TABLE workers DROP COLUMN model_catalog_json;
             ALTER TABLE workers DROP COLUMN model_catalog_sampled_at;
             ALTER TABLE runs DROP COLUMN retry_after;",
        )
        .unwrap();

    let migrated = SqliteStore::open(&f.path).unwrap();
    let version: u32 = migrated
        .connection()
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1);

    migrated.register_worker(&worker("w", 1)).unwrap();
    migrated
        .record_worker_model_catalog(
            "w",
            &[ProviderModelCatalog {
                provider: AgentCli::Codex,
                models: vec![ProviderModelInfo {
                    id: "gpt-5.4".into(),
                    display_name: None,
                    is_default: true,
                    supported_efforts: vec!["high".into()],
                    default_effort: Some("high".into()),
                }],
                updated_at: 42,
            }],
        )
        .unwrap();
    assert_eq!(migrated.aggregated_provider_models(300).unwrap().len(), 1);

    let run = new_run("factory");
    migrated.enqueue(&run).unwrap();
    assert_eq!(
        migrated.get_run(run.run_id).unwrap().unwrap().retry_after,
        None
    );
}

#[test]
fn historical_packet_cannot_authorize_a_new_draft() {
    let f = Fixture::new();
    let mut run = new_run("factory");
    run.options.draft_pr = true;
    f.store.register_worker(&worker("w", 1)).unwrap();
    f.store.enqueue(&run).unwrap();
    let lease = f.store.acquire_lease(run.run_id, "w", 90).unwrap().unwrap();
    let mut packet = proof(&run, RunStatus::Pass);
    assert!(packet.verification_attempts.is_empty());
    packet.pr_url = Some("https://example.invalid/pull/1".into());
    assert!(
        f.store
            .complete_run(&lease, RunStatus::Pass, Some(&packet))
            .is_err()
    );
    assert_eq!(
        f.store.get_run(run.run_id).unwrap().unwrap().status,
        RunStatus::Running
    );
}

#[test]
fn only_the_current_lease_can_reserve_one_verified_draft() {
    let f = Fixture::new();
    let (_, plain) = f.claimed();
    assert!(f.store.delivery(&plain, DeliveryAction::Inspect).is_err());
    let mut run = new_run("other");
    run.max_attempts = 2;
    run.options.draft_pr = true;
    f.store.enqueue(&run).unwrap();
    let first = f.store.acquire_lease(run.run_id, "w", 90).unwrap().unwrap();
    let mut packet = proof(&run, RunStatus::Running);
    assert!(
        f.store
            .delivery(&first, DeliveryAction::Prepare(Box::new(packet.clone())))
            .is_err()
    );
    let plan =
        VerificationPlan::for_candidate(run.run_id, run.blueprint, "base", "tree", "policy".into());
    let mut attempt = VerificationAttempt::new(plan.clone()).unwrap();
    for gate in &plan.required {
        attempt.record(gate, GateOutcome::Pass)
    }
    packet.verification_attempts.push(attempt);
    packet.review.results.push(ReviewerSummary {
        role: ReviewRole::Qa,
        cli: AgentCli::Claude,
        error: None,
        review: Some(StructuredReview {
            verdict: ReviewVerdict::Pass,
            summary: "verified".into(),
            findings: vec![],
        }),
    });
    let prepare = || DeliveryAction::Prepare(Box::new(packet.clone()));
    f.store.delivery(&first, prepare()).unwrap();
    f.expire(&first);
    let db = SqliteStore::open(&f.path).unwrap();
    db.reap_expired_leases().unwrap();
    db.register_worker(&worker("replacement", 1)).unwrap();
    let second = db
        .acquire_lease(run.run_id, "replacement", 90)
        .unwrap()
        .unwrap();
    let request = || DeliveryAction::Request {
        commit: "commit".into(),
    };
    assert!(matches!(
        db.delivery(&first, request()),
        Err(StoreError::LostLease)
    ));
    assert!(db.delivery(&second, prepare()).is_err());
    assert!(
        db.delivery(
            &second,
            DeliveryAction::Request {
                commit: "changed".into()
            }
        )
        .is_err()
    );
    assert!(db.delivery(&second, request()).unwrap().unwrap().requested);
    assert!(db.delivery(&second, request()).is_err());
    packet.status = RunStatus::Pass;
    packet.pr_url = Some("https://fixture.invalid/pull/1".into());
    packet.commit_sha = Some("other".into());
    assert!(
        db.complete_run(&second, RunStatus::Pass, Some(&packet))
            .is_err()
    );
}
