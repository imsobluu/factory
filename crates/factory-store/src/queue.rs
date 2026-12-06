use crate::{Result, StoreError, db::*};
use factory_core::*;
use rusqlite::{Connection, OptionalExtension, params};

pub(crate) fn refresh_worker(db: &Connection, worker_id: &str) -> Result<()> {
    db.execute(
        "UPDATE workers
        SET active_run_id=(SELECT run_id
        FROM leases
        WHERE worker_id=?1
        ORDER BY acquired_at, rowid LIMIT 1)
        WHERE worker_id=?1",
        [worker_id],
    )?;
    Ok(())
}

pub(crate) fn require_lease(db: &Connection, lease: &Lease) -> Result<()> {
    let live: bool = db.query_row(
        "SELECT EXISTS(SELECT 1
            FROM leases
            WHERE run_id=? AND worker_id=? AND worktree_key=? AND token=? AND expires_at>unixepoch())",
        params![
            lease.run_id.to_string(),
            lease.worker_id,
            lease.worktree_key,
            lease.token.to_string()
        ],
        |r| r.get(0),
    )?;
    if live {
        Ok(())
    } else {
        Err(StoreError::LostLease)
    }
}

pub(crate) fn forget_lease(db: &Connection, run_id: Uuid) -> Result<()> {
    if let Some(worker) = db
        .query_row(
            "DELETE FROM leases WHERE run_id=? RETURNING worker_id",
            [run_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        refresh_worker(db, &worker)?;
    }
    Ok(())
}

pub(crate) fn abandon(db: &Connection, id: Uuid, message: &str) -> Result<()> {
    let retry = db.query_row(
        "SELECT attempts<max_attempts FROM runs WHERE run_id=?",
        [id.to_string()],
        |r| r.get::<_, bool>(0),
    )?;
    let (status, phase) = if retry {
        (RunStatus::Queued, RunPhase::Queued)
    } else {
        (RunStatus::Interrupted, RunPhase::Failed)
    };
    db.execute(
        "UPDATE runs
            SET status=?, phase=?, assigned_worker_id=NULL, updated_at=unixepoch()
            WHERE run_id=?",
        params![name(status)?, name(phase)?, id.to_string()],
    )?;
    forget_lease(db, id)?;
    event(db, id, phase, message)
}
pub(crate) fn reap(db: &Connection) -> Result<u64> {
    let expired = list(
        db,
        "SELECT run_id FROM leases WHERE expires_at<=unixepoch()",
        [],
        |r| named(r, 0),
    )?;
    for id in &expired {
        abandon(db, *id, "lease expired")?;
    }
    Ok(expired.len() as u64)
}

pub(crate) fn claim(
    db: &Connection,
    worker_id: &str,
    reported_tags: Option<&[String]>,
    ttl: u32,
    specific: Option<Uuid>,
) -> Result<Option<ClaimedRun>> {
    if ttl == 0 {
        return Err(StoreError::Invalid("lease TTL must be positive"));
    }
    reap(db)?;
    let (registered, capacity): (Vec<String>, u32) = db
        .query_row(
            "SELECT tags_json, max_concurrency FROM workers WHERE worker_id=?",
            [worker_id],
            |r| Ok((json(r, 0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(StoreError::UnknownWorker)?;
    let active: u32 = db.query_row(
        "SELECT count(*) FROM leases WHERE worker_id=?",
        [worker_id],
        |r| r.get(0),
    )?;
    if active >= capacity {
        return Ok(None);
    }
    let tags: Vec<_> = registered
        .iter()
        .filter(|t| reported_tags.is_none_or(|live| live.contains(t)))
        .collect();
    let candidate = db
        .query_row(
            "SELECT run_id, worktree_key
                FROM runs
                WHERE status='queued' AND (?1 IS NULL OR run_id=?1)
                AND NOT EXISTS (SELECT 1
                FROM leases
                WHERE leases.worktree_key=runs.worktree_key)
                AND NOT EXISTS (SELECT value
                FROM json_each(required_tags_json) EXCEPT SELECT value
                FROM json_each(?2))
                ORDER BY created_at, rowid LIMIT 1",
            params![
                specific.map(|id| id.to_string()),
                serde_json::to_string(&tags)?
            ],
            |r| Ok((named::<Uuid>(r, 0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((id, key)) = candidate else {
        return Ok(None);
    };
    let token = Uuid::new_v4();
    let (acquired_at, expires_at) = db.query_row(
        "INSERT INTO leases(worktree_key, run_id, worker_id, token, acquired_at, expires_at)
            VALUES(?,?,?,?, unixepoch(), unixepoch()+?)
            RETURNING acquired_at, expires_at",
        params![key, id.to_string(), worker_id, token.to_string(), ttl],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    db.execute(
        "UPDATE runs
        SET status='running', attempts=attempts+1, assigned_worker_id=?, updated_at=unixepoch()
        WHERE run_id=?",
        params![worker_id, id.to_string()],
    )?;
    db.execute(
        "UPDATE workers SET last_heartbeat_at=unixepoch() WHERE worker_id=?",
        [worker_id],
    )?;
    refresh_worker(db, worker_id)?;
    event(db, id, RunPhase::Queued, "claimed")?;
    let run = get_run(db, id)?.ok_or(StoreError::Invalid("claimed run missing"))?;
    Ok(Some(ClaimedRun {
        run,
        lease: Lease {
            run_id: id,
            worktree_key: key,
            worker_id: worker_id.into(),
            token,
            acquired_at,
            expires_at,
        },
    }))
}
