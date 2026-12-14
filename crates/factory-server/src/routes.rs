use crate::{ApiError, AppState};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use factory_core::*;
use factory_store::{SqliteStore, StoreError};
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    fs,
    io::{self, Read, Write},
    path::{Path as FsPath, PathBuf},
    time::Duration,
};
use tokio_stream::wrappers::BroadcastStream;

pub(crate) const MAX_EVIDENCE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_TASK_CHARS: usize = 32 * 1024;
const MAX_EVENT_CHARS: usize = 16 * 1024;
const MAX_ATTEMPTS_CAP: u32 = 10;
pub(crate) const DEFAULT_MAX_ATTEMPTS: u32 = 3;

// ---------------------------------------------------------------- helpers

/// Parse a snake_case/lowercase serde enum leniently (`FailVerify`, `fail-verify`, `fail_verify`).
pub(crate) fn parse_name<T: DeserializeOwned>(raw: &str) -> Option<T> {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in raw.trim().chars() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push('_');
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(if c == '-' || c == ' ' {
            '_'
        } else {
            c.to_ascii_lowercase()
        });
    }
    serde_json::from_value(Value::String(out)).ok()
}

/// Serialized name of a unit enum variant.
pub(crate) fn name_of(v: impl Serialize) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        _ => String::new(),
    }
}

pub(crate) fn clip(s: &str, max_chars: usize) -> String {
    s.char_indices()
        .nth(max_chars)
        .map_or(s, |(i, _)| &s[..i])
        .to_owned()
}

fn valid_id(id: &str) -> Result<(), ApiError> {
    factory_core::valid_worker_id(id)
        .then_some(())
        .ok_or_else(|| ApiError::bad_request("worker_id must be 1-128 chars of [A-Za-z0-9._:-]"))
}

pub(crate) fn valid_tags(tags: &[String]) -> Result<(), ApiError> {
    let ok = valid_capability_tags(tags);
    ok.then_some(())
        .ok_or_else(|| ApiError::bad_request("tags must be <=32 items of [A-Za-z0-9:._+-]"))
}

/// Optional JSON body: empty or `null` means `T::default()`.
fn optional_body<T: DeserializeOwned + Default>(body: &Bytes) -> Result<T, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice::<Option<T>>(body)
        .map(Option::unwrap_or_default)
        .map_err(|e| ApiError::bad_request(format!("invalid JSON: {e}")))
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.trim().is_empty())
}

pub(crate) fn find_repo<'a>(
    config: &'a FactoryConfig,
    name: &str,
) -> Option<(&'a String, &'a RepoConfig)> {
    config
        .repos
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name.trim()))
}

pub(crate) fn worker_thresholds(ttl: u32) -> (u32, u32) {
    (ttl, ttl.saturating_mul(3).max(ttl + 1))
}

/// Run record plus the flat aliases `ui/app.js` reads.
pub(crate) fn run_view(r: &RunRecord) -> Value {
    let mut v = serde_json::to_value(r).unwrap_or_else(|_| json!({}));
    if let Some(o) = v.as_object_mut() {
        o.insert("cost_usd".into(), json!(r.usage.cost_usd));
        o.insert("input_tokens".into(), json!(r.usage.input_tokens));
        o.insert(
            "cached_input_tokens".into(),
            json!(r.usage.cached_input_tokens),
        );
        o.insert("output_tokens".into(), json!(r.usage.output_tokens));
        o.insert("worker_id".into(), json!(r.assigned_worker_id));
        o.insert("draft_pr".into(), json!(r.request.options.draft_pr));
        o.insert(
            "branch".into(),
            json!(r.proof_packet.as_ref().and_then(|p| p.branch.clone())),
        );
    }
    v
}

fn role_name(role: TurnRole) -> String {
    match role {
        TurnRole::Builder => "builder".into(),
        TurnRole::Reviewer(r) => name_of(r),
    }
}

fn turn_view(t: &Turn) -> Value {
    json!({
        "turn_id": t.turn_id,
        "role": role_name(t.role),
        "cli": t.cli,
        "account_id": t.account_id,
        "model": t.model,
        "effort": t.effort,
        "verdict": t.verdict,
        "usage": t.usage,
        "cost_usd": t.usage.cost_usd,
        "input_tokens": t.usage.input_tokens,
        "cached_input_tokens": t.usage.cached_input_tokens,
        "output_tokens": t.usage.output_tokens,
    })
}

fn finding_view(f: &StoredFinding, repo: Option<&str>, role: Option<&str>) -> Value {
    let x = &f.finding;
    json!({
        "run_id": f.run_id,
        "turn_id": f.turn_id,
        "repo": repo,
        "role": role,
        "severity": x.severity,
        "file": x.file,
        "line": x.line,
        "title": x.title,
        "detail": x.detail,
        "message": x.title,
        "description": x.detail,
    })
}

// ---------------------------------------------------------------- health / status / workers

pub(crate) async fn health(State(s): State<AppState>) -> Result<Json<Value>, ApiError> {
    let draining = s.is_draining();
    let drained = if draining {
        // Wait for claims admitted before the drain file appeared.
        let _gate = s.claim_gate.write().await;
        !s.db(|st| st.has_active_leases(None)).await?
    } else {
        false
    };
    Ok(Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "mode": &*s.mode,
        "uptime_sec": s.started.elapsed().as_secs(),
        "db_backend": "sqlite-wal",
        "build_id": build_id(),
        "drain_supported": s.drain_file.is_some(),
        "update_trigger_supported": s.update_trigger_file.is_some(),
        "automation_paused": s.automation_paused(),
        "draining": draining,
        "drained": drained,
    })))
}

pub(crate) async fn trigger_update(State(s): State<AppState>) -> Result<Json<Value>, ApiError> {
    let Some(path) = s.update_trigger_file.as_ref() else {
        return Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "on-demand coordinator updates are not configured (set FACTORY_UPDATE_TRIGGER_FILE)",
        ));
    };
    let cooldown = std::time::Duration::from_secs(15);
    if let Ok(mut last) = s.update_trigger_last.lock() {
        let now = std::time::Instant::now();
        if let Some(prev) = *last
            && now.saturating_duration_since(prev) < cooldown
        {
            return Ok(Json(json!({
                "ok": true,
                "triggered": false,
                "throttled": true,
            })));
        }
        *last = Some(now);
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = path.as_ref().clone();
    tokio::task::spawn_blocking(move || std::fs::write(&path, format!("{ts}\n")))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|e| {
            ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("update trigger failed: {e}"),
            )
        })?;
    Ok(Json(json!({ "ok": true, "triggered": true })))
}

fn count(st: &SqliteStore, status: RunStatus) -> Result<usize, StoreError> {
    // ponytail: counts by listing; add a COUNT query to StateStore if queues grow past ~10k.
    Ok(st.list_runs(None, Some(status), 10_000, 0)?.len())
}

#[derive(Deserialize, Default)]
pub(crate) struct StatusQuery {
    #[serde(default)]
    details: bool,
}

fn checkout_details(repo: &RepoConfig, name: &str, holdouts: &FsPath, worktrees: &FsPath) -> Value {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("--no-optional-locks")
            .current_dir(&repo.path)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
    };
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]);
    let dirty = git(&["status", "--porcelain"]).map(|s| !s.is_empty());
    let count = git(&["worktree", "list", "--porcelain", "-z"]).map(|list| {
        list.split('\0')
            .filter_map(|s| s.strip_prefix("worktree "))
            .filter(|p| FsPath::new(p).starts_with(worktrees.join(name)))
            .count()
    });
    let script = holdouts.join(name).join("run.sh");
    let ready = script.symlink_metadata().is_ok_and(|m| m.is_file())
        && script
            .canonicalize()
            .ok()
            .zip(repo.path.canonicalize().ok())
            .is_some_and(|(h, r)| !h.starts_with(r));
    json!({"branch":branch, "dirty":dirty, "checks":branch.as_ref().map(|_| if repo.path.join("scripts/verify.sh").is_file(){"verify.sh"}else{"auto"}), "holdout_ready":ready, "worktrees":count})
}

