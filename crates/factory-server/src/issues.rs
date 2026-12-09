//! Coordinator issue snapshot store and single-clock worker election.
//!
//! Eligible online workers (matching each repo's `required_tags`, plus `gitlab` for GitLab hosts)
//! fetch issues via their local `gh` / `glab` CLIs (preserving private repo auth & corporate VPN
//! access without storing forge tokens on the Coordinator) and upload snapshots here.

use crate::{ApiError, AppState};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use factory_core::{GitHost, RepoConfig, RepoIssuesSnapshot, SyncedIssue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SYNC_INTERVAL: Duration = Duration::from_secs(300);
const ERROR_RETRY_INTERVAL: Duration = Duration::from_secs(15);
const FAILED_WORKER_COOLDOWN: Duration = Duration::from_secs(60);
const SYNC_LEASE_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug)]
struct RepoSlot {
    snapshot: Option<RepoIssuesSnapshot>,
    next_due: Instant,
    in_flight: Option<(String, Instant)>,
    last_failed_worker: Option<(String, Instant)>,
    force_refresh: bool,
}

#[derive(Debug, Default)]
pub(crate) struct IssuesStore {
    slots: BTreeMap<String, RepoSlot>,
}

fn now_epoch_sec() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn tracker_name(host: GitHost) -> &'static str {
    match host {
        GitHost::Github => "github",
        GitHost::Gitlab => "gitlab",
    }
}

fn resolve_remote_summary(cfg: &RepoConfig) -> Option<(&'static str, String, String)> {
    let tracker = tracker_name(cfg.host);
    if let Some(url) = cfg
        .remote_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(rest) = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            && let Some((domain, path)) = rest.split_once('/')
        {
            let scope = path.trim_matches('/').trim_end_matches(".git");
            if !domain.is_empty() && scope.contains('/') {
                return Some((tracker, domain.to_ascii_lowercase(), scope.to_owned()));
            }
        }
        if let Some(rest) = url.strip_prefix("git@")
            && let Some((domain, path)) = rest.split_once(':')
        {
            let scope = path.trim_matches('/').trim_end_matches(".git");
            if !domain.is_empty() && scope.contains('/') {
                return Some((tracker, domain.to_ascii_lowercase(), scope.to_owned()));
            }
        }
    }
    let scope = cfg
        .remote_pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| s.contains('/'))?;
    let domain = match cfg.host {
        GitHost::Github => "github.com",
        GitHost::Gitlab => "gitlab.com",
    };
    Some((
        tracker,
        domain.to_owned(),
        scope.trim_matches('/').trim_end_matches(".git").to_owned(),
    ))
}

fn worker_eligible_for_repo(worker_tags: &[String], repo_cfg: &RepoConfig) -> bool {
    if resolve_remote_summary(repo_cfg).is_none() {
        return false;
    }
    if repo_cfg.host == GitHost::Gitlab && !worker_tags.iter().any(|t| t == "gitlab") {
        return false;
    }
    repo_cfg
        .required_tags
        .iter()
        .all(|req| worker_tags.iter().any(|t| t == req))
}

impl IssuesStore {
    pub(crate) fn on_heartbeat(
        &mut self,
        worker_id: &str,
        worker_tags: &[String],
        repos: &BTreeMap<String, RepoConfig>,
        now: Instant,
    ) -> Vec<String> {
        let mut elected = Vec::new();
        for (repo_name, repo_cfg) in repos {
            if !worker_eligible_for_repo(worker_tags, repo_cfg) {
                continue;
            }
            let slot = self
                .slots
                .entry(repo_name.clone())
                .or_insert_with(|| RepoSlot {
                    snapshot: None,
                    next_due: now,
                    in_flight: None,
                    last_failed_worker: None,
                    force_refresh: false,
                });
            if let Some((_, leased_at)) = &slot.in_flight
                && now.saturating_duration_since(*leased_at) >= SYNC_LEASE_TIMEOUT
            {
                slot.in_flight = None;
            }
            if let Some((failed_id, failed_at)) = &slot.last_failed_worker {
                if now.saturating_duration_since(*failed_at) >= FAILED_WORKER_COOLDOWN {
                    slot.last_failed_worker = None;
                } else if failed_id == worker_id && !slot.force_refresh {
                    continue;
                }
            }
            let needs_sync = slot.snapshot.is_none() || slot.force_refresh || now >= slot.next_due;
            if needs_sync && slot.in_flight.is_none() {
                slot.in_flight = Some((worker_id.to_owned(), now));
                elected.push(repo_name.clone());
            }
        }
        elected
    }

