//! Bundled SQLite coordinator store. Each mutation is a short, synchronous transaction.
mod db;
mod limits;
mod providers;
mod queue;
mod secrets;
mod usage;

pub use factory_core::TranscriptUsageRecord;
pub use limits::LimitsReport;
pub use secrets::{SecretStoreError, ServerSecretStore};
pub use usage::{TranscriptTarget, UsageReport, UsageWindow};

use db::*;
use factory_core::*;
use queue::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::BTreeMap, sync::Mutex};

pub struct SqliteStore {
    db: Mutex<Connection>,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("worker is not registered")]
    UnknownWorker,
    #[error("attempt lease expired or reassigned")]
    LostLease,
    #[error("store mutex poisoned")]
    Poisoned,
}
pub type Result<T> = std::result::Result<T, StoreError>;

impl SqliteStore {
    pub fn report_heartbeat(
        &self,
        worker_id: &str,
        resources: Option<&WorkerResources>,
        accounts: Option<&[AccountTelemetry]>,
        plan_limits: Option<&[ProviderPlanLimits]>,
    ) -> Result<()> {
        let resources = resources.filter(|sample| sample.is_valid());
        let plan_limits = plan_limits.filter(|limits| ProviderPlanLimits::valid_sample(limits));
        if self.connection()?.execute(
            "UPDATE workers SET last_heartbeat_at=unixepoch(),
                resources_json=coalesce(?1, resources_json),
                accounts_json=coalesce(?2, accounts_json),
                accounts_sampled_at=CASE WHEN ?2 IS NOT NULL THEN unixepoch() ELSE accounts_sampled_at END,
                plan_limits_json=coalesce(?3, plan_limits_json),
                plan_limits_sampled_at=CASE WHEN ?3 IS NOT NULL THEN unixepoch() ELSE plan_limits_sampled_at END
                WHERE worker_id=?4",
            params![
                resources.map(serde_json::to_string).transpose()?,
                accounts.map(serde_json::to_string).transpose()?,
                plan_limits.map(serde_json::to_string).transpose()?,
                worker_id
            ],
        )? == 0
        {
            return Err(StoreError::UnknownWorker);
        }
        Ok(())
    }
    fn register(&self, w: &WorkerRegistration, accepts_pull: bool) -> Result<()> {
        if w.worker_id.trim().is_empty() || w.max_concurrency == 0 {
            return Err(StoreError::Invalid("invalid worker registration"));
        }
        self.connection()?.execute(
            "INSERT INTO workers(worker_id, label, t3_environment_id, os, arch, tags_json,
                max_concurrency, last_heartbeat_at, build_id, accepts_pull)
                VALUES(?,?,?,?,?,?,?, unixepoch(),?,?)
                ON CONFLICT(worker_id) DO UPDATE
                SET label=excluded.label, t3_environment_id=excluded.t3_environment_id, os=excluded.os,
                arch=excluded.arch, tags_json=excluded.tags_json, max_concurrency=excluded.max_concurrency,
                last_heartbeat_at=excluded.last_heartbeat_at, build_id=excluded.build_id,
                claim_tags_json=NULL, accepts_pull=excluded.accepts_pull,
                accounts_json=NULL, accounts_sampled_at=NULL,
                plan_limits_json=NULL, plan_limits_sampled_at=NULL,
                model_catalog_json=NULL, model_catalog_sampled_at=NULL",
            params![
                w.worker_id,
                w.label,
                w.t3_environment_id,
                w.os,
                w.arch,
                serde_json::to_string(&w.tags)?,
                w.max_concurrency,
                w.build_id,
                accepts_pull,
            ],
        )?;
        Ok(())
    }
}

