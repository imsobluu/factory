use crate::{Result, SqliteStore, StoreError};
use factory_core::*;
use rusqlite::{
    Connection, OptionalExtension, Params, Row, Transaction, TransactionBehavior, params,
    types::Type,
};
use serde::{Serialize, de::DeserializeOwned};
use std::{path::Path, sync::MutexGuard};

impl SqliteStore {
    pub fn has_active_leases(&self, worker_id: Option<&str>) -> Result<bool> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM leases
                WHERE expires_at > unixepoch() AND (?1 IS NULL OR worker_id = ?1))",
            [worker_id],
            |row| row.get(0),
        )?)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        const FACTORY_APP_ID: u32 = u32::from_be_bytes(*b"FAC2");
        let app_id: u32 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        match tx.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? {
            0 if app_id == 0 => {
                // Refuse to adopt an unrecognized SQLite file.
                if tx.query_row(
                    "SELECT EXISTS(SELECT 1
                    FROM sqlite_master
                    WHERE type='table' AND name NOT LIKE 'sqlite_%')",
                    [],
                    |r| r.get::<_, bool>(0),
                )? {
                    return Err(StoreError::Invalid("unrecognized database schema"));
                }
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.pragma_update(None, "application_id", FACTORY_APP_ID)?;
                tx.pragma_update(None, "user_version", 1)?;
            }
            1 if app_id == FACTORY_APP_ID => {
                // Keep the schema version readable by older binaries during a rollback.
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS transcript_usage (
                        turn_id TEXT PRIMARY KEY,
                        run_id TEXT NOT NULL REFERENCES runs,
                        repo TEXT NOT NULL,
                        worker_id TEXT NOT NULL,
                        cli TEXT NOT NULL,
                        model TEXT NOT NULL,
                        effort TEXT,
                        cost_usd REAL NOT NULL DEFAULT 0 CHECK(cost_usd>=0),
                        cache_savings_usd REAL NOT NULL DEFAULT 0 CHECK(cache_savings_usd>=0),
                        fast_usd REAL NOT NULL DEFAULT 0 CHECK(fast_usd>=0),
                        ultrafast_usd REAL NOT NULL DEFAULT 0 CHECK(ultrafast_usd>=0),
                        input_tokens INTEGER NOT NULL DEFAULT 0 CHECK(input_tokens>=0),
                        cached_input_tokens INTEGER NOT NULL DEFAULT 0 CHECK(cached_input_tokens BETWEEN 0 AND input_tokens),
                        cache_write_tokens INTEGER NOT NULL DEFAULT 0 CHECK(cache_write_tokens>=0),
                        output_tokens INTEGER NOT NULL DEFAULT 0 CHECK(output_tokens>=0),
                        transcript_sha256 TEXT NOT NULL,
                        created_at INTEGER NOT NULL DEFAULT(unixepoch())
                    ) STRICT;
                    CREATE INDEX IF NOT EXISTS transcript_usage_created ON transcript_usage(created_at);
                    CREATE INDEX IF NOT EXISTS transcript_usage_run ON transcript_usage(run_id);
                    CREATE TABLE IF NOT EXISTS provider_instances (
                        id TEXT PRIMARY KEY,
                        provider TEXT NOT NULL,
                        label TEXT NOT NULL,
                        auth_kind TEXT NOT NULL,
                        account_fingerprint TEXT,
                        display_identity TEXT,
                        priority INTEGER NOT NULL DEFAULT 100,
                        enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0, 1)),
                        expires_at INTEGER,
                        cooldown_until INTEGER,
                        last_error TEXT,
                        last_refreshed_at INTEGER,
                        created_at INTEGER NOT NULL DEFAULT(unixepoch()),
                        updated_at INTEGER NOT NULL DEFAULT(unixepoch())
                    ) STRICT;
                    CREATE INDEX IF NOT EXISTS provider_instances_lookup ON provider_instances(provider, enabled, priority);",
                )?;
                for (table, column, definition) in [
                    ("workers", "build_id", "TEXT"),
                    ("workers", "resources_json", "TEXT"),
                    ("workers", "model_catalog_json", "TEXT"),
                    ("workers", "model_catalog_sampled_at", "INTEGER"),
                    ("workers", "claim_tags_json", "TEXT"),
                    (
                        "workers",
                        "accepts_pull",
                        "INTEGER NOT NULL DEFAULT 1 CHECK(accepts_pull IN (0, 1))",
                    ),
                    ("runs", "cached_input_tokens", "INTEGER NOT NULL DEFAULT 0"),
                    ("runs", "retry_after", "INTEGER"),
                    (
                        "turns",
                        "cached_input_tokens",
                        "INTEGER NOT NULL DEFAULT 0 CHECK(cached_input_tokens BETWEEN 0 AND input_tokens)",
                    ),
                    ("turns", "worker_id", "TEXT"),
                    ("turns", "account_id", "TEXT"),
                    ("provider_instances", "display_name", "TEXT"),
                    ("provider_instances", "accent_color", "TEXT"),
                    (
                        "transcript_usage",
                        "reported_cost_usd",
                        "REAL CHECK(reported_cost_usd>=0)",
                    ),
                    (
                        "transcript_usage",
                        "cache_creation_1h_tokens",
                        "INTEGER NOT NULL DEFAULT 0 CHECK(cache_creation_1h_tokens>=0)",
                    ),
                    ("transcript_usage", "speed", "TEXT"),
                    (
                        "transcript_usage",
                        "fast_usd",
                        "REAL NOT NULL DEFAULT 0 CHECK(fast_usd>=0)",
                    ),
                    (
                        "transcript_usage",
                        "ultrafast_usd",
                        "REAL NOT NULL DEFAULT 0 CHECK(ultrafast_usd>=0)",
                    ),
                    (
                        "transcript_usage",
                        "cache_write_tokens",
                        "INTEGER NOT NULL DEFAULT 0 CHECK(cache_write_tokens>=0)",
                    ),
                ] {
                    let exists: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
                        [table, column],
                        |r| r.get(0),
                    )?;
                    if !exists {
                        tx.execute(
                            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
                            [],
                        )?;
                    }
                }
            }
            _ => return Err(StoreError::Invalid("unsupported database version")),
        }
        tx.execute_batch(include_str!("usage_sync.sql"))?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS delivery_intents (
            run_id TEXT PRIMARY KEY REFERENCES runs, proof_json TEXT NOT NULL,
            requested INTEGER NOT NULL DEFAULT 0)",
        )?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS discovery (
            repo TEXT NOT NULL, occurrence TEXT NOT NULL, token TEXT NOT NULL UNIQUE, status TEXT NOT NULL,
            expires INTEGER NOT NULL, base TEXT, report TEXT, PRIMARY KEY(repo,occurrence)
        ) STRICT;")?;
        tx.execute(
            "CREATE INDEX IF NOT EXISTS turns_created_at ON turns(created_at)",
            [],
        )?;
        tx.commit()?;
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        if mode != "wal" {
            return Err(StoreError::Invalid("database requires WAL journal mode"));
        }
        Ok(Self {
            db: std::sync::Mutex::new(db),
        })
    }

    /// Fence local cleanup against a concurrent lease acquisition or explicit resume.
    pub fn with_idle_worktree<T, E>(
        &self,
        id: Uuid,
        f: impl FnOnce(Option<RunRecord>) -> std::result::Result<T, E>,
    ) -> std::result::Result<Option<T>, E>
    where
        E: From<StoreError>,
    {
        let mut db = self.connection()?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(StoreError::from)?;
        let record = get_run(&tx, id)?;
        if record.as_ref().is_some_and(|r| !r.status.is_terminal()) {
            return Ok(None);
        }
        if let Some(run) = &record {
            let leased:bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM leases WHERE worktree_key=? AND expires_at>unixepoch())",
                [&run.request.worktree_key],|r|r.get(0)).map_err(StoreError::from)?;
            if leased {
                return Ok(None);
            }
        }
        let result = f(record)?;
        tx.commit().map_err(StoreError::from)?;
        Ok(Some(result))
    }

    pub(crate) fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| StoreError::Poisoned)
    }

    pub(crate) fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = self.connection()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }
}

