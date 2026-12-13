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

    pub fn defer_run_for_quota(
        &self,
        run_id: Uuid,
        lease: &Lease,
        retry_after: i64,
        reason: &str,
    ) -> Result<i64> {
        if lease.run_id != run_id {
            return Err(StoreError::Invalid("lease does not match run"));
        }
        let sanitized_reason = sanitize_quota_reason(reason);
        self.write(|db| {
            require_lease(db, lease)?;
            let now: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
            let clamped = retry_after.clamp(now.saturating_add(1), now.saturating_add(86_400));
            forget_lease(db, run_id)?;
            db.execute(
                "UPDATE runs
                SET status='queued', phase='queued', assigned_worker_id=NULL,
                    attempts=MAX(0, attempts - 1), retry_after=?1, updated_at=unixepoch()
                WHERE run_id=?2",
                params![clamped, run_id.to_string()],
            )?;
            let message = format!(
                "[quota] waiting for provider quota reset (retry_after={clamped}): {sanitized_reason}"
            );
            event(db, run_id, RunPhase::Queued, &message)?;
            Ok(clamped)
        })
    }

    pub fn wake_quota_deferred_runs(&self) -> Result<u64> {
        self.write(|db| {
            let ready: Vec<Uuid> = list(
                db,
                "SELECT run_id
                FROM runs
                WHERE status='queued' AND retry_after IS NOT NULL AND retry_after <= unixepoch()
                ORDER BY retry_after ASC, created_at ASC, rowid ASC",
                [],
                |r| named(r, 0),
            )?;
            for run_id in &ready {
                db.execute(
                    "UPDATE runs SET retry_after=NULL, updated_at=unixepoch() WHERE run_id=?",
                    [run_id.to_string()],
                )?;
                event(
                    db,
                    *run_id,
                    RunPhase::Queued,
                    "[quota] quota reset reached; re-queued for execution",
                )?;
            }
            Ok(ready.len() as u64)
        })
    }
}