impl StateStore for SqliteStore {
    type Error = StoreError;
    fn enqueue(&self, run: &NewRun) -> Result<()> {
        self.write(|db| enqueue(db, run))
    }
    fn get_run(&self, id: Uuid) -> Result<Option<RunRecord>> {
        get_run(&*self.connection()?, id)
    }
    fn list_runs(
        &self,
        repo: Option<&str>,
        status: Option<RunStatus>,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<RunRecord>> {
        list(
            &*self.connection()?,
            &format!(
                "SELECT {RUN_COLUMNS}
                FROM runs
                WHERE (?1 IS NULL OR repo=?1) AND (?2 IS NULL OR status=?2)
                ORDER BY created_at DESC, rowid DESC LIMIT ?3 OFFSET ?4"
            ),
            params![repo, status.map(name).transpose()?, limit, offset],
            read_run,
        )
    }
    fn get_latest_by_repo(&self) -> Result<Vec<RunRecord>> {
        list(
            &*self.connection()?,
            &format!(
                "SELECT {RUN_COLUMNS}
            FROM (SELECT *, row_number() OVER(PARTITION BY repo
            ORDER BY created_at DESC, rowid DESC) AS rank
            FROM runs)
            WHERE rank=1
            ORDER BY repo"
            ),
            [],
            read_run,
        )
    }
    fn cancel_run(&self, id: Uuid) -> Result<bool> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE runs
                SET status='interrupted', phase='failed', assigned_worker_id=NULL,
                    retry_after=NULL, updated_at=unixepoch()
                WHERE run_id=? AND status IN ('queued','running')",
                [id.to_string()],
            )?;
            if changed > 0 {
                forget_lease(db, id)?;
                event(db, id, RunPhase::Failed, "cancelled")?;
            }
            Ok(changed > 0)
        })
    }
    fn append_event(&self, lease: &Lease, phase: RunPhase, message: &str) -> Result<()> {
        if matches!(phase, RunPhase::Queued | RunPhase::Done | RunPhase::Failed) {
            return Err(StoreError::Invalid(
                "use run lifecycle operation for terminal or queued phase",
            ));
        }
        self.write(|db| {
            require_lease(db, lease)?;
            db.execute(
                "UPDATE runs
                SET repairs=repairs+(phase<>?1 AND ?1 IN ('repairing','review_fixing')), phase=?1,
                updated_at=unixepoch()
                WHERE run_id=?2",
                params![name(phase)?, lease.run_id.to_string()],
            )?;
            event(db, lease.run_id, phase, message)
        })
    }
    fn events(&self, id: Uuid) -> Result<Vec<RunEvent>> {
        list(
            &*self.connection()?,
            "SELECT sequence, phase, message, created_at
            FROM run_events
            WHERE run_id=?
            ORDER BY sequence",
            [id.to_string()],
            |r| {
                Ok(RunEvent {
                    sequence: r.get(0)?,
                    run_id: id,
                    phase: named(r, 1)?,
                    message: r.get(2)?,
                    created_at: r.get(3)?,
                })
            },
        )
    }

    fn record_turn(
        &self,
        lease: &Lease,
        turn: &Turn,
        findings: &[StructuredFinding],
    ) -> Result<()> {
        validate_turn(turn, findings)?;
        self.write(|db| record_turn(db, lease, turn, findings))
    }
    fn record_transcript_usage(&self, record: &TranscriptUsageRecord) -> Result<bool> {
        self.upsert_transcript_usage(record)
    }
    fn turns(&self, id: Uuid) -> Result<Vec<Turn>> {
        list(
            &*self.connection()?,
            &format!("SELECT {TURN_COLUMNS} FROM turns WHERE run_id=? ORDER BY rowid"),
            [id.to_string()],
            read_turn,
        )
    }
    fn findings(
        &self,
        repo: Option<&str>,
        id: Option<Uuid>,
        severity: Option<FindingSeverity>,
        limit: u32,
    ) -> Result<Vec<StoredFinding>> {
        list(
            &*self.connection()?,
            &format!("SELECT {FINDING_COLUMNS}, run_id, turn_id
                FROM findings
                WHERE (?1 IS NULL OR repo=?1) AND (?2 IS NULL OR run_id=?2) AND (?3 IS NULL OR severity=?3)
                ORDER BY id DESC LIMIT ?4"),
            params![
                repo,
                id.map(|v| v.to_string()),
                severity.map(name).transpose()?,
                limit
            ],
            |r| {
                Ok(StoredFinding {
                    run_id: named(r, 5)?,
                    turn_id: named(r, 6)?,
                    finding: read_finding(r)?,
                })
            },
        )
    }
    fn complete_run(
        &self,
        lease: &Lease,
        status: RunStatus,
        proof: Option<&ProofPacket>,
    ) -> Result<()> {
        self.complete_run_with_turns(lease, status, proof, &[])
    }
    fn complete_run_with_turns(
        &self,
        lease: &Lease,
        status: RunStatus,
        proof: Option<&ProofPacket>,
        turns: &[(Turn, Vec<StructuredFinding>)],
    ) -> Result<()> {
        if !status.is_terminal() {
            return Err(StoreError::Invalid("expected terminal run status"));
        }
        for (turn, findings) in turns {
            validate_turn(turn, findings)?;
        }
        // One IMMEDIATE transaction: any rejection below rolls back every turn recorded here.
        self.write(|db| {
            require_lease(db, lease)?;
            check_proof(db, lease, status, proof)?;
            for (turn, findings) in turns {
                record_turn(db, lease, turn, findings)?;
            }
            complete(db, lease, status, proof)
        })
    }
    fn put_artifact(&self, media_type: &str, bytes: &[u8]) -> Result<String> {
        let hash = sha256(bytes);
        self.connection()?.execute(
            "INSERT INTO artifacts(sha256, media_type, bytes)
                VALUES(?,?,?)
                ON CONFLICT(sha256) DO NOTHING",
            params![hash, media_type, bytes],
        )?;
        Ok(hash)
    }
    fn get_artifact(&self, hash: &str) -> Result<Option<Artifact>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT sha256, media_type, bytes FROM artifacts WHERE sha256=?",
                [hash],
                |r| {
                    Ok(Artifact {
                        sha256: r.get(0)?,
                        media_type: r.get(1)?,
                        bytes: r.get(2)?,
                    })
                },
            )
            .optional()?)
    }
    fn cache_clean_check(&self, key: &str) -> Result<()> {
        self.connection()?.execute(
            "INSERT INTO check_cache(key)
            VALUES(?)
            ON CONFLICT(key) DO UPDATE
            SET checked_at=unixepoch()",
            [key],
        )?;
        Ok(())
    }
    fn has_clean_check(&self, key: &str) -> Result<bool> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM check_cache WHERE key=?)",
            [key],
            |r| r.get(0),
        )?)
    }
    fn register_worker(&self, w: &WorkerRegistration) -> Result<()> {
        self.register(w, true)
    }
    fn register_local_worker(&self, w: &WorkerRegistration) -> Result<()> {
        self.register(w, false)
    }
    fn heartbeat(&self, worker_id: &str, resources: Option<&WorkerResources>) -> Result<()> {
        self.report_heartbeat(worker_id, resources, None, None)
    }
    fn workers(&self, stale: u32, offline: u32) -> Result<Vec<WorkerInfo>> {
        if stale == 0 || offline <= stale {
            return Err(StoreError::Invalid(
                "expected positive, increasing worker timeouts",
            ));
        }
        list(
            &*self.connection()?,
            "SELECT worker_id, label, t3_environment_id, os, arch, tags_json, max_concurrency,
            active_run_id, last_heartbeat_at, unixepoch()-last_heartbeat_at, build_id, resources_json
            FROM workers
            ORDER BY worker_id",
            [],
            |r| {
                let age: i64 = r.get(9)?;
                let status = if age >= i64::from(offline) {
                    WorkerStatus::Offline
                } else if age >= i64::from(stale) {
                    WorkerStatus::Stale
                } else {
                    WorkerStatus::Online
                };
                Ok(WorkerInfo {
                    registration: WorkerRegistration {
                        worker_id: r.get(0)?,
                        label: r.get(1)?,
                        t3_environment_id: r.get(2)?,
                        os: r.get(3)?,
                        arch: r.get(4)?,
                        tags: json(r, 5)?,
                        max_concurrency: r.get(6)?,
                        build_id: r.get(10)?,
                    },
                    active_run_id: optional_name(r, 7)?,
                    last_heartbeat_at: r.get(8)?,
                    status,
                    resources: optional_json(r, 11)?,
                })
            },
        )
    }
    fn claim_next_run(
        &self,
        worker: &str,
        tags: &[String],
        ttl: u32,
    ) -> Result<Option<ClaimedRun>> {
        self.write(|db| {
            claim(
                db,
                worker,
                ttl,
                ClaimRequest::Pull {
                    tags: Some(tags),
                    scheduling: &SchedulingConfig::default(),
                    devices: &BTreeMap::new(),
                },
            )
        })
    }
    fn acquire_lease(&self, id: Uuid, worker: &str, ttl: u32) -> Result<Option<Lease>> {
        self.write(|db| Ok(claim(db, worker, ttl, ClaimRequest::Specific(id))?.map(|c| c.lease)))
    }
    fn start_local_attempt(
        &self,
        run: &NewRun,
        worker: &str,
        ttl: u32,
        resume: bool,
    ) -> Result<Lease> {
        self.write(|db| {
            let id = run.run_id;
            if resume {
                reap(db)?;
                let previous = get_run(db, id)?.ok_or(StoreError::Invalid("unknown run"))?;
                if previous.request != *run
                    || matches!(
                        previous.status,
                        RunStatus::Pass | RunStatus::NoChanges | RunStatus::Running
                    )
                {
                    return Err(StoreError::Invalid("run cannot be resumed"));
                }
                db.execute(
                    "UPDATE runs SET status='queued', phase='queued', verified_tree_sha=NULL,
                    proof_packet_json=NULL, retry_after=NULL WHERE run_id=?",
                    [id.to_string()],
                )?;
            } else {
                enqueue(db, run)?;
            }
            claim(db, worker, ttl, ClaimRequest::Specific(id))?
                .map(|c| c.lease)
                .ok_or(StoreError::Invalid(
                    "local lease unavailable: check worker tags and capacity",
                ))
        })
    }
    fn renew_lease(&self, lease: &Lease, ttl: u32) -> Result<Lease> {
        if ttl == 0 {
            return Err(StoreError::Invalid("lease TTL must be positive"));
        }
        self.write(|db| {
            require_lease(db, lease)?;
            let (acquired_at, expires_at) = db
                .query_row(
                    "UPDATE leases
                    SET expires_at=unixepoch()+?
                    WHERE token=? AND expires_at>unixepoch()
                    RETURNING acquired_at, expires_at",
                    params![ttl, lease.token.to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or(StoreError::LostLease)?;
            db.execute(
                "UPDATE workers SET last_heartbeat_at=unixepoch() WHERE worker_id=?",
                [&lease.worker_id],
            )?;
            Ok(Lease {
                acquired_at,
                expires_at,
                ..lease.clone()
            })
        })
    }
    fn release_lease(&self, lease: &Lease) -> Result<()> {
        self.write(|db| {
            require_lease(db, lease)?;
            abandon(db, lease.run_id, "lease released")
        })
    }
    fn reap_expired_leases(&self) -> Result<u64> {
        self.write(|db| reap(db))
    }
    fn record_intake(&self, e: &IntakeEvent, candidate: Option<&NewRun>) -> Result<IntakeDecision> {
        if e.repo.trim().is_empty()
            || candidate.is_some_and(|r| r.repo != e.repo || r.blueprint != BlueprintKind::Bugfix)
        {
            return Err(StoreError::Invalid(
                "invalid intake repository or candidate blueprint",
            ));
        }
        let fingerprint = e.fingerprint();
        let score = e.actionability_score();
        self.write(|db| {
            let (occurrences, mut last_run_id) = db.query_row(
                "INSERT INTO intake_dedupe(fingerprint, source, repo, actionability_score)
                    VALUES(?,?,?,?)
                    ON CONFLICT(fingerprint) DO UPDATE
                    SET occurrences=occurrences+1, last_seen_at=unixepoch(),
                    actionability_score=excluded.actionability_score
                    RETURNING occurrences, last_run_id",
                params![fingerprint, name(e.source)?, e.repo, score],
                |r| Ok((r.get(0)?, optional_name(r, 1)?)),
            )?;
            let mut queued = false;
            if last_run_id.is_none()
                && let Some(run) = candidate
            {
                enqueue(db, run)?;
                db.execute(
                    "UPDATE intake_dedupe SET last_run_id=? WHERE fingerprint=?",
                    params![run.run_id.to_string(), fingerprint],
                )?;
                last_run_id = Some(run.run_id);
                queued = true;
            }
            Ok(IntakeDecision {
                fingerprint,
                occurrences,
                last_run_id,
                actionability_score: score,
                queued,
            })
        })
    }
    fn get_stats(&self, repo: Option<&str>, days: u32) -> Result<StoreStats> {
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let cutoff: i64 = tx.query_row("SELECT unixepoch()-?*86400", [days], |r| r.get(0))?;
        let (completed, passed, first, avg_repairs): (u64, u64, u64, f64) =
            tx.query_row("SELECT count(*), count(*) FILTER(WHERE status='pass'), count(*) FILTER(WHERE status='pass'
                AND attempts=1 AND repairs=0), coalesce(avg(repairs),0)
                FROM runs
                WHERE (?1 IS NULL OR repo=?1) AND updated_at>=?2 AND status NOT IN ('queued','running')", params![repo, cutoff], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
        let (total_usage, builder_cost_usd, reviewer_cost_usd) = tx.query_row(
            "SELECT coalesce(sum(cost_usd),0), coalesce(sum(t.input_tokens),0),
                coalesce(sum(t.output_tokens),0), coalesce(sum(t.cached_input_tokens),0),
                coalesce(sum(cost_usd) FILTER(WHERE role='builder'),0),
                coalesce(sum(cost_usd) FILTER(WHERE role<>'builder'),0)
                FROM turns t JOIN runs USING(run_id)
                WHERE (?1 IS NULL OR repo=?1) AND t.created_at>=?2",
            params![repo, cutoff],
            |r| Ok((usage(r, 0)?, r.get(4)?, r.get(5)?)),
        )?;
        let reviewers: BTreeMap<_, _> = list(
            &tx,
            "SELECT role, count(*), count(*) FILTER(WHERE verdict='BLOCK')
            FROM turns t JOIN runs USING(run_id)
            WHERE (?1 IS NULL OR repo=?1) AND t.created_at>=?2 AND role<>'builder'
            GROUP BY role",
            params![repo, cutoff],
            |r| {
                let turns = r.get(1)?;
                let blocks = r.get(2)?;
                Ok((
                    named(r, 0)?,
                    ReviewStats {
                        turns,
                        blocks,
                        block_rate: rate(blocks, turns),
                    },
                ))
            },
        )?
        .into_iter()
        .collect();
        let review_fixes: u64 = tx.query_row(
            "SELECT count(*) FROM (
                SELECT e.phase, lag(e.phase) OVER (PARTITION BY e.run_id ORDER BY e.sequence) AS previous
                FROM run_events e JOIN runs r USING(run_id)
                WHERE (?1 IS NULL OR r.repo=?1) AND r.updated_at>=?2 AND r.status NOT IN ('queued','running')
             ) WHERE phase='review_fixing' AND previous IS NOT 'review_fixing'",
            params![repo, cutoff], |r| r.get(0))?;
        let avg_review_fixes = rate(review_fixes, completed);
        tx.commit()?;
        Ok(StoreStats {
            completed,
            passed,
            pass_rate: rate(passed, completed),
            pass_at_one: rate(first, completed),
            avg_repairs,
            avg_review_fixes,
            total_usage,
            builder_cost_usd,
            reviewer_cost_usd,
            reviewers,
        })
    }
    fn top_recurring_block_findings(
        &self,
        repo: Option<&str>,
        days: u32,
        limit: u32,
    ) -> Result<Vec<RecurringFinding>> {
        list(
            &*self.connection()?,
            "SELECT file, title, count(*) AS n
                FROM findings
                WHERE (?1 IS NULL OR repo=?1) AND severity='BLOCK' AND created_at>=unixepoch()-?2*86400
                GROUP BY file, title
                ORDER BY n DESC, file, title LIMIT ?3",
            params![repo, days, limit],
            |r| {
                Ok(RecurringFinding {
                    file: r.get(0)?,
                    title: r.get(1)?,
                    occurrences: r.get(2)?,
                })
            },
        )
    }
}