pub(crate) async fn status(
    State(s): State<AppState>,
    Query(q): Query<StatusQuery>,
) -> Result<Json<Value>, ApiError> {
    let (stale, offline) = worker_thresholds(s.lease_ttl_sec());
    let (latest, active, queued, live) = s
        .db(move |st| {
            Ok((
                st.get_latest_by_repo()?,
                count(st, RunStatus::Running)?,
                count(st, RunStatus::Queued)?,
                st.workers(stale, offline)?,
            ))
        })
        .await?;
    let cfg = s.config();
    let root = s
        .runs_dir
        .parent()
        .unwrap_or(FsPath::new("."))
        .join("worktrees");
    let repos = tokio::task::spawn_blocking(move || cfg
        .repos
        .iter()
        .map(|(name, r)| {
            let last = latest.iter().find(|run| run.request.repo == *name);
            json!({
                "name": name,
                "checkout": q.details.then(|| checkout_details(r, name, &cfg.factory.holdouts_dir, &root)),
                "host": r.host,
                "public": r.public,
                "default_branch": r.default_branch,
                "build_class": r.build_class,
                "risk_tier": r.risk_tier,
                "required_tags": r.required_tags,
                "latest_run_id": last.map(|l| l.request.run_id),
                "latest_status": last.map(|l| l.status),
                "latest_phase": last.map(|l| l.phase),
                "latest_updated_at": last.map(|l| l.updated_at),
            })
        })
        .collect::<Vec<Value>>()).await.map_err(|_| ApiError::internal())?;
    let online = live
        .iter()
        .filter(|w| w.status == WorkerStatus::Online)
        .count();
    Ok(Json(json!({
        "repos": repos,
        "active_runs": active,
        "queued_runs": queued,
        "workers_online": online,
        "coordinator_build_id": build_id(),
        "target_version": s.advertised_release().map(|release| &release.target_version),
    })))
}

fn live_worker_json(
    w: &WorkerInfo,
    device: Option<(&String, &FleetDeviceConfig)>,
    host_pressure: Option<(&str, &str)>,
    scheduling: &SchedulingConfig,
) -> Value {
    let r = &w.registration;
    let resources = w
        .resources
        .as_ref()
        .filter(|_| w.status == WorkerStatus::Online);
    let resource_pressure = resources
        .and_then(|sample| sample.pressure(scheduling))
        .map(|resource| (r.worker_id.as_str(), resource))
        .or(host_pressure.filter(|_| w.status == WorkerStatus::Online));
    json!({
        "worker_id": r.worker_id,
        "build_id": r.build_id,
        "label": r.label,
        "os": r.os,
        "arch": r.arch,
        "tags": r.tags,
        "max_concurrency": r.max_concurrency,
        "t3_environment_id": r.t3_environment_id,
        "status": w.status,
        "active_run_id": w.active_run_id,
        "last_heartbeat_at": w.last_heartbeat_at,
        "resources": resources,
        "resource_pressure": resource_pressure.map(|(worker_id, resource)| json!({
            "worker_id": worker_id,
            "resource": resource,
        })),
        "device_id": device.map(|d| d.0),
        "role": device.map(|d| &d.1.role),
        "host_group": device.and_then(|(_, d)| d.host_group.as_deref()),
        "configured": device.is_some(),
        "registered": true,
    })
}

/// Configured fleet devices (offline until they register) merged with live worker rows.
pub(crate) fn merge_workers(config: &FactoryConfig, live: Vec<WorkerInfo>) -> Vec<Value> {
    let scheduling = &config.factory.scheduling;
    let mut host_pressure = std::collections::BTreeMap::new();
    for worker in live.iter().filter(|w| w.status == WorkerStatus::Online) {
        let id = &worker.registration.worker_id;
        if let Some(group) = config
            .fleet
            .devices
            .get(id)
            .and_then(|d| d.host_group.as_deref())
            && let Some(resource) = worker
                .resources
                .as_ref()
                .and_then(|r| r.pressure(scheduling))
        {
            host_pressure.entry(group).or_insert((id.clone(), resource));
        }
    }
    let mut live: Vec<Option<WorkerInfo>> = live.into_iter().map(Some).collect();
    let mut out = Vec::new();
    for (id, d) in &config.fleet.devices {
        let matched = live
            .iter_mut()
            .find(|w| {
                w.as_ref().is_some_and(|w| {
                    let r = &w.registration;
                    r.worker_id == *id
                        || (d.host_group.is_none()
                            && !config.fleet.devices.contains_key(&r.worker_id)
                            && (r.label == d.label
                                || (d.t3_environment_id.is_some()
                                    && r.t3_environment_id == d.t3_environment_id)))
                })
            })
            .and_then(Option::take);
        out.push(match matched {
            Some(w) => {
                let pressure = d
                    .host_group
                    .as_deref()
                    .and_then(|group| host_pressure.get(group));
                live_worker_json(
                    &w,
                    Some((id, d)),
                    pressure.map(|(id, resource)| (id.as_str(), *resource)),
                    scheduling,
                )
            }
            None => json!({
                "worker_id": id,
                "build_id": null,
                "label": d.label,
                "os": d.os,
                "arch": d.arch,
                "tags": d.tags,
                "max_concurrency": d.max_concurrency,
                "t3_environment_id": d.t3_environment_id,
                "status": WorkerStatus::Offline,
                "active_run_id": null,
                "last_heartbeat_at": null,
                "resources": null,
                "resource_pressure": null,
                "device_id": id,
                "role": d.role,
                "host_group": d.host_group,
                "configured": true,
                "registered": false,
            }),
        });
    }
    out.extend(
        live.into_iter()
            .flatten()
            .map(|w| live_worker_json(&w, None, None, scheduling)),
    );
    out
}

pub(crate) async fn workers(State(s): State<AppState>) -> Result<Json<Vec<Value>>, ApiError> {
    let config = s.config();
    let (stale, offline) = worker_thresholds(config.factory.lease_ttl_sec);
    let live = s.db(move |st| st.workers(stale, offline)).await?;
    Ok(Json(merge_workers(&config, live)))
}

pub(crate) async fn register_worker(
    State(s): State<AppState>,
    Json(w): Json<WorkerRegistration>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&w.worker_id)?;
    valid_tags(&w.tags)?;
    if w.build_id
        .as_deref()
        .is_some_and(|id| !valid_release_version(id))
    {
        return Err(ApiError::bad_request("invalid worker build_id"));
    }
    let worker_id = w.worker_id.clone();
    s.db(move |st| st.register_worker(&w)).await?;
    s.emit(
        "worker_updated",
        json!({ "type": "worker_registered", "worker_id": worker_id }),
    );
    Ok(Json(json!({
        "ok": true,
        "worker_id": worker_id,
        "lease_ttl_sec": s.lease_ttl_sec(),
        "heartbeat_interval_sec": s.config().factory.heartbeat_interval_sec,
    })))
}