fn sanitize_quota_reason(reason: &str) -> String {
    let cleaned = reason
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "provider quota exhausted".to_owned();
    }
    const MAX_LEN: usize = 240;
    let mut out = String::new();
    for ch in trimmed.chars() {
        if out.len() + ch.len_utf8() > MAX_LEN {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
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
            SET status=?, phase=?, assigned_worker_id=NULL, retry_after=NULL, updated_at=unixepoch()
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
    online: bool,
    accepts_pull: bool,
}

impl ClaimWorker {
    fn rank(
        &self,
        devices: &BTreeMap<String, FleetDeviceConfig>,
        host: Option<&HostLoad>,
    ) -> (f64, Reverse<u32>, Reverse<Option<f64>>) {
        let weight = devices
            .get(&self.id)
            .map_or(1, |device| device.weight.get());
        let utilization = f64::from(self.active) / f64::from(self.capacity) / f64::from(weight);
        let mut headroom = host.map_or_else(Headroom::default, |host| host.headroom);
        if let Some(sample) = &self.resources {
            headroom.include(sample);
        }
        (utilization, Reverse(weight), Reverse(headroom.score()))
    }
}

#[derive(Clone, Copy, Default)]
struct Headroom {
    ram: Option<f64>,
    cpu: Option<f64>,
}

impl Headroom {
    fn include(&mut self, sample: &WorkerResources) {
        let ram =
            (sample.mem_total_bytes - sample.mem_used_bytes) as f64 / sample.mem_total_bytes as f64;
        self.ram = Some(self.ram.map_or(ram, |current| current.min(ram)));
        if let Some(cpu) = sample.cpu_usage_pct {
            let cpu = 1.0 - f64::from(cpu) / 100.0;
            self.cpu = Some(self.cpu.map_or(cpu, |current| current.min(cpu)));
        }
    }

    fn score(self) -> Option<f64> {
        self.ram
            .map(|ram| self.cpu.map_or(ram, |cpu| (ram + cpu) / 2.0))
    }
}

#[derive(Default)]
struct HostLoad {
    capacity: u32,
    active: u64,
    pressure: Option<&'static str>,
    headroom: Headroom,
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
    let (peer_ttl, grouped) = match &request {
        ClaimRequest::Pull { devices, .. } => (
            Some(ttl),
            devices.values().any(|device| device.host_group.is_some()),
        ),
        ClaimRequest::Specific(_) => (None, false),
    };
    let workers = list(
        db,
        "SELECT worker_id,
            CASE WHEN worker_id=?1 THEN tags_json ELSE coalesce(claim_tags_json, tags_json) END,
            max_concurrency, (SELECT count(*) FROM leases WHERE leases.worker_id=workers.worker_id) AS active,
            resources_json, coalesce(last_heartbeat_at>unixepoch()-?2, 0) AS online, accepts_pull
        FROM workers
        WHERE worker_id=?1 OR (online AND accepts_pull AND active<max_concurrency)
            OR (?3 AND (online OR active>0))",
        params![worker_id, peer_ttl, grouped],
        |r| {
            Ok(ClaimWorker {
                id: r.get(0)?,
                tags: json(r, 1)?,
                capacity: r.get(2)?,
                active: r.get(3)?,
                resources: optional_json::<WorkerResources>(r, 4)?.filter(WorkerResources::is_valid),
                online: r.get(5)?,
                accepts_pull: r.get(6)?,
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
        let mut hosts = BTreeMap::<&str, HostLoad>::new();
        for device in devices.values() {
            if let Some(group) = device.host_group.as_deref() {
                let host = hosts.entry(group).or_default();
                host.capacity = scheduling.host_groups.get(group).map_or_else(
                    || host.capacity.max(device.max_concurrency),
                    |cap| cap.get(),
                );
            }
        }
        let group_of = |id: &str| {
            devices
                .get(id)
                .and_then(|device| device.host_group.as_deref())
        };
        for member in &workers {
            if let Some(host) = group_of(&member.id).and_then(|group| hosts.get_mut(group)) {
                host.active += u64::from(member.active);
                if member.online
                    && let Some(sample) = &member.resources
                {
                    host.headroom.include(sample);
                    host.pressure = host.pressure.or_else(|| sample.pressure(scheduling));
                }
            }
        }
        let host_of = |id: &str| group_of(id).and_then(|group| hosts.get(group));
        let pressure = |worker: &ClaimWorker, host: Option<&HostLoad>| {
            worker
                .resources
                .as_ref()
                .and_then(|sample| sample.pressure(scheduling))
                .or_else(|| host.and_then(|host| host.pressure))
        };
        let host = host_of(worker_id);
        if let Some(pressure) = pressure(worker, host) {
            tracing::debug!(
                worker_id,
                pressure,
                host_group = group_of(worker_id),
                max_mem_usage_pct = scheduling.max_mem_usage_pct,
                min_free_disk_pct = scheduling.min_free_disk_pct,
                "worker claim deferred due to resource pressure"
            );
            return Ok(None);
        }
        let full =
            |host: Option<&HostLoad>| host.is_some_and(|h| h.active >= u64::from(h.capacity));
        if full(host) {
            return Ok(None);
        }
        let rank = worker.rank(devices, host);
        better_peers.extend(workers.iter().filter_map(|peer| {
            let host = host_of(&peer.id);
            if peer.id == worker_id
                || !peer.online
                || !peer.accepts_pull
                || peer.active >= peer.capacity
                || full(host)
                || pressure(peer, host).is_some()
            {
                return None;
            }
            let peer_rank = peer.rank(devices, host);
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
        SET status='running', attempts=attempts+1, assigned_worker_id=?, retry_after=NULL, updated_at=unixepoch()
        WHERE run_id=?",
        params![worker_id, id.to_string()],
    )?;
    db.execute(
        "UPDATE workers SET last_heartbeat_at=unixepoch() WHERE worker_id=?",
        [worker_id],
    )?;
    refresh_worker(db, worker_id)?;
    let peers = better_peers
        .iter()
        .take(8)
        .map(|(p, reason)| (&p.id, reason))
        .collect::<Vec<_>>();
    let decision = serde_json::json!({
        "event":"claimed","worker":worker_id,"capacity":worker.capacity,
        "active_before":worker.active,"resources":worker.resources,"preferred_peers":peers
    });
    event(db, id, RunPhase::Queued, &decision.to_string())?;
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
        AND (retry_after IS NULL OR retry_after <= unixepoch())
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
