//! Read-only GitHub & GitLab issue browser for configured Factory repositories.

use crate::{ApiError, AppState};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use factory_core::{GitHost, RepoConfig};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_TTL: Duration = Duration::from_secs(30);
const PER_PAGE: usize = 50;

#[derive(Debug, Default)]
pub(crate) struct IssuesCache {
    entries: BTreeMap<String, (Instant, IssuesResponse)>,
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
pub(crate) struct IssueActor {
    pub login: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IssueLabel {
    pub name: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IssueItem {
    pub repo: String,
    pub tracker: &'static str,
    pub host: String,
    pub scope: String,
    pub number: u64,
    pub display_key: String,
    pub title: String,
    pub state: &'static str,
    pub url: String,
    pub author: Option<IssueActor>,
    pub assignees: Vec<IssueActor>,
    pub labels: Vec<IssueLabel>,
    pub comment_count: u64,
    pub created_at: String,
    pub updated_at: String,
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
    pub issues: Vec<IssueItem>,
    pub errors: Vec<IssueRepoError>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IssueComment {
    pub id: String,
    pub author: Option<IssueActor>,
    pub body: String,
    pub created_at: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct IssueDetail {
    #[serde(flatten)]
    pub item: IssueItem,
    pub body: String,
    pub comments: Vec<IssueComment>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoRemote {
    host: GitHost,
    domain: String,
    scope: String,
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

fn resolve_repo_remote(cfg: &RepoConfig) -> Option<RepoRemote> {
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
                return Some(RepoRemote {
                    host: cfg.host,
                    domain: domain.to_ascii_lowercase(),
                    scope: scope.to_owned(),
                });
            }
        }
        if let Some(rest) = url.strip_prefix("git@")
            && let Some((domain, path)) = rest.split_once(':')
        {
            let scope = path.trim_matches('/').trim_end_matches(".git");
            if !domain.is_empty() && scope.contains('/') {
                return Some(RepoRemote {
                    host: cfg.host,
                    domain: domain.to_ascii_lowercase(),
                    scope: scope.to_owned(),
                });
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
    Some(RepoRemote {
        host: cfg.host,
        domain: domain.to_owned(),
        scope: scope.trim_matches('/').trim_end_matches(".git").to_owned(),
    })
}

fn encode_gitlab_project(scope: &str) -> String {
    let mut out = String::with_capacity(scope.len() + 8);
    for b in scope.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn github_token() -> Option<String> {
    std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GH_TOKEN"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn gitlab_token() -> Option<String> {
    std::env::var("GITLAB_TOKEN")
        .or_else(|_| std::env::var("GLAB_TOKEN"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn build_http_client() -> Result<reqwest::Client, ApiError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(FETCH_TIMEOUT)
        .user_agent("factory-coordinator")
        .build()
        .map_err(|_| ApiError::internal())
}

fn parse_actor(val: Option<&Value>, login_key: &str) -> Option<IssueActor> {
    let obj = val?.as_object()?;
    let login = obj
        .get(login_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let avatar_url = obj
        .get("avatar_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.starts_with("https://"))
        .map(str::to_owned);
    Some(IssueActor { login, avatar_url })
}

fn parse_github_issue(repo: &str, remote: &RepoRemote, value: &Value) -> Option<IssueItem> {
    // GitHub's /issues endpoint includes pull requests; exclude them.
    if value.get("pull_request").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let number = value.get("number").and_then(Value::as_u64)?;
    let title = value.get("title").and_then(Value::as_str)?.to_owned();
    let state = match value.get("state").and_then(Value::as_str) {
        Some("closed") => "closed",
        _ => "open",
    };
    let url = value
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let author = parse_actor(value.get("user"), "login");
    let assignees = value
        .get("assignees")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_actor(Some(v), "login"))
                .collect()
        })
        .unwrap_or_default();
    let labels = value
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let name = v.get("name").and_then(Value::as_str)?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let color = v
                        .get("color")
                        .and_then(Value::as_str)
                        .map(|c| c.trim().trim_start_matches('#'))
                        .filter(|c| c.len() == 6 && c.bytes().all(|b| b.is_ascii_hexdigit()))
                        .map(|c| format!("#{c}"));
                    Some(IssueLabel {
                        name: name.to_owned(),
                        color,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let comment_count = value.get("comments").and_then(Value::as_u64).unwrap_or(0);
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let updated_at = value
        .get("updated_at")
        .and_then(Value::as_str)
        .unwrap_or(&created_at)
        .to_owned();
    Some(IssueItem {
        repo: repo.to_owned(),
        tracker: "github",
        host: remote.domain.clone(),
        scope: remote.scope.clone(),
        number,
        display_key: format!("#{number}"),
        title,
        state,
        url,
        author,
        assignees,
        labels,
        comment_count,
        created_at,
        updated_at,
    })
}

fn parse_gitlab_issue(repo: &str, remote: &RepoRemote, value: &Value) -> Option<IssueItem> {
    let number = value.get("iid").and_then(Value::as_u64)?;
    let title = value.get("title").and_then(Value::as_str)?.to_owned();
    let state = match value.get("state").and_then(Value::as_str) {
        Some("closed") => "closed",
        _ => "open",
    };
    let url = value
        .get("web_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let author = parse_actor(value.get("author"), "username");
    let assignees = value
        .get("assignees")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_actor(Some(v), "username"))
                .collect()
        })
        .unwrap_or_default();
    let labels = value
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    let name = v.as_str()?.trim();
                    (!name.is_empty()).then(|| IssueLabel {
                        name: name.to_owned(),
                        color: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let comment_count = value
        .get("user_notes_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let updated_at = value
        .get("updated_at")
        .and_then(Value::as_str)
        .unwrap_or(&created_at)
        .to_owned();
    Some(IssueItem {
        repo: repo.to_owned(),
        tracker: "gitlab",
        host: remote.domain.clone(),
        scope: remote.scope.clone(),
        number,
        display_key: format!("#{number}"),
        title,
        state,
        url,
        author,
        assignees,
        labels,
        comment_count,
        created_at,
        updated_at,
    })
}

async fn fetch_repo_issues(
    client: &reqwest::Client,
    repo: &str,
    remote: &RepoRemote,
    state: &str,
    sort: &str,
) -> Result<Vec<IssueItem>, String> {
    match remote.host {
        GitHost::Github => {
            let api_base = if remote.domain == "github.com" {
                "https://api.github.com".to_owned()
            } else {
                format!("https://{}/api/v3", remote.domain)
            };
            let url = format!("{api_base}/repos/{}/issues", remote.scope);
            let mut req = client
                .get(&url)
                .query(&[
                    ("state", state),
                    ("sort", sort),
                    ("direction", "desc"),
                    ("per_page", &PER_PAGE.to_string()),
                ])
                .header("Accept", "application/vnd.github+json")
                .header("X-GitHub-Api-Version", "2022-11-28");
            if let Some(token) = github_token() {
                req = req.bearer_auth(token);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("request failed: {e}"))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(format!("GitHub API returned HTTP {}", status.as_u16()));
            }
            let raw: Vec<Value> = resp
                .json()
                .await
                .map_err(|e| format!("invalid JSON response: {e}"))?;
            Ok(raw
                .iter()
                .filter_map(|v| parse_github_issue(repo, remote, v))
                .collect())
        }
        GitHost::Gitlab => {
            let gl_state = match state {
                "open" => "opened",
                "closed" => "closed",
                _ => "all",
            };
            let gl_sort = match sort {
                "created" => "created_at",
                _ => "updated_at",
            };
            let encoded = encode_gitlab_project(&remote.scope);
            let url = format!("https://{}/api/v4/projects/{encoded}/issues", remote.domain);
            let mut req = client.get(&url).query(&[
                ("state", gl_state),
                ("order_by", gl_sort),
                ("sort", "desc"),
                ("per_page", &PER_PAGE.to_string()),
            ]);
            if let Some(token) = gitlab_token() {
                req = req.header("PRIVATE-TOKEN", token);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("request failed: {e}"))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(format!("GitLab API returned HTTP {}", status.as_u16()));
            }
            let raw: Vec<Value> = resp
                .json()
                .await
                .map_err(|e| format!("invalid JSON response: {e}"))?;
            Ok(raw
                .iter()
                .filter_map(|v| parse_gitlab_issue(repo, remote, v))
                .collect())
        }
    }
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
    let repo_filter = q
        .repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let cache_key = format!("{state}:{sort}:{}", repo_filter.as_deref().unwrap_or("*"));

    if !q.refresh.unwrap_or(false)
        && let Ok(cache) = s.issues_cache.lock()
        && let Some((ts, cached)) = cache.entries.get(&cache_key)
        && ts.elapsed() < CACHE_TTL
    {
        return Ok(Json(cached.clone()));
    }

    let cfg = s.config();
    let targets: Vec<(String, RepoRemote)> = cfg
        .repos
        .iter()
        .filter(|(name, _)| repo_filter.as_deref().is_none_or(|f| f == name.as_str()))
        .filter_map(|(name, repo_cfg)| {
            resolve_repo_remote(repo_cfg).map(|remote| (name.clone(), remote))
        })
        .collect();

    let mut tracker_counts: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    for (_, remote) in &targets {
        *tracker_counts
            .entry((tracker_name(remote.host), remote.domain.clone()))
            .or_insert(0) += 1;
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

    let client = build_http_client()?;
    let fetches = targets.iter().map(|(repo, remote)| async {
        let res = fetch_repo_issues(&client, repo, remote, state, sort).await;
        (repo.clone(), remote.clone(), res)
    });
    let results = join_all(fetches).await;

    let mut issues = Vec::new();
    let mut errors = Vec::new();
    for (repo, remote, res) in results {
        match res {
            Ok(mut items) => issues.append(&mut items),
            Err(message) => errors.push(IssueRepoError {
                repo,
                tracker: tracker_name(remote.host),
                host: remote.domain,
                message,
            }),
        }
    }

    if sort == "created" {
        issues.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    } else {
        issues.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    }

    let response = IssuesResponse {
        fetched_at: now_epoch_sec(),
        trackers,
        issues,
        errors,
    };

    if let Ok(mut cache) = s.issues_cache.lock() {
        cache
            .entries
            .insert(cache_key, (Instant::now(), response.clone()));
    }

    Ok(Json(response))
}

pub(crate) async fn detail(
    State(s): State<AppState>,
    Path((repo, number)): Path<(String, u64)>,
) -> Result<Json<IssueDetail>, ApiError> {
    if number == 0 {
        return Err(ApiError::bad_request("issue number must be positive"));
    }
    let cfg = s.config();
    let Some(repo_cfg) = cfg.repos.get(&repo) else {
        return Err(ApiError::not_found(format!("unknown repo {repo}")));
    };
    let Some(remote) = resolve_repo_remote(repo_cfg) else {
        return Err(ApiError::bad_request(format!(
            "repo {repo} has no configured remote"
        )));
    };
    let client = build_http_client()?;

    match remote.host {
        GitHost::Github => {
            let api_base = if remote.domain == "github.com" {
                "https://api.github.com".to_owned()
            } else {
                format!("https://{}/api/v3", remote.domain)
            };
            let issue_url = format!("{api_base}/repos/{}/issues/{number}", remote.scope);
            let comments_url = format!("{issue_url}/comments");
            let token = github_token();

            let build_req = |url: &str| {
                let mut r = client
                    .get(url)
                    .header("Accept", "application/vnd.github+json")
                    .header("X-GitHub-Api-Version", "2022-11-28");
                if let Some(t) = token.as_deref() {
                    r = r.bearer_auth(t);
                }
                r
            };

            let (issue_resp, comments_resp) = tokio::join!(
                build_req(&issue_url).send(),
                build_req(&comments_url).query(&[("per_page", "50")]).send()
            );

            let issue_resp = issue_resp
                .map_err(|e| ApiError::bad_request(format!("GitHub request failed: {e}")))?;
            if !issue_resp.status().is_success() {
                return Err(ApiError::bad_request(format!(
                    "GitHub API returned HTTP {}",
                    issue_resp.status().as_u16()
                )));
            }
            let issue_val: Value = issue_resp.json().await.map_err(|_| ApiError::internal())?;
            let Some(item) = parse_github_issue(&repo, &remote, &issue_val) else {
                return Err(ApiError::not_found("issue not found"));
            };
            let body = issue_val
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();

            let mut comments = Vec::new();
            if let Ok(resp) = comments_resp
                && resp.status().is_success()
                && let Ok(arr) = resp.json::<Vec<Value>>().await
            {
                for c in arr {
                    let id = c
                        .get("id")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    let body = c
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let created_at = c
                        .get("created_at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let url = c.get("html_url").and_then(Value::as_str).map(str::to_owned);
                    comments.push(IssueComment {
                        id,
                        author: parse_actor(c.get("user"), "login"),
                        body,
                        created_at,
                        url,
                    });
                }
            }

            Ok(Json(IssueDetail {
                item,
                body,
                comments,
            }))
        }
        GitHost::Gitlab => {
            let encoded = encode_gitlab_project(&remote.scope);
            let issue_url = format!(
                "https://{}/api/v4/projects/{encoded}/issues/{number}",
                remote.domain
            );
            let notes_url = format!("{issue_url}/notes");
            let token = gitlab_token();

            let build_req = |url: &str| {
                let mut r = client.get(url);
                if let Some(t) = token.as_deref() {
                    r = r.header("PRIVATE-TOKEN", t);
                }
                r
            };

            let (issue_resp, notes_resp) = tokio::join!(
                build_req(&issue_url).send(),
                build_req(&notes_url)
                    .query(&[("sort", "asc"), ("per_page", "50")])
                    .send()
            );

            let issue_resp = issue_resp
                .map_err(|e| ApiError::bad_request(format!("GitLab request failed: {e}")))?;
            if !issue_resp.status().is_success() {
                return Err(ApiError::bad_request(format!(
                    "GitLab API returned HTTP {}",
                    issue_resp.status().as_u16()
                )));
            }
            let issue_val: Value = issue_resp.json().await.map_err(|_| ApiError::internal())?;
            let Some(item) = parse_gitlab_issue(&repo, &remote, &issue_val) else {
                return Err(ApiError::not_found("issue not found"));
            };
            let body = issue_val
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();

            let mut comments = Vec::new();
            if let Ok(resp) = notes_resp
                && resp.status().is_success()
                && let Ok(arr) = resp.json::<Vec<Value>>().await
            {
                for c in arr {
                    if c.get("system").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    let id = c
                        .get("id")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    let body = c
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let created_at = c
                        .get("created_at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    comments.push(IssueComment {
                        id,
                        author: parse_actor(c.get("author"), "username"),
                        body,
                        created_at,
                        url: None,
                    });
                }
            }

            Ok(Json(IssueDetail {
                item,
                body,
                comments,
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_github_issue_and_skips_pull_requests() {
        let remote = RepoRemote {
            host: GitHost::Github,
            domain: "github.com".into(),
            scope: "imsobluu/factory".into(),
        };
        let pr = json!({
            "number": 44,
            "title": "Some PR",
            "state": "open",
            "pull_request": { "url": "https://api.github.com/repos/imsobluu/factory/pulls/44" }
        });
        assert!(parse_github_issue("factory", &remote, &pr).is_none());

        let issue = json!({
            "number": 12,
            "title": "Fix seatbelts",
            "state": "open",
            "html_url": "https://github.com/imsobluu/factory/issues/12",
            "user": { "login": "alice", "avatar_url": "https://avatars.githubusercontent.com/u/1" },
            "assignees": [{ "login": "bob" }],
            "labels": [{ "name": "bug", "color": "d73a4a" }],
            "comments": 3,
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-08T12:00:00Z"
        });
        let parsed = parse_github_issue("factory", &remote, &issue).expect("issue");
        assert_eq!(parsed.display_key, "#12");
        assert_eq!(parsed.labels[0].color.as_deref(), Some("#d73a4a"));
        assert_eq!(parsed.comment_count, 3);
    }

    #[test]
    fn parses_gitlab_issue_and_encodes_subgroup_path() {
        assert_eq!(
            encode_gitlab_project("group/sub/project"),
            "group%2Fsub%2Fproject"
        );
        let remote = RepoRemote {
            host: GitHost::Gitlab,
            domain: "gitlab.example.com".into(),
            scope: "group/project".into(),
        };
        let issue = json!({
            "iid": 7,
            "title": "Memory leak",
            "state": "opened",
            "web_url": "https://gitlab.example.com/group/project/-/issues/7",
            "author": { "username": "carol" },
            "labels": ["performance"],
            "user_notes_count": 2,
            "created_at": "2026-12-02T00:00:00Z",
            "updated_at": "2026-12-08T10:00:00Z"
        });
        let parsed = parse_gitlab_issue("proj", &remote, &issue).expect("gitlab issue");
        assert_eq!(parsed.state, "open");
        assert_eq!(parsed.display_key, "#7");
        assert_eq!(
            parsed.author.as_ref().map(|a| a.login.as_str()),
            Some("carol")
        );
    }
}