pub(crate) async fn config_catalog(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    use axum::http::header;
    let snapshot = s.snapshot();
    let catalog = snapshot
        .catalog
        .as_ref()
        .ok_or_else(|| ApiError::not_found("catalog unavailable"))?;
    let etag = format!("\"{}\"", catalog.sha256);
    let unchanged = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag);
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (
            [(header::CONTENT_TYPE, "application/toml")],
            catalog.body.clone(),
        )
            .into_response()
    };
    response.headers_mut().insert(
        header::ETAG,
        etag.parse().map_err(|_| ApiError::internal())?,
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "private, no-cache"
            .parse()
            .map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HeartbeatBody {
    /// Leases for runs this worker is executing; each is renewed for another `lease_ttl_sec`.
    leases: Vec<Lease>,
    /// Decode telemetry separately so incompatible samples cannot block lease renewal.
    resources: Option<Value>,
    plan_limits: Option<Value>,
    model_catalogs: Option<Value>,
}

pub(crate) async fn heartbeat(
    State(s): State<AppState>,
    Path(worker_id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    valid_id(&worker_id)?;
    let HeartbeatBody {
        leases,
        resources,
        plan_limits,
        model_catalogs,
    } = optional_body(&body)?;
    if leases.len() > 64 {
        return Err(ApiError::bad_request("too many leases"));
    }
    if leases.iter().any(|l| l.worker_id != worker_id) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "lease belongs to another worker",
        ));
    }
    let snapshot = s.snapshot();
    let ttl = snapshot.effective.factory.lease_ttl_sec;
    let id = worker_id.clone();
    let release = s.advertised_release();
    let check_idle = release.is_some() && leases.is_empty();
    let resources =
        resources.and_then(|sample| serde_json::from_value::<WorkerResources>(sample).ok());
    let plan_limits = plan_limits
        .and_then(|sample| serde_json::from_value::<Vec<ProviderPlanLimits>>(sample).ok())
        .filter(|plans| !plans.is_empty() && plans.len() <= AgentCli::ALL.len() * 32);
    let model_catalogs = model_catalogs
        .and_then(|sample| serde_json::from_value::<Vec<ProviderModelCatalog>>(sample).ok())
        .filter(|catalogs| {
            let mut providers = BTreeSet::new();
            !catalogs.is_empty()
                && catalogs.len() <= AgentCli::ALL.len()
                && catalogs
                    .iter()
                    .all(|catalog| catalog.is_valid() && providers.insert(catalog.provider))
        });
    let worker_tags = snapshot
        .effective
        .fleet
        .devices
        .get(&worker_id)
        .map(|d| d.tags.clone())
        .unwrap_or_default();
    let sync_issues_repos = s.issues_heartbeat(&worker_id, &worker_tags);
    let mut event = json!({ "worker_id": worker_id });
    if let Some(sample) = resources.as_ref().filter(|sample| sample.is_valid()) {
        event["resources"] = json!(sample);
    }
    let cache = s.limits.clone();
    let (renewed, lost, idle) = s
        .db(move |st| {
            st.heartbeat(&id, resources.as_ref())?;
            if let Some(plans) = plan_limits {
                cache.observe(plans, &st.list_provider_instances()?);
            }
            if let Some(catalogs) = model_catalogs.as_deref() {
                st.record_worker_model_catalog(&id, catalogs)?;
            }
            let (mut renewed, mut lost) = (Vec::new(), Vec::new());
            for lease in &leases {
                match st.renew_lease(lease, ttl) {
                    Ok(l) => renewed.push(l),
                    // Expired, reaped or cancelled: the worker must abort that run.
                    Err(StoreError::LostLease) => lost.push(lease.run_id),
                    Err(e) => return Err(e),
                }
            }
            let idle = check_idle && !st.has_active_leases(Some(&id))?;
            Ok((renewed, lost, idle))
        })
        .await?;
    s.emit("worker_heartbeat", event);
    Ok(Json(json!({
        "ok": true,
        "worker_id": worker_id,
        "leases": renewed,
        "managed_telemetry": true,
        "sync_issues_repos": sync_issues_repos,
        "transcript_storage": true,
        "lost_run_ids": lost,
        "lease_ttl_sec": ttl,
        "update": release.filter(|_| idle && !s.is_draining()),
        "config_sha256": snapshot.catalog.as_ref().map(|catalog| &catalog.sha256),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ClaimBody {
    /// Live capability tags; intersected with the registered tags. Defaults to the registered tags.
    tags: Option<Vec<String>>,
    config_sha256: Option<String>,
}

/// `200 { run, lease }` (a `ClaimedRun`) or `204 No Content` when nothing is eligible.
pub(crate) async fn claim(
    State(s): State<AppState>,
    Path(worker_id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    valid_id(&worker_id)?;
    let ClaimBody {
        tags,
        config_sha256,
    } = optional_body(&body)?;
    let snapshot = s.snapshot();
    let digest = snapshot.catalog.as_ref().map(|catalog| &catalog.sha256);
    let with_digest = |mut response: Response| -> Result<Response, ApiError> {
        if let Some(digest) = digest {
            response.headers_mut().insert(
                "x-factory-config-sha256",
                digest.parse().map_err(|_| ApiError::internal())?,
            );
        }
        Ok(response)
    };
    if config_sha256
        .as_ref()
        .is_some_and(|expected| Some(expected) != digest)
    {
        return with_digest(StatusCode::NO_CONTENT.into_response());
    }
    if let Some(tags) = &tags {
        valid_tags(tags)?;
    }
    let id = worker_id.clone();
    let config = snapshot.effective.clone();
    let gate = s.claim_gate.clone().read_owned().await;
    if s.is_draining() || s.automation_paused() {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let claimed = s
        .db(move |st| {
            let _gate = gate;
            st.claim_scheduled_run(&id, tags.as_deref(), &config)
        })
        .await?;
    let Some(claimed) = claimed else {
        return with_digest(StatusCode::NO_CONTENT.into_response());
    };
    s.emit(
        "run_updated",
        json!({
            "type": "run_claimed",
            "run_id": claimed.run.request.run_id,
            "status": claimed.run.status,
            "worker_id": worker_id,
        }),
    );
    let digest =
        match crate::holdouts::load(&snapshot.effective, claimed.run.request.repo.clone()).await {
            Ok(body) => body.map(|body| factory_core::sha256(&body)),
            Err(_) => Some(factory_core::holdout_bundle::UNAVAILABLE.into()),
        };
    let mut response = Json(claimed).into_response();
    if let Some(digest) = digest {
        response.headers_mut().insert(
            factory_core::holdout_bundle::DIGEST_HEADER,
            digest.parse().map_err(|_| ApiError::internal())?,
        );
    }
    with_digest(response)
}

// ---------------------------------------------------------------- runs

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct RunsQuery {
    repo: Option<String>,
    status: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
}

pub(crate) async fn list_runs(
    State(s): State<AppState>,
    Query(q): Query<RunsQuery>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let status = match non_empty(q.status) {
        Some(raw) => Some(
            parse_name::<RunStatus>(&raw)
                .ok_or_else(|| ApiError::bad_request(format!("unknown status {raw}")))?,
        ),
        None => None,
    };
    let repo = non_empty(q.repo);
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);
    let runs = s
        .db(move |st| st.list_runs(repo.as_deref(), status, limit, offset))
        .await?;
    Ok(Json(runs.iter().map(run_view).collect()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateRun {
    repo: String,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    blueprint: Option<BlueprintKind>,
    #[serde(default)]
    issue: Option<Value>,
    #[serde(default)]
    risk_tier: Option<RiskTier>,
    #[serde(default)]
    builder: Option<AgentCli>,
    #[serde(default)]
    draft_pr: bool,
    #[serde(default)]
    required_tags: Vec<String>,
    #[serde(default)]
    max_attempts: Option<u32>,
    #[serde(default)]
    max_budget_usd: Option<f64>,
    #[serde(default)]
    execution: ExecutionOptions,
}

/// Validate an API enqueue request against `factory.toml`. Never enables
/// `unsafe_no_sandbox` / `allow_config_edit`; those stay CLI-only.
fn new_run(config: &FactoryConfig, req: CreateRun) -> Result<NewRun, ApiError> {
    let (repo, repo_cfg) = find_repo(config, &req.repo).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("unknown repository {}", req.repo),
        )
    })?;
    let issue = match req.issue {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(Value::Number(n)),
        Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 256 => {
            Some(Value::String(s.trim().into()))
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "issue must be a number or short string",
            ));
        }
    };
    let task = match (non_empty(req.task), &issue) {
        (Some(task), _) => task,
        (None, Some(Value::Number(n))) => format!("Resolve issue #{n}"),
        (None, Some(Value::String(s))) => format!("Resolve issue {s}"),
        _ => return Err(ApiError::bad_request("task or issue is required")),
    };
    if task.chars().count() > MAX_TASK_CHARS {
        return Err(ApiError::bad_request("task is too long"));
    }
    valid_tags(&req.required_tags)?;
    let max_attempts = req.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS);
    if !(1..=MAX_ATTEMPTS_CAP).contains(&max_attempts) {
        return Err(ApiError::bad_request("max_attempts must be 1-10"));
    }
    if req
        .max_budget_usd
        .is_some_and(|b| !b.is_finite() || b < 0.0)
    {
        return Err(ApiError::bad_request("max_budget_usd must be non-negative"));
    }
    let mut run = NewRun::new(
        repo.clone(),
        task,
        req.blueprint.unwrap_or(config.factory.default_blueprint),
        // A request may raise but never lower the repository's configured risk tier.
        req.risk_tier
            .map_or(repo_cfg.risk_tier, |t| t.max(repo_cfg.risk_tier)),
        req.builder.unwrap_or(config.factory.default_builder),
    );
    run.required_tags = repo_cfg
        .required_tags
        .iter()
        .chain(&req.required_tags)
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    run.max_attempts = max_attempts;
    run.issue = issue;
    run.options.execution = req.execution;
    config.route_builder(&mut run, req.builder);
    run.options
        .execution
        .validate(
            req.draft_pr,
            run.builder,
            config.review.cross_model_diversity,
        )
        .map_err(ApiError::bad_request)?;
    run.options.draft_pr = req.draft_pr;
    run.options.budget.max_budget_usd = req.max_budget_usd;
    Ok(run)
}

pub(crate) async fn plan_run(
    State(s): State<AppState>,
    Json(req): Json<CreateRun>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!(new_run(&s.config(), req)?)))
}

