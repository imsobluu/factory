use crate::{Result, StoreError, db::*};
use factory_core::*;
use rusqlite::{Connection, OptionalExtension, params};
use std::{cmp::Reverse, collections::BTreeMap};

// Give preferred workers time to poll without letting heartbeats stall the queue.
const PEER_PREFERENCE_WINDOW_SECS: u32 = 10;

impl crate::SqliteStore {
    pub fn claim_scheduled_run(
        &self,
        worker_id: &str,
        tags: Option<&[String]>,
        config: &FactoryConfig,
    ) -> Result<Option<ClaimedRun>> {
        self.write(|db| {
            claim(
                db,
                worker_id,
                config.factory.lease_ttl_sec,
                ClaimRequest::Pull {
                    tags,
                    scheduling: &config.factory.scheduling,
                    devices: &config.fleet.devices,
                },
            )
        })
    }
}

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

pub(crate) enum ClaimRequest<'a> {
    Pull {
        tags: Option<&'a [String]>,
        scheduling: &'a SchedulingConfig,
        devices: &'a BTreeMap<String, FleetDeviceConfig>,
    },
    Specific(Uuid),
}

struct ClaimWorker {
    id: String,
    tags: Vec<String>,
    capacity: u32,
    active: u32,
    resources: Option<WorkerResources>,
}

impl ClaimWorker {
    fn pressure(&self, limits: &SchedulingConfig) -> Option<&'static str> {
        let sample = self.resources.as_ref()?;
        if u128::from(sample.mem_used_bytes) * 100
            > u128::from(sample.mem_total_bytes) * u128::from(limits.max_mem_usage_pct)
        {
            Some("memory")
        } else if u128::from(sample.disk_free_bytes) * 100
            < u128::from(sample.disk_total_bytes) * u128::from(limits.min_free_disk_pct)
        {
            Some("disk")
        } else {
            None
        }
    }

    fn rank(
        &self,
        devices: &BTreeMap<String, FleetDeviceConfig>,
    ) -> (f64, Reverse<u32>, Reverse<Option<f64>>) {
        let weight = devices
            .get(&self.id)
            .map_or(1, |device| device.weight.get());
        let utilization = f64::from(self.active) / f64::from(self.capacity) / f64::from(weight);
        let headroom = self.resources.as_ref().map(|sample| {
            let ram = (sample.mem_total_bytes - sample.mem_used_bytes) as f64
                / sample.mem_total_bytes as f64;
            sample
                .cpu_usage_pct
                .map_or(ram, |cpu| (ram + (1.0 - f64::from(cpu) / 100.0)) / 2.0)
        });
        (utilization, Reverse(weight), Reverse(headroom))
    }
}

pub(crate) fn claim(
    db: &Connection,
    worker_id: &str,
    ttl: u32,
    request: ClaimRequest<'_>,
) -> Result<Option<ClaimedRun>> {
    if ttl == 0 {
        return Err(StoreError::Invalid("lease TTL must be positive"));
    }
    reap(db)?;
    let peer_ttl = matches!(request, ClaimRequest::Pull { .. }).then_some(ttl);
    let workers = list(
        db,
        "SELECT worker_id,
            CASE WHEN worker_id=?1 THEN tags_json ELSE coalesce(claim_tags_json, tags_json) END,
            max_concurrency, (SELECT count(*) FROM leases WHERE leases.worker_id=workers.worker_id) AS active,
            resources_json
        FROM workers
        WHERE worker_id=?1 OR (accepts_pull AND last_heartbeat_at>unixepoch()-?2 AND active<max_concurrency)",
        params![worker_id, peer_ttl],
        |r| {
            Ok(ClaimWorker {
                id: r.get(0)?,
                tags: json(r, 1)?,
                capacity: r.get(2)?,
                active: r.get(3)?,
                resources: optional_json::<WorkerResources>(r, 4)?.filter(WorkerResources::is_valid),
            })
        },
    )?;
    let worker = workers
        .iter()
        .find(|w| w.id == worker_id)
        .ok_or(StoreError::UnknownWorker)?;
    let (reported_tags, specific) = match request {
        ClaimRequest::Pull { tags, .. } => (tags, None),
        ClaimRequest::Specific(id) => (None, Some(id)),
    };
    let tags: Vec<_> = worker
        .tags
        .iter()
        .filter(|t| reported_tags.is_none_or(|live| live.contains(t)))
        .collect();
    let tags_json = serde_json::to_string(&tags)?;
    let mut better_peers = Vec::new();
    if let ClaimRequest::Pull {
        scheduling,
        devices,
        ..
    } = request
    {
        db.execute(
            "UPDATE workers SET claim_tags_json=?2, accepts_pull=1
            WHERE worker_id=?1 AND (claim_tags_json IS NOT ?2 OR NOT accepts_pull)",
            params![worker_id, tags_json],
        )?;
        if let Some(pressure) = worker.pressure(scheduling) {
            tracing::debug!(worker_id, pressure, resources = ?worker.resources,
                max_mem_usage_pct = scheduling.max_mem_usage_pct,
                min_free_disk_pct = scheduling.min_free_disk_pct,
                "worker claim deferred due to resource pressure");
            return Ok(None);
        }
        let rank = worker.rank(devices);
        better_peers.extend(workers.iter().filter_map(|peer| {
            if peer.id == worker_id || peer.pressure(scheduling).is_some() {
                return None;
            }
            let peer_rank = peer.rank(devices);
            (peer_rank < rank).then_some((
                peer,
                if peer_rank.0 != rank.0 {
                    "weighted lease utilization"
                } else if peer_rank.1 != rank.1 {
                    "scheduling weight"
                } else {
                    "resource headroom"
                },
            ))
        }));
    }
    if worker.active >= worker.capacity {
        return Ok(None);
    }
    let Some((id, key)) = select_run(db, worker_id, &tags_json, specific, &better_peers)? else {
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

fn select_run(
    db: &Connection,
    worker_id: &str,
    tags_json: &str,
    specific: Option<Uuid>,
    better_peers: &[(&ClaimWorker, &str)],
) -> Result<Option<(Uuid, String)>> {
    let mut query = db.prepare(
        "SELECT run_id, worktree_key, required_tags_json, updated_at>unixepoch()-?3
        FROM runs
        WHERE status='queued' AND (?1 IS NULL OR run_id=?1)
        AND NOT EXISTS (SELECT 1 FROM leases WHERE leases.worktree_key=runs.worktree_key)
        AND NOT EXISTS (SELECT value FROM json_each(required_tags_json)
            EXCEPT SELECT value FROM json_each(?2))
        ORDER BY created_at, rowid",
    )?;
    let mut rows = query.query(params![
        specific.map(|id| id.to_string()),
        tags_json,
        PEER_PREFERENCE_WINDOW_SECS,
    ])?;
    let mut logged = false;
    while let Some(row) = rows.next()? {
        if !better_peers.is_empty() && row.get::<_, bool>(3)? {
            let required: Vec<String> = json(row, 2)?;
            if let Some((peer, reason)) = better_peers
                .iter()
                .find(|(peer, _)| required.iter().all(|t| peer.tags.contains(t)))
            {
                if !logged {
                    let run_id: String = row.get(0)?;
                    tracing::debug!(worker_id, preferred_worker_id = %peer.id, run_id, reason,
                        "run claim deferred for a better-ranked online worker");
                    logged = true;
                }
                continue;
            }
        }
        return Ok(Some((named(row, 0)?, row.get(1)?)));
    }
    Ok(None)
}