fn validate_turn(turn: &Turn, findings: &[StructuredFinding]) -> Result<()> {
    if let Some(id) = turn.account_id.as_deref() {
        let valid = match id.split_once(':') {
            Some(("coord" | "pool", key)) => valid_provider_instance_id(key),
            Some(("ambient", hash)) => valid_ambient_account_id(hash),
            _ => id == "default",
        };
        if !valid {
            return Err(StoreError::Invalid("invalid turn account ID"));
        }
    }
    let u = turn.usage;
    if !u.cost_usd.is_finite() || u.cost_usd < 0.0 {
        return Err(StoreError::Invalid("invalid turn cost"));
    }
    if u.cached_input_tokens > u.input_tokens {
        return Err(StoreError::Invalid("cached input exceeds total input"));
    }
    if turn.verdict == Some(ReviewVerdict::Pass)
        && findings
            .iter()
            .any(|f| f.severity == FindingSeverity::Block)
    {
        return Err(StoreError::Invalid("PASS conflicts with BLOCK finding"));
    }
    Ok(())
}

/// Insert one turn and its findings and add its usage to the run. Caller holds the transaction.
fn record_turn(
    db: &Connection,
    lease: &Lease,
    turn: &Turn,
    findings: &[StructuredFinding],
) -> Result<()> {
    require_lease(db, lease)?;
    let u = turn.usage;
    let id = lease.run_id.to_string();
    let turn_id = turn.turn_id.to_string();
    let role = match turn.role {
        TurnRole::Builder => "builder".to_owned(),
        TurnRole::Reviewer(role) => name(role)?,
    };
    // Only acknowledge an exact replay. Totals and findings change once.
    if let Some(existing) = db
        .query_row(
            &format!("SELECT {TURN_COLUMNS} FROM turns WHERE run_id=? AND turn_id=?"),
            params![id, turn_id],
            read_turn,
        )
        .optional()?
    {
        let previous = list(
            db,
            &format!("SELECT {FINDING_COLUMNS} FROM findings WHERE turn_id=? ORDER BY id"),
            [turn_id],
            read_finding,
        )?;
        if &existing == turn && previous == findings {
            return Ok(());
        }
        return Err(StoreError::Invalid("turn ID reused with different payload"));
    }
    db.execute(
        "INSERT INTO turns(turn_id, run_id, role, cli, model, effort, verdict, cost_usd,
            input_tokens, output_tokens, cached_input_tokens, worker_id, account_id)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            turn_id,
            id,
            role,
            name(turn.cli)?,
            turn.model,
            turn.effort,
            turn.verdict.map(name).transpose()?,
            u.cost_usd,
            u.input_tokens,
            u.output_tokens,
            u.cached_input_tokens,
            lease.worker_id,
            turn.account_id
        ],
    )?;
    db.execute(
        "UPDATE runs
            SET total_cost_usd=total_cost_usd+?, input_tokens=input_tokens+?,
            output_tokens=output_tokens+?, cached_input_tokens=cached_input_tokens+?, updated_at=unixepoch()
            WHERE run_id=?",
        params![u.cost_usd, u.input_tokens, u.output_tokens, u.cached_input_tokens, id],
    )?;
    for f in findings {
        db.execute(
            "INSERT INTO findings(repo, run_id, turn_id, severity, file, line, title, detail) SELECT
                repo, run_id,?,?,?,?,?,?
                FROM runs
                WHERE run_id=?",
            params![
                turn_id,
                name(f.severity)?,
                f.file,
                f.line,
                f.title,
                f.detail,
                id
            ],
        )?;
    }
    Ok(())
}