pub(crate) async fn create_run(
    State(s): State<AppState>,
    Json(req): Json<CreateRun>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let run = new_run(&s.config(), req)?;
    let id = run.run_id;
    let record = s
        .db(move |st| {
            st.enqueue(&run)?;
            st.get_run(id)
        })
        .await?
        .ok_or_else(ApiError::internal)?;
    s.emit(
        "run_updated",
        json!({ "type": "run_created", "run_id": id, "repo": record.request.repo, "status": record.status }),
    );
    Ok((StatusCode::CREATED, Json(run_view(&record))))
}

type RunDetail = (RunRecord, Vec<RunEvent>, Vec<Turn>, Vec<StoredFinding>);

pub(crate) async fn get_run(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (run, events, turns, findings) = s
        .db(move |st| -> Result<Option<RunDetail>, StoreError> {
            let Some(run) = st.get_run(id)? else {
                return Ok(None);
            };
            Ok(Some((
                run,
                st.events(id)?,
                st.turns(id)?,
                st.findings(None, Some(id), None, 1000)?,
            )))
        })
        .await?
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    let roles: BTreeMap<Uuid, String> = turns
        .iter()
        .map(|t| (t.turn_id, role_name(t.role)))
        .collect();
    let mut v = run_view(&run);
    v["events"] = json!(events);
    v["turns"] = turns.iter().map(turn_view).collect();
    v["findings"] = findings
        .iter()
        .map(|f| {
            finding_view(
                f,
                Some(&run.request.repo),
                roles.get(&f.turn_id).map(String::as_str),
            )
        })
        .collect();
    Ok(Json(v))
}

/// In-progress snapshot for runs without a finalized `proof-packet.json`.
fn live_proof(run: &RunRecord) -> ProofPacket {
    let r = &run.request;
    ProofPacket {
        run_id: r.run_id,
        repo: r.repo.clone(),
        blueprint: r.blueprint,
        risk_tier: r.risk_tier,
        status: run.status,
        branch: None,
        base_sha: None,
        verification_attempts: vec![],
        verified_tree_sha: run.verified_tree_sha.clone(),
        commit_sha: None,
        pr_url: None,
        repro: ReproProof {
            required: matches!(r.blueprint, BlueprintKind::Bugfix | BlueprintKind::Security),
            base_failed: None,
            patched_passed: None,
            test_command: None,
            excerpt: None,
        },
        // mode "pending" makes the UI render PENDING rather than PASS/FAIL.
        verify: VerifySummary {
            ok: false,
            mode: "pending".into(),
            tamper_ok: true,
            secrets_ok: true,
            steps: Vec::new(),
        },
        holdout: HoldoutSummary {
            ok: false,
            skipped: false,
            infra_error: false,
            status: "pending".into(),
            duration_ms: 0,
            symptom_summary: None,
            evidence: Vec::new(),
        },
        review: ReviewSummary {
            ok: false,
            results: Vec::new(),
        },
        cost: CostSummary {
            total_usd: run.usage.cost_usd,
            input_tokens: run.usage.input_tokens,
            output_tokens: run.usage.output_tokens,
            budget_usd: r.options.budget.max_budget_usd,
        },
        diff_stat: String::new(),
        account_events: vec![],
        builder_routing: None,
    }
}

/// Proof packet plus UI aliases (`verdict`/`findings` hoisted per reviewer, evidence `mime_type`).
fn proof_view(p: &ProofPacket, finalized: bool) -> Value {
    let mut v = serde_json::to_value(p).unwrap_or_else(|_| json!({}));
    if let Some(results) = v
        .pointer_mut("/review/results")
        .and_then(Value::as_array_mut)
    {
        for r in results {
            if let Some(review) = r.get("review").filter(|x| x.is_object()).cloned() {
                for k in ["verdict", "summary", "findings"] {
                    r[k] = review[k].clone();
                }
            }
        }
    }
    if let Some(items) = v
        .pointer_mut("/holdout/evidence")
        .and_then(Value::as_array_mut)
    {
        for e in items {
            e["mime_type"] = e["media_type"].clone();
        }
    }
    v["finalized"] = json!(finalized);
    v
}

pub(crate) async fn proof(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (run, account_events) = s
        .db(move |st| {
            let Some(run) = st.get_run(id)? else {
                return Ok(None);
            };
            let account_events = if run.proof_packet.is_none() {
                st.events(id)?
                    .into_iter()
                    .filter(|event| event.message.starts_with(ACCOUNT_EVENT_PREFIX))
                    .map(|event| event.message)
                    .collect()
            } else {
                Vec::new()
            };
            Ok(Some((run, account_events)))
        })
        .await?
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    Ok(Json(match &run.proof_packet {
        Some(p) => proof_view(p, true),
        None => proof_view(
            &ProofPacket {
                account_events,
                ..live_proof(&run)
            },
            false,
        ),
    }))
}

// ---------------------------------------------------------------- evidence

fn evidence_type(filename: &str) -> &'static str {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "txt" | "log" => "text/plain; charset=utf-8",
        "json" => "application/json",
        // SVG/HTML could carry script: never served with an active type.
        _ => "application/octet-stream",
    }
}

fn safe_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains("..")
        && !name.contains(['/', '\\', '\0', ':'])
}