    pub(crate) fn ingest_snapshots(
        &mut self,
        worker_id: &str,
        snapshots: Vec<RepoIssuesSnapshot>,
        now: Instant,
    ) -> usize {
        let mut stored = 0;
        for snapshot in snapshots {
            if !snapshot.is_valid() {
                continue;
            }
            let slot = self
                .slots
                .entry(snapshot.repo.clone())
                .or_insert_with(|| RepoSlot {
                    snapshot: None,
                    next_due: now + SYNC_INTERVAL,
                    in_flight: None,
                    last_failed_worker: None,
                    force_refresh: false,
                });
            if snapshot.error.is_some() {
                // Keep previously cached issues on transient worker errors and fail over quickly.
                let had_good_issues = slot
                    .snapshot
                    .as_ref()
                    .is_some_and(|prev| !prev.issues.is_empty());
                if !had_good_issues {
                    slot.snapshot = Some(snapshot);
                }
                slot.last_failed_worker = Some((worker_id.to_owned(), now));
                slot.next_due = now + ERROR_RETRY_INTERVAL;
            } else {
                slot.snapshot = Some(snapshot);
                slot.last_failed_worker = None;
                slot.next_due = now + SYNC_INTERVAL;
            }
            slot.in_flight = None;
            slot.force_refresh = false;
            stored += 1;
        }
        stored
    }