pub(crate) fn name(value: impl Serialize) -> Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(name) => Ok(name),
        _ => Err(StoreError::Invalid("expected a string enum")),
    }
}
pub(crate) fn from_name<T: DeserializeOwned>(s: String, i: usize) -> rusqlite::Result<T> {
    serde_json::from_value(serde_json::Value::String(s)).map_err(|e| bad_column(i, e))
}
fn bad_column(i: usize, e: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(i, Type::Text, Box::new(e))
}
pub(crate) fn named<T: DeserializeOwned>(r: &Row, i: usize) -> rusqlite::Result<T> {
    from_name(r.get(i)?, i)
}
pub(crate) fn optional_name<T: DeserializeOwned>(r: &Row, i: usize) -> rusqlite::Result<Option<T>> {
    r.get::<_, Option<String>>(i)?
        .map(|s| from_name(s, i))
        .transpose()
}
pub(crate) fn json<T: DeserializeOwned>(r: &Row, i: usize) -> rusqlite::Result<T> {
    serde_json::from_str(&r.get::<_, String>(i)?).map_err(|e| bad_column(i, e))
}
pub(crate) fn optional_json<T: DeserializeOwned>(r: &Row, i: usize) -> rusqlite::Result<Option<T>> {
    r.get::<_, Option<String>>(i)?
        .map(|s| serde_json::from_str(&s).map_err(|e| bad_column(i, e)))
        .transpose()
}
pub(crate) fn list<T>(
    db: &Connection,
    sql: &str,
    params: impl Params,
    map: impl FnMut(&Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    Ok(db
        .prepare(sql)?
        .query_map(params, map)?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn enqueue(db: &Connection, run: &NewRun) -> Result<()> {
    if run.repo.trim().is_empty()
        || run.task.trim().is_empty()
        || run.worktree_key.trim().is_empty()
        || run.max_attempts == 0
        || run
            .options
            .budget
            .max_budget_usd
            .is_some_and(|n| !n.is_finite() || n < 0.0)
    {
        return Err(StoreError::Invalid("invalid run request"));
    }
    db.execute(
        "INSERT INTO runs(run_id, repo, task, blueprint, risk_tier, builder, required_tags_json,
            worktree_key, max_attempts, options_json, issue_json)
            VALUES(?,?,?,?,?,?,?,?,?,?,?)",
        params![
            run.run_id.to_string(),
            run.repo,
            run.task,
            name(run.blueprint)?,
            name(run.risk_tier)?,
            name(run.builder)?,
            serde_json::to_string(&run.required_tags)?,
            run.worktree_key,
            run.max_attempts,
            serde_json::to_string(&run.options)?,
            run.issue.as_ref().map(serde_json::to_string).transpose()?
        ],
    )?;
    event(db, run.run_id, RunPhase::Queued, "queued")
}

pub(crate) fn event(db: &Connection, id: Uuid, phase: RunPhase, message: &str) -> Result<()> {
    db.execute(
        "INSERT INTO run_events(run_id, phase, message) VALUES(?,?,?)",
        params![id.to_string(), name(phase)?, message],
    )?;
    Ok(())
}

pub(crate) const RUN_COLUMNS: &str =
    "run_id, repo, task, blueprint, risk_tier, builder, required_tags_json, worktree_key,
    max_attempts, options_json, issue_json, status, phase, attempts, repairs,
    assigned_worker_id, created_at, updated_at, verified_tree_sha, proof_packet_json,
    total_cost_usd, input_tokens, output_tokens, cached_input_tokens, retry_after";
pub(crate) fn read_run(r: &Row) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        request: NewRun {
            run_id: named(r, 0)?,
            repo: r.get(1)?,
            task: r.get(2)?,
            blueprint: named(r, 3)?,
            risk_tier: named(r, 4)?,
            builder: named(r, 5)?,
            required_tags: json(r, 6)?,
            worktree_key: r.get(7)?,
            max_attempts: r.get(8)?,
            options: json(r, 9)?,
            issue: optional_json(r, 10)?,
        },
        status: named(r, 11)?,
        phase: named(r, 12)?,
        attempts: r.get(13)?,
        repairs: r.get(14)?,
        assigned_worker_id: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        verified_tree_sha: r.get(18)?,
        proof_packet: optional_json(r, 19)?,
        usage: usage(r, 20)?,
        retry_after: r.get(24)?,
    })
}
pub(crate) fn usage(r: &Row, i: usize) -> rusqlite::Result<UsageMetrics> {
    Ok(UsageMetrics {
        cost_usd: r.get(i)?,
        input_tokens: r.get(i + 1)?,
        output_tokens: r.get(i + 2)?,
        cached_input_tokens: r.get(i + 3)?,
    })
}
pub(crate) fn get_run(db: &Connection, id: Uuid) -> Result<Option<RunRecord>> {
    Ok(db
        .query_row(
            &format!("SELECT {RUN_COLUMNS} FROM runs WHERE run_id=?"),
            [id.to_string()],
            read_run,
        )
        .optional()?)
}
pub(crate) const TURN_COLUMNS: &str = "turn_id, role, cli, model, effort, verdict, cost_usd, input_tokens, output_tokens, cached_input_tokens, account_id";
pub(crate) fn read_turn(r: &Row) -> rusqlite::Result<Turn> {
    let role: String = r.get(1)?;
    let role = if role == "builder" {
        TurnRole::Builder
    } else {
        TurnRole::Reviewer(from_name(role, 1)?)
    };
    Ok(Turn {
        turn_id: named(r, 0)?,
        role,
        cli: named(r, 2)?,
        model: r.get(3)?,
        effort: r.get(4)?,
        verdict: optional_name(r, 5)?,
        usage: usage(r, 6)?,
        account_id: r.get(10)?,
    })
}
pub(crate) const FINDING_COLUMNS: &str = "severity,file,line,title,detail";
pub(crate) fn read_finding(r: &Row) -> rusqlite::Result<StructuredFinding> {
    Ok(StructuredFinding {
        severity: named(r, 0)?,
        file: r.get(1)?,
        line: r.get(2)?,
        title: r.get(3)?,
        detail: r.get(4)?,
    })
}