#[derive(Debug, thiserror::Error)]
enum EvidenceError {
    #[error("evidence not found")]
    NotFound,
    #[error("evidence path rejected")]
    Rejected,
    #[error("evidence exceeds size cap")]
    TooLarge,
    #[error("evidence I/O: {0}")]
    Io(#[from] std::io::Error),
}

pub(crate) const MAX_TRANSCRIPT_BYTES: u64 = 16 * 1024 * 1024;

fn safe_transcript_filename(filename: &str) -> Option<(Uuid, &'static str)> {
    if !safe_filename(filename) {
        return None;
    }
    let (stem, ext) = if let Some(s) = filename.strip_suffix(".jsonl") {
        (s, "application/x-ndjson; charset=utf-8")
    } else {
        let s = filename.strip_suffix(".json")?;
        (s, "application/json; charset=utf-8")
    };
    let turn_id = Uuid::parse_str(stem).ok()?;
    Some((turn_id, ext))
}

/// Read `<runs_dir>/<repo>-<run_id>/<subdir>/<filename>` only if it is a regular, non-symlink file
/// strictly inside the canonical subdirectory.
fn read_run_file(
    runs_dir: &FsPath,
    run_dir: &str,
    subdir: &str,
    filename: &str,
    max_bytes: u64,
) -> Result<Vec<u8>, EvidenceError> {
    let not_found = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => EvidenceError::NotFound,
        _ => EvidenceError::Io(e),
    };
    let root = runs_dir.canonicalize().map_err(not_found)?;
    // Every component below runs_dir must be a real directory (never a symlink, even one that
    // points at another run under runs_dir), and the leaf a regular file.
    let run_path = root.join(run_dir);
    let target_dir = run_path.join(subdir);
    for component in [&run_path, &target_dir] {
        if !fs::symlink_metadata(component)
            .map_err(not_found)?
            .file_type()
            .is_dir()
        {
            return Err(EvidenceError::Rejected);
        }
    }
    let path: PathBuf = target_dir.join(filename);
    let link_meta = fs::symlink_metadata(&path).map_err(not_found)?;
    if !link_meta.file_type().is_file() {
        return Err(EvidenceError::Rejected);
    }
    let dir = target_dir.canonicalize().map_err(not_found)?;
    if dir != target_dir || !dir.starts_with(&root) {
        return Err(EvidenceError::Rejected);
    }
    if path.canonicalize().map_err(not_found)?.parent() != Some(dir.as_path()) {
        return Err(EvidenceError::Rejected);
    }
    let file = fs::File::open(&path).map_err(not_found)?;
    let meta = file.metadata()?;
    #[cfg(unix)]
    {
        // The opened inode must be the one we vetted (no swap to a symlink in between).
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (link_meta.dev(), link_meta.ino()) {
            return Err(EvidenceError::Rejected);
        }
    }
    if !meta.is_file() {
        return Err(EvidenceError::Rejected);
    }
    if meta.len() > max_bytes {
        return Err(EvidenceError::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(EvidenceError::TooLarge);
    }
    Ok(bytes)
}

fn read_evidence(
    runs_dir: &FsPath,
    run_dir: &str,
    filename: &str,
) -> Result<Vec<u8>, EvidenceError> {
    read_run_file(runs_dir, run_dir, "evidence", filename, MAX_EVIDENCE_BYTES)
}

pub(crate) async fn evidence(
    State(s): State<AppState>,
    Path((id, filename)): Path<(Uuid, String)>,
) -> Result<Response, ApiError> {
    if !safe_filename(&filename) {
        return Err(ApiError::bad_request("invalid evidence filename"));
    }
    let run = s
        .db(move |st| st.get_run(id))
        .await?
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    let repo = run.request.repo;
    // Repos come from factory.toml, but never let one smuggle a separator into the path.
    if !safe_filename(&repo) {
        return Err(ApiError::bad_request("invalid repository name"));
    }
    let runs_dir = s.runs_dir.clone();
    let run_dir = format!("{repo}-{id}");
    let name = filename.clone();
    let bytes = tokio::task::spawn_blocking(move || read_evidence(&runs_dir, &run_dir, &name))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|e| match e {
            EvidenceError::NotFound => ApiError::not_found(e.to_string()),
            EvidenceError::Rejected => ApiError::new(StatusCode::FORBIDDEN, e.to_string()),
            EvidenceError::TooLarge => ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, e.to_string()),
            EvidenceError::Io(io) => {
                tracing::warn!(error = %io, "evidence read failed");
                ApiError::internal()
            }
        })?;
    Ok((
        [
            (header::CONTENT_TYPE, evidence_type(&filename)),
            (header::CACHE_CONTROL, "private, no-cache"),
        ],
        bytes,
    )
        .into_response())
}

fn ensure_real_dir(path: &FsPath) -> Result<(), EvidenceError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(EvidenceError::Rejected),
        Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::create_dir(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if fs::symlink_metadata(path)?.file_type().is_dir() {
                    Ok(())
                } else {
                    Err(EvidenceError::Rejected)
                }
            }
            Err(e) => Err(EvidenceError::Io(e)),
        },
        Err(e) => Err(EvidenceError::Io(e)),
    }
}

/// Atomically persist an uploaded file strictly inside `<runs_dir>/<repo>-<run_id>/<subdir>/`.
fn write_run_file(
    runs_dir: &FsPath,
    run_dir: &str,
    subdir: &str,
    filename: &str,
    bytes: &[u8],
    max_bytes: u64,
) -> Result<(), EvidenceError> {
    if bytes.len() as u64 > max_bytes {
        return Err(EvidenceError::TooLarge);
    }
    fs::create_dir_all(runs_dir)?;
    let root = runs_dir.canonicalize()?;
    let run_path = root.join(run_dir);
    let target_dir = run_path.join(subdir);
    ensure_real_dir(&run_path)?;
    ensure_real_dir(&target_dir)?;
    let dir = target_dir.canonicalize()?;
    if dir != target_dir || !dir.starts_with(&root) {
        return Err(EvidenceError::Rejected);
    }
    let dest = target_dir.join(filename);
    if let Ok(meta) = fs::symlink_metadata(&dest)
        && !meta.file_type().is_file()
    {
        return Err(EvidenceError::Rejected);
    }
    let tmp = target_dir.join(format!(".upload-{}.tmp", Uuid::new_v4()));
    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open.open(&tmp)?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_data());
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(EvidenceError::Io(e));
    }
    if let Ok(meta) = fs::symlink_metadata(&dest)
        && !meta.file_type().is_file()
    {
        let _ = fs::remove_file(&tmp);
        return Err(EvidenceError::Rejected);
    }
    if let Err(e) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(EvidenceError::Io(e));
    }
    Ok(())
}

fn write_evidence(
    runs_dir: &FsPath,
    run_dir: &str,
    filename: &str,
    bytes: &[u8],
) -> Result<(), EvidenceError> {
    write_run_file(
        runs_dir,
        run_dir,
        "evidence",
        filename,
        bytes,
        MAX_EVIDENCE_BYTES,
    )
}

pub(crate) async fn upload_evidence(
    State(s): State<AppState>,
    Path((id, filename)): Path<(Uuid, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    if !safe_filename(&filename) {
        return Err(ApiError::bad_request("invalid evidence filename"));
    }
    if body.len() as u64 > MAX_EVIDENCE_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "evidence exceeds size cap",
        ));
    }
    let lease_raw = headers
        .get("x-factory-lease")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::bad_request("missing x-factory-lease header"))?;
    let lease: Lease = serde_json::from_str(lease_raw)
        .map_err(|e| ApiError::bad_request(format!("invalid x-factory-lease header: {e}")))?;
    check_lease(&lease, id)?;
    let actual_sha = sha256(&body);
    if let Some(raw_sha) = headers.get("x-factory-sha256") {
        let expected = raw_sha
            .to_str()
            .map_err(|_| ApiError::bad_request("invalid x-factory-sha256 header"))?
            .trim();
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ApiError::bad_request("invalid x-factory-sha256 digest"));
        }
        if !actual_sha.eq_ignore_ascii_case(expected) {
            return Err(ApiError::bad_request("evidence sha256 mismatch"));
        }
    }
    let ttl = s.lease_ttl_sec();
    let run = s
        .db(move |st| {
            st.renew_lease(&lease, ttl)?;
            st.get_run(id)
        })
        .await?
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    let repo = run.request.repo;
    if !safe_filename(&repo) {
        return Err(ApiError::bad_request("invalid repository name"));
    }
    let runs_dir = s.runs_dir.clone();
    let run_dir = format!("{repo}-{id}");
    let name = filename.clone();
    let bytes = body.clone();
    tokio::task::spawn_blocking(move || write_evidence(&runs_dir, &run_dir, &name, &bytes))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|e| match e {
            EvidenceError::NotFound => ApiError::not_found(e.to_string()),
            EvidenceError::Rejected => ApiError::new(StatusCode::FORBIDDEN, e.to_string()),
            EvidenceError::TooLarge => ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, e.to_string()),
            EvidenceError::Io(io) => {
                tracing::warn!(error = %io, "evidence write failed");
                ApiError::internal()
            }
        })?;
    Ok(Json(json!({
        "ok": true,
        "filename": filename,
        "sha256": actual_sha,
        "bytes": body.len(),
    })))
}