/// The proof packet must identify this run and the terminal status; a pass requires one.
fn check_proof(
    db: &Connection,
    lease: &Lease,
    status: RunStatus,
    proof: Option<&ProofPacket>,
) -> Result<()> {
    let run = get_run(db, lease.run_id)?.ok_or(StoreError::Invalid("missing run"))?;
    if let Some(p) = proof {
        if p.run_id != lease.run_id
            || p.repo != run.request.repo
            || p.status != status
            || p.blueprint != run.request.blueprint
            || p.risk_tier != run.request.risk_tier
        {
            return Err(StoreError::Invalid(
                "proof packet does not identify the completed run",
            ));
        }
    } else if status == RunStatus::Pass {
        return Err(StoreError::Invalid("passing run requires proof packet"));
    }
    Ok(())
}

/// Finalize the run with its aggregated cost stamped into the proof, and release the lease.
fn complete(
    db: &Connection,
    lease: &Lease,
    status: RunStatus,
    proof: Option<&ProofPacket>,
) -> Result<()> {
    let run = get_run(db, lease.run_id)?.ok_or(StoreError::Invalid("missing run"))?;
    let proof = proof.cloned().map(|mut p| {
        p.cost = CostSummary {
            total_usd: run.usage.cost_usd,
            input_tokens: run.usage.input_tokens,
            output_tokens: run.usage.output_tokens,
            budget_usd: run.request.options.budget.max_budget_usd,
        };
        p
    });
    let phase = if matches!(status, RunStatus::Pass | RunStatus::NoChanges) {
        RunPhase::Done
    } else {
        RunPhase::Failed
    };
    db.execute(
        "UPDATE runs
            SET status=?, phase=?, verified_tree_sha=?, proof_packet_json=?,
                retry_after=NULL, updated_at=unixepoch()
            WHERE run_id=?",
        params![
            name(status)?,
            name(phase)?,
            proof.as_ref().and_then(|p| p.verified_tree_sha.as_deref()),
            proof.as_ref().map(serde_json::to_string).transpose()?,
            lease.run_id.to_string()
        ],
    )?;
    forget_lease(db, lease.run_id)?;
    event(db, lease.run_id, phase, "completed")
}

fn rate(count: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        count as f64 / total as f64
    }
}

#[cfg(test)]
mod tests;