    pub(crate) fn request_refresh(&mut self, repo_filter: Option<&str>, now: Instant) {
        for (name, slot) in &mut self.slots {
            if repo_filter.is_none_or(|f| f == name.as_str()) {
                slot.force_refresh = true;
                slot.in_flight = None;
                slot.next_due = now;
            }
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct IssuesQuery {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    refresh: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IssueTrackerSummary {
    pub tracker: &'static str,
    pub host: String,
    pub repo_count: usize,
    pub configured: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IssueRepoError {
    pub repo: String,
    pub tracker: &'static str,
    pub host: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IssuesResponse {
    pub fetched_at: i64,
    pub trackers: Vec<IssueTrackerSummary>,
    pub issues: Vec<SyncedIssue>,
    pub errors: Vec<IssueRepoError>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct UploadIssuesBody {
    pub snapshots: Vec<RepoIssuesSnapshot>,
}

pub(crate) async fn upload_worker_issues(
    State(s): State<AppState>,
    Path(worker_id): Path<String>,
    Json(body): Json<UploadIssuesBody>,
) -> Result<Json<Value>, ApiError> {
    if worker_id.is_empty()
        || worker_id.len() > 64
        || !worker_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(ApiError::bad_request("invalid worker_id"));
    }
    if body.snapshots.len() > 64 {
        return Err(ApiError::bad_request("too many repo snapshots"));
    }
    let stored = s
        .issues_store
        .lock()
        .map(|mut store| store.ingest_snapshots(&worker_id, body.snapshots, Instant::now()))
        .unwrap_or(0);
    if stored > 0 {
        s.emit(
            "issues_updated",
            json!({ "worker_id": worker_id, "repos": stored }),
        );
    }
    Ok(Json(json!({ "ok": true, "stored": stored })))
}

pub(crate) async fn list(
    State(s): State<AppState>,
    Query(q): Query<IssuesQuery>,
) -> Result<Json<IssuesResponse>, ApiError> {
    let state = match q.state.as_deref().unwrap_or("open") {
        "open" => "open",
        "closed" => "closed",
        "all" => "all",
        other => {
            return Err(ApiError::bad_request(format!(
                "invalid issue state {other}"
            )));
        }
    };
    let sort = match q.sort.as_deref().unwrap_or("updated") {
        "updated" => "updated",
        "created" => "created",
        other => return Err(ApiError::bad_request(format!("invalid issue sort {other}"))),
    };
    let repo_filter = q.repo.as_deref().map(str::trim).filter(|s| !s.is_empty());

    let cfg = s.config();
    if q.refresh.unwrap_or(false)
        && let Ok(mut store) = s.issues_store.lock()
    {
        store.request_refresh(repo_filter, Instant::now());
    }

    let mut tracker_counts: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    let mut configured_repos = Vec::new();
    for (name, repo_cfg) in &cfg.repos {
        if repo_filter.is_some_and(|f| f != name.as_str()) {
            continue;
        }
        if let Some((tracker, domain, scope)) = resolve_remote_summary(repo_cfg) {
            *tracker_counts.entry((tracker, domain.clone())).or_insert(0) += 1;
            configured_repos.push((name.clone(), tracker, domain, scope));
        }
    }

    let trackers: Vec<IssueTrackerSummary> = tracker_counts
        .into_iter()
        .map(|((tracker, host), repo_count)| IssueTrackerSummary {
            tracker,
            host,
            repo_count,
            configured: true,
        })
        .collect();

    let mut issues = Vec::new();
    let mut errors = Vec::new();
    let mut newest_fetched_at = 0i64;

    if let Ok(store) = s.issues_store.lock() {
        for (repo_name, tracker, host, _scope) in &configured_repos {
            if let Some(snapshot) = store.slots.get(repo_name).and_then(|s| s.snapshot.as_ref()) {
                newest_fetched_at = newest_fetched_at.max(snapshot.fetched_at);
                if let Some(err) = &snapshot.error {
                    errors.push(IssueRepoError {
                        repo: repo_name.clone(),
                        tracker,
                        host: host.clone(),
                        message: err.clone(),
                    });
                }
                for item in &snapshot.issues {
                    if state == "all" || item.state == state {
                        let mut summary = item.clone();
                        summary.comments.clear();
                        summary.events.clear();
                        issues.push(summary);
                    }
                }
            }
        }
    }

    if sort == "created" {
        issues.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    } else {
        issues.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    }

    Ok(Json(IssuesResponse {
        fetched_at: if newest_fetched_at > 0 {
            newest_fetched_at
        } else {
            now_epoch_sec()
        },
        trackers,
        issues,
        errors,
    }))
}

pub(crate) async fn detail(
    State(s): State<AppState>,
    Path((repo, number)): Path<(String, u64)>,
) -> Result<Json<SyncedIssue>, ApiError> {
    if number == 0 {
        return Err(ApiError::bad_request("issue number must be positive"));
    }
    let found = s.issues_store.lock().ok().and_then(|store| {
        store
            .slots
            .get(&repo)
            .and_then(|slot| slot.snapshot.as_ref())
            .and_then(|snap| snap.issues.iter().find(|i| i.number == number).cloned())
    });
    let Some(item) = found else {
        return Err(ApiError::not_found(format!(
            "issue {repo}#{number} not in synced cache yet"
        )));
    };
    Ok(Json(item))
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::{BuildClass, RiskTier};
    use std::path::PathBuf;

    fn sample_repo(host: GitHost, pattern: &str, tags: &[&str]) -> RepoConfig {
        RepoConfig {
            path: PathBuf::new(),
            host,
            remote: None,
            remote_pattern: Some(pattern.into()),
            remote_url: None,
            public: false,
            default_branch: "main".into(),
            build_class: BuildClass::Light,
            required_tags: tags.iter().map(|s| (*s).to_owned()).collect(),
            risk_tier: RiskTier::T1,
            ui_globs: Vec::new(),
            security_globs: Vec::new(),
            notes: None,
        }
    }

    #[test]
    fn elects_only_eligible_worker_per_repo_and_respects_gitlab_tag() {
        let mut repos = BTreeMap::new();
        repos.insert(
            "Nimolu".into(),
            sample_repo(GitHost::Github, "imsobluu/Nimolu", &["node"]),
        );
        repos.insert(
            "automation-studio".into(),
            sample_repo(
                GitHost::Gitlab,
                "andrew.jetrin/automation-studio",
                &["python", "gitlab"],
            ),
        );

        let mut store = IssuesStore::default();
        let t0 = Instant::now();

        // Non-gitlab worker only gets Nimolu, never automation-studio.
        let elected_win =
            store.on_heartbeat("win-1", &["node".into(), "python".into()], &repos, t0);
        assert_eq!(elected_win, vec!["Nimolu".to_owned()]);

        // GitLab worker gets automation-studio (Nimolu is already in-flight on win-1).
        let elected_mac = store.on_heartbeat(
            "mac-1",
            &["node".into(), "python".into(), "gitlab".into()],
            &repos,
            t0 + Duration::from_secs(2),
        );
        assert_eq!(elected_mac, vec!["automation-studio".to_owned()]);

        // Second GitLab worker gets nothing while mac-1 lease is active.
        assert!(
            store
                .on_heartbeat(
                    "wsl-1",
                    &["node".into(), "python".into(), "gitlab".into()],
                    &repos,
                    t0 + Duration::from_secs(5),
                )
                .is_empty()
        );

        // If mac-1 fails (e.g. off VPN), store cools down mac-1 and fails over to wsl-1.
        let fail_snap = RepoIssuesSnapshot {
            repo: "automation-studio".into(),
            tracker: "gitlab".into(),
            host: "gitlab-saas.shopeemobile.com".into(),
            scope: "andrew.jetrin/automation-studio".into(),
            fetched_at: 100,
            issues: Vec::new(),
            error: Some("dial tcp: i/o timeout".into()),
        };
        store.ingest_snapshots("mac-1", vec![fail_snap], t0 + Duration::from_secs(6));
        assert!(
            store
                .on_heartbeat(
                    "mac-1",
                    &["node".into(), "python".into(), "gitlab".into()],
                    &repos,
                    t0 + Duration::from_secs(25),
                )
                .is_empty()
        );
        assert_eq!(
            store.on_heartbeat(
                "wsl-1",
                &["node".into(), "python".into(), "gitlab".into()],
                &repos,
                t0 + Duration::from_secs(25),
            ),
            vec!["automation-studio".to_owned()]
        );
    }
}