pub(crate) async fn transcript(
    State(s): State<AppState>,
    Path((id, filename)): Path<(Uuid, String)>,
) -> Result<Response, ApiError> {
    let (_, content_type) = safe_transcript_filename(&filename)
        .ok_or_else(|| ApiError::bad_request("invalid transcript filename"))?;
    let run = s
        .db(move |st| st.get_run(id))
        .await?
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    let repo = run.request.repo;
    if !safe_filename(&repo) {
        return Err(ApiError::bad_request("invalid repository name"));
    }
    let runs_dir = s.runs_dir.clone();
    let run_dir = format!("{repo}-{id}");
    let name = filename.clone();
    let bytes = tokio::task::spawn_blocking(move || {
        read_run_file(
            &runs_dir,
            &run_dir,
            "transcripts",
            &name,
            MAX_TRANSCRIPT_BYTES,
        )
    })
    .await
    .map_err(|_| ApiError::internal())?
    .map_err(|e| match e {
        EvidenceError::NotFound => ApiError::not_found("transcript not found"),
        EvidenceError::Rejected => ApiError::new(StatusCode::FORBIDDEN, "transcript path rejected"),
        EvidenceError::TooLarge => {
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "transcript exceeds size cap")
        }
        EvidenceError::Io(io) => {
            tracing::warn!(error = %io, "transcript read failed");
            ApiError::internal()
        }
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, no-cache"),
        ],
        bytes,
    )
        .into_response())
}

pub(crate) async fn upload_transcript(
    State(s): State<AppState>,
    Path((id, filename)): Path<(Uuid, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (turn_id, _) = safe_transcript_filename(&filename)
        .ok_or_else(|| ApiError::bad_request("invalid transcript filename"))?;
    if body.len() as u64 > MAX_TRANSCRIPT_BYTES {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "transcript exceeds size cap",
        ));
    }
    let lease_raw = headers
        .get("x-factory-lease")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::bad_request("missing x-factory-lease header"))?;
    let lease: Lease = serde_json::from_str(lease_raw)
        .map_err(|e| ApiError::bad_request(format!("invalid x-factory-lease header: {e}")))?;
    check_lease(&lease, id)?;
    let actual_sha = sha256(&body);
    if let Some(raw_sha) = headers.get("x-factory-sha256") {
        let expected = raw_sha
            .to_str()
            .map_err(|_| ApiError::bad_request("invalid x-factory-sha256 header"))?
            .trim();
        if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ApiError::bad_request("invalid x-factory-sha256 digest"));
        }
        if !actual_sha.eq_ignore_ascii_case(expected) {
            return Err(ApiError::bad_request("transcript sha256 mismatch"));
        }
    }
    let ttl = s.lease_ttl_sec();
    let lease_worker_id = lease.worker_id.clone();
    let (run, turn_ctx) = s
        .db(move |st| {
            st.renew_lease(&lease, ttl)?;
            Ok((st.get_run(id)?, st.turn_transcript_context(id, turn_id)?))
        })
        .await?;
    let run = run.ok_or_else(|| ApiError::not_found("run not found"))?;
    let repo = run.request.repo;
    if !safe_filename(&repo) {
        return Err(ApiError::bad_request("invalid repository name"));
    }
    let runs_dir = s.runs_dir.clone();
    let run_dir = format!("{repo}-{id}");
    let name = filename.clone();
    let bytes = body.clone();
    tokio::task::spawn_blocking(move || {
        write_run_file(
            &runs_dir,
            &run_dir,
            "transcripts",
            &name,
            &bytes,
            MAX_TRANSCRIPT_BYTES,
        )
    })
    .await
    .map_err(|_| ApiError::internal())?
    .map_err(|e| match e {
        EvidenceError::NotFound => ApiError::not_found("transcript not found"),
        EvidenceError::Rejected => ApiError::new(StatusCode::FORBIDDEN, "transcript path rejected"),
        EvidenceError::TooLarge => {
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "transcript exceeds size cap")
        }
        EvidenceError::Io(io) => {
            tracing::warn!(error = %io, "transcript write failed");
            ApiError::internal()
        }
    })?;
    let mut reconciled = false;
    if let Ok(text) = std::str::from_utf8(&body) {
        let (ctx_repo, worker_id, cli, created_at) = match turn_ctx {
            Some((r, w, c, ts)) => (r, w, c, Some(ts)),
            None => (repo, lease_worker_id, run.request.builder, None),
        };
        let telemetry = factory_core::scan_turn_transcript(cli, text);
        let model = telemetry.model.unwrap_or_else(|| "unknown".into());
        let pricing = factory_proxy::PricingTable::from_config(&s.config().pricing);
        let metrics = telemetry
            .usage
            .as_ref()
            .map(|tokens| pricing.cli_usage(&model, tokens))
            .unwrap_or_default();
        let cache_savings_usd = pricing.cache_savings_usd(&model, metrics.cached_input_tokens);
        let (fast_usd, ultrafast_usd) = match telemetry.speed.as_deref() {
            Some("priority" | "fast") => (metrics.cost_usd, 0.0),
            Some("ultrafast") => (0.0, metrics.cost_usd),
            _ => (0.0, 0.0),
        };
        let record = factory_store::TranscriptUsageRecord {
            turn_id,
            run_id: id,
            repo: ctx_repo,
            worker_id,
            cli,
            model,
            effort: telemetry.effort,
            reported_cost_usd: telemetry.usage.and_then(|u| u.total_cost_usd),
            cache_creation_1h_tokens: telemetry
                .usage
                .map_or(0, |u| u.cache_creation_1h_input_tokens),
            speed: telemetry.speed,
            cost_usd: metrics.cost_usd,
            cache_savings_usd,
            fast_usd,
            ultrafast_usd,
            input_tokens: metrics.input_tokens,
            cached_input_tokens: metrics.cached_input_tokens,
            cache_write_tokens: telemetry
                .usage
                .as_ref()
                .map_or(0, |u| u.cache_creation_input_tokens),
            output_tokens: metrics.output_tokens,
            transcript_sha256: actual_sha.clone(),
            created_at,
        };
        reconciled = s.db(move |st| st.upsert_transcript_usage(&record)).await?;
    }
    Ok(Json(json!({
        "ok": true,
        "filename": filename,
        "sha256": actual_sha,
        "bytes": body.len(),
        "reconciled": reconciled,
    })))
}

// ---------------------------------------------------------------- worker progress

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EventBody {
    lease: Lease,
    phase: RunPhase,
    message: String,
}

fn check_lease(lease: &Lease, id: Uuid) -> Result<(), ApiError> {
    (lease.run_id == id)
        .then_some(())
        .ok_or_else(|| ApiError::bad_request("lease does not belong to this run"))
}

#[derive(Deserialize)]
pub(crate) struct DeliveryBody {
    lease: Lease,
    action: DeliveryAction,
}

pub(crate) async fn delivery(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<DeliveryBody>,
) -> Result<Json<Option<DeliveryIntent>>, ApiError> {
    check_lease(&body.lease, id)?;
    if s.automation_paused() {
        return Err(ApiError::bad_request("automation paused"));
    }
    Ok(Json(
        s.db(move |st| st.delivery(&body.lease, body.action))
            .await?,
    ))
}

pub(crate) async fn append_event(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<EventBody>,
) -> Result<Json<Value>, ApiError> {
    check_lease(&body.lease, id)?;
    let message = clip(&body.message, MAX_EVENT_CHARS);
    let (phase, msg) = (body.phase, message.clone());
    s.db(move |st| st.append_event(&body.lease, phase, &msg))
        .await?;
    s.emit(
        "run_event",
        json!({ "run_id": id, "phase": phase, "message": message }),
    );
    Ok(Json(json!({ "ok": true, "run_id": id })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TurnSubmission {
    turn: Turn,
    #[serde(default)]
    findings: Vec<StructuredFinding>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TurnBody {
    lease: Lease,
    turn: Turn,
    findings: Vec<StructuredFinding>,
}

pub(crate) async fn append_turn(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<TurnBody>,
) -> Result<Json<UsageMetrics>, ApiError> {
    check_lease(&body.lease, id)?;
    let run = s
        .db(move |st| {
            st.record_turn(&body.lease, &body.turn, &body.findings)?;
            st.get_run(id)
        })
        .await?
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    Ok(Json(run.usage))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompleteBody {
    lease: Lease,
    status: RunStatus,
    #[serde(default)]
    proof: Option<ProofPacket>,
    /// Usage/cost is aggregated from these turns by the store.
    #[serde(default)]
    turns: Vec<TurnSubmission>,
}

/// Turns are recorded (idempotent on exact replay) and the run completed in one transaction, so a
/// rejected completion changes nothing and a worker can safely retry after a dropped response.
pub(crate) async fn complete(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<CompleteBody>,
) -> Result<Json<Value>, ApiError> {
    check_lease(&body.lease, id)?;
    if !body.status.is_terminal() {
        return Err(ApiError::bad_request("status must be terminal"));
    }
    let run = s
        .db(move |st| {
            let turns: Vec<_> = body
                .turns
                .into_iter()
                .map(|t| (t.turn, t.findings))
                .collect();
            st.complete_run_with_turns(&body.lease, body.status, body.proof.as_ref(), &turns)?;
            st.get_run(id)
        })
        .await?
        .ok_or_else(|| ApiError::not_found("run not found"))?;
    s.emit(
        "run_completed",
        json!({ "run_id": id, "status": run.status, "repo": run.request.repo }),
    );
    Ok(Json(run_view(&run)))
}

pub(crate) async fn cancel(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (cancelled, exists) = s
        .db(move |st| {
            let cancelled = st.cancel_run(id)?;
            Ok((cancelled, cancelled || st.get_run(id)?.is_some()))
        })
        .await?;
    if !exists {
        return Err(ApiError::not_found("run not found"));
    }
    if !cancelled {
        return Err(ApiError::new(StatusCode::CONFLICT, "run already finished"));
    }
    s.emit(
        "run_updated",
        json!({ "type": "run_cancelled", "run_id": id, "status": RunStatus::Interrupted }),
    );
    Ok(Json(json!({ "ok": true, "run_id": id, "cancelled": true })))
}

// ---------------------------------------------------------------- stats / findings

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct StatsQuery {
    repo: Option<String>,
    days: Option<u32>,
}

fn recurring_view(r: &RecurringFinding, repo: Option<&str>) -> Value {
    json!({
        "repo": repo,
        "file": r.file,
        "title": r.title,
        "message": r.title,
        "occurrences": r.occurrences,
        "count": r.occurrences,
        "locations": [r.file],
        "sample_file": r.file,
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct UsageQuery {
    #[serde(default)]
    window: factory_store::UsageWindow,
    provider: Option<AgentCli>,
    providers: Option<String>,
    account: Option<String>,
    environments: Option<String>,
    day_starts: Option<String>,
}

pub(crate) async fn usage(
    State(s): State<AppState>,
    Query(query): Query<UsageQuery>,
) -> Result<Json<crate::usage_api::Report>, ApiError> {
    let providers = match (query.provider, query.providers.as_deref()) {
        (Some(_), Some(_)) => return Err(ApiError::bad_request("use provider or providers")),
        (Some(provider), None) => vec![provider],
        (None, None) => AgentCli::ALL.to_vec(),
        (None, Some("none")) => vec![],
        (None, Some(list)) => list
            .split(',')
            .map(|raw| {
                parse_name::<AgentCli>(raw)
                    .ok_or_else(|| ApiError::bad_request("invalid usage provider"))
            })
            .collect::<Result<Vec<_>, _>>()?,
    };
    // An omitted filter includes every environment. @none cannot be a worker ID.
    let environments = match query.environments.as_deref() {
        None => None,
        Some("@none") => Some(vec![]),
        Some(list) => Some(
            list.split(',')
                .map(|id| {
                    if id != "@t3" {
                        valid_id(id)?;
                    }
                    Ok(id.to_owned())
                })
                .collect::<Result<Vec<_>, ApiError>>()?,
        ),
    };
    let account = non_empty(query.account);
    if let Some(id) = &account
        && !id
            .strip_suffix(":t3")
            .is_some_and(|name| parse_name::<AgentCli>(name).is_some())
        && !id.split_once(":coord:").is_some_and(|(name, id)| {
            parse_name::<AgentCli>(name).is_some() && valid_provider_instance_id(id)
        })
    {
        return Err(ApiError::bad_request("invalid usage account"));
    }
    let day_starts = query
        .day_starts
        .map(|list| {
            list.split(',')
                .map(str::parse::<i64>)
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()
        .map_err(|_| ApiError::bad_request("invalid usage calendar"))?;
    crate::usage_api::report(
        s,
        query.window,
        providers,
        account,
        environments,
        day_starts,
    )
    .await
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct RescanQuery {
    #[serde(default)]
    force: bool,
}

/// Scan ONLY Factory run transcripts stored on the Coordinator (`<runs_dir>/<repo>-<run_id>/transcripts/`)
/// and update the cached `transcript_usage` index (skipping unchanged SHA-256 digests unless `force=true`).
pub(crate) async fn rescan_usage(
    State(s): State<AppState>,
    Query(query): Query<RescanQuery>,
) -> Result<Json<Value>, ApiError> {
    let targets = s.db(|st| st.list_turn_transcript_targets()).await?;
    let cached_shas: BTreeMap<Uuid, String> = if query.force {
        BTreeMap::new()
    } else {
        let ids: Vec<Uuid> = targets.iter().map(|t| t.turn_id).collect();
        s.db(move |st| {
            let mut map = BTreeMap::new();
            for turn_id in ids {
                if let Some(sha) = st.transcript_usage_sha(turn_id)? {
                    map.insert(turn_id, sha);
                }
            }
            Ok(map)
        })
        .await?
    };
    let runs_dir = s.runs_dir.clone();
    let pricing = factory_proxy::PricingTable::from_config(&s.config().pricing);
    let updates = tokio::task::spawn_blocking(move || {
        let mut scanned = 0usize;
        let mut cached_hits = 0usize;
        let mut records = Vec::new();
        for target in targets {
            let factory_store::TranscriptTarget {
                run_id,
                repo,
                worker_id,
                turn_id,
                cli,
                created_at,
            } = target;
            if !safe_filename(&repo) {
                continue;
            }
            let run_dir = format!("{repo}-{run_id}");
            for ext in ["jsonl", "json"] {
                let filename = format!("{turn_id}.{ext}");
                let Ok(bytes) = read_run_file(
                    &runs_dir,
                    &run_dir,
                    "transcripts",
                    &filename,
                    MAX_TRANSCRIPT_BYTES,
                ) else {
                    continue;
                };
                scanned += 1;
                let digest = sha256(&bytes);
                if cached_shas.get(&turn_id).is_some_and(|s| s == &digest) {
                    cached_hits += 1;
                    break;
                }
                if let Ok(text) = std::str::from_utf8(&bytes) {
                    let telemetry = factory_core::scan_turn_transcript(cli, text);
                    let model = telemetry.model.unwrap_or_else(|| "unknown".into());
                    let metrics = telemetry
                        .usage
                        .as_ref()
                        .map(|tokens| pricing.cli_usage(&model, tokens))
                        .unwrap_or_default();
                    let cache_savings_usd =
                        pricing.cache_savings_usd(&model, metrics.cached_input_tokens);
                    let (fast_usd, ultrafast_usd) = match telemetry.speed.as_deref() {
                        Some("priority" | "fast") => (metrics.cost_usd, 0.0),
                        Some("ultrafast") => (0.0, metrics.cost_usd),
                        _ => (0.0, 0.0),
                    };
                    records.push(factory_store::TranscriptUsageRecord {
                        turn_id,
                        run_id,
                        repo: repo.clone(),
                        worker_id: worker_id.clone(),
                        cli,
                        model,
                        effort: telemetry.effort,
                        reported_cost_usd: telemetry.usage.and_then(|u| u.total_cost_usd),
                        cache_creation_1h_tokens: telemetry
                            .usage
                            .map_or(0, |u| u.cache_creation_1h_input_tokens),
                        speed: telemetry.speed,
                        cost_usd: metrics.cost_usd,
                        cache_savings_usd,
                        fast_usd,
                        ultrafast_usd,
                        input_tokens: metrics.input_tokens,
                        cached_input_tokens: metrics.cached_input_tokens,
                        cache_write_tokens: telemetry
                            .usage
                            .as_ref()
                            .map_or(0, |u| u.cache_creation_input_tokens),
                        output_tokens: metrics.output_tokens,
                        transcript_sha256: digest,
                        created_at: Some(created_at),
                    });
                }
                break;
            }
        }
        (scanned, cached_hits, records)
    })
    .await
    .map_err(|_| ApiError::internal())?;
    let (scanned, cached_hits, records) = updates;
    let updated = s
        .db(move |st| {
            let mut count = 0usize;
            for record in records {
                if st.upsert_transcript_usage(&record)? {
                    count += 1;
                }
            }
            Ok(count)
        })
        .await?;
    Ok(Json(json!({
        "ok": true,
        "scanned": scanned,
        "cached": cached_hits,
        "updated": updated,
    })))
}

pub(crate) async fn limits(
    State(s): State<AppState>,
) -> Result<Json<factory_store::LimitsReport>, ApiError> {
    let mut report = s.db(SqliteStore::get_limits).await?;
    s.limits.populate(&mut report);
    if let Ok(rates) = s.relay_rates.lock() {
        for managed in &mut report.provider_instances {
            if managed.instance.enabled && managed.instance.auth_kind == AccountKind::ApiKey {
                managed.rate_limits = rates.get(&managed.instance.id).copied().filter(|sample| {
                    report.sampled_at - sample.observed_at <= crate::providers::RATE_SAMPLE_TTL_SEC
                });
            }
        }
    }
    Ok(Json(report))
}

pub(crate) async fn refresh_limits(State(s): State<AppState>) -> Result<Json<Value>, ApiError> {
    let queued = crate::limits::refresh(&s, true).await?;
    Ok(Json(json!({ "ok": true, "queued": queued })))
}

pub(crate) async fn stats(
    State(s): State<AppState>,
    Query(q): Query<StatsQuery>,
) -> Result<Json<Value>, ApiError> {
    let repo = non_empty(q.repo);
    let days = q.days.unwrap_or(30).clamp(1, 365);
    let r = repo.clone();
    let (st, recurring) = s
        .db(move |st| {
            Ok((
                st.get_stats(r.as_deref(), days)?,
                st.top_recurring_block_findings(r.as_deref(), days, 20)?,
            ))
        })
        .await?;
    let u = st.total_usage;
    let block_rates: BTreeMap<String, f64> = st
        .reviewers
        .iter()
        .map(|(role, r)| (name_of(role), r.block_rate))
        .collect();
    Ok(Json(json!({
        "repo": repo,
        "days": days,
        "completed": st.completed,
        "passed": st.passed,
        "total_runs": st.completed,
        "pass_rate": st.pass_rate,
        "pass_at_one": st.pass_at_one,
        "pass_at_1": st.pass_at_one,
        "avg_repairs": st.avg_repairs,
        "avg_review_fixes": st.avg_review_fixes,
        "total_usage": u,
        "total_usd": u.cost_usd,
        "total_cost_usd": u.cost_usd,
        "builder_cost_usd": st.builder_cost_usd,
        "reviewer_cost_usd": st.reviewer_cost_usd,
        "cost_breakdown": {
            "total_usd": u.cost_usd,
            "builder_usd": st.builder_cost_usd,
            "reviewer_usd": st.reviewer_cost_usd,
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
        },
        "reviewers": st.reviewers,
        "reviewer_block_rates": block_rates,
        "top_recurring_findings": recurring
            .iter()
            .map(|f| recurring_view(f, repo.as_deref()))
            .collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct FindingsQuery {
    repo: Option<String>,
    severity: Option<String>,
    run_id: Option<Uuid>,
    limit: Option<u32>,
    days: Option<u32>,
}

pub(crate) async fn findings(
    State(s): State<AppState>,
    Query(q): Query<FindingsQuery>,
) -> Result<Json<Value>, ApiError> {
    let severity = match non_empty(q.severity) {
        Some(raw) => Some(
            serde_json::from_value::<FindingSeverity>(Value::String(
                raw.trim().to_ascii_uppercase(),
            ))
            .map_err(|_| ApiError::bad_request(format!("unknown severity {raw}")))?,
        ),
        None => None,
    };
    let repo = non_empty(q.repo);
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    let days = q.days.unwrap_or(30).clamp(1, 365);
    let (run_id, r) = (q.run_id, repo.clone());
    let (found, context, recurring) = s
        .db(move |st| {
            let found = st.findings(r.as_deref(), run_id, severity, limit)?;
            // Findings carry run/turn ids only: resolve each distinct run's repo and turn roles.
            let mut context: BTreeMap<Uuid, (String, BTreeMap<Uuid, String>)> = BTreeMap::new();
            for f in &found {
                if context.contains_key(&f.run_id) {
                    continue;
                }
                let repo = st
                    .get_run(f.run_id)?
                    .map(|run| run.request.repo)
                    .unwrap_or_default();
                let roles = st
                    .turns(f.run_id)?
                    .into_iter()
                    .map(|t| (t.turn_id, role_name(t.role)))
                    .collect();
                context.insert(f.run_id, (repo, roles));
            }
            let recurring = st.top_recurring_block_findings(r.as_deref(), days, 20)?;
            Ok((found, context, recurring))
        })
        .await?;
    let views: Vec<Value> = found
        .iter()
        .map(|f| {
            let ctx = context.get(&f.run_id);
            finding_view(
                f,
                ctx.map(|c| c.0.as_str()),
                ctx.and_then(|c| c.1.get(&f.turn_id)).map(String::as_str),
            )
        })
        .collect();
    Ok(Json(json!({
        "findings": views,
        "recurring": recurring
            .iter()
            .map(|f| recurring_view(f, repo.as_deref()))
            .collect::<Vec<_>>(),
    })))
}

// ---------------------------------------------------------------- SSE

pub(crate) async fn event_stream(
    State(s): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut stop = s.shutdown.subscribe();
    let live = BroadcastStream::new(s.events.subscribe()).map(|msg| {
        Ok(match msg {
            Ok(e) => Event::default()
                .event(e.kind)
                .json_data(&e.data)
                .unwrap_or_else(|_| Event::default().event(e.kind)),
            // Slow consumer skipped events: tell the UI to resync.
            Err(_) => Event::default()
                .event("status")
                .data(r#"{"type":"lagged"}"#),
        })
    });
    Sse::new(live.take_until(async move {
        let _ = stop.wait_for(|v| *v).await;
    }))
    .keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    )
}
