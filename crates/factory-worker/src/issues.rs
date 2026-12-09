//! Worker-side GitHub (`gh`) & GitLab (`glab`) issue fetcher.
//!
//! Runs on eligible workers that already hold forge CLI authentication and VPN/network access
//! (so private GitHub repos and internal corporate GitLab hosts work without Coordinator tokens).
//! Strictly obeys Hard Invariant #4: `gh` is never invoked for `host = "gitlab"`.

use factory_core::{
    GitHost, IssueActor, IssueLabel, RepoConfig, RepoIssuesSnapshot, SyncedIssue,
    SyncedIssueComment, SyncedIssueEvent,
};
use factory_sandbox::find_on_path;
use serde_json::Value;
use std::{
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{process::Command, sync::Semaphore, task::JoinSet};

const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const COMMENT_FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const PER_PAGE: usize = 50;
const COMMENTS_PER_ISSUE: usize = 25;
const EVENTS_PER_ISSUE: usize = 40;
const TIMELINE_PER_PAGE: usize = 40;
const MAX_ISSUES_WITH_TIMELINE: usize = 20;
const COMMENT_CONCURRENCY: usize = 4;
const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_COMMENT_BYTES: usize = 8 * 1024;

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

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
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

fn parse_github_issue(repo: &str, remote: &RepoRemote, value: &Value) -> Option<SyncedIssue> {
    if value.get("pull_request").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let number = value
        .get("number")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)?;
    let title = truncate_utf8(value.get("title").and_then(Value::as_str)?, 500);
    let state = match value.get("state").and_then(Value::as_str) {
        Some("closed") => "closed",
        _ => "open",
    };
    let url = value
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let body = truncate_utf8(
        value
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        MAX_BODY_BYTES,
    );
    let author = parse_actor(value.get("user"), "login");
    let assignees = value
        .get("assignees")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_actor(Some(v), "login"))
                .take(16)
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
                .take(32)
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
    Some(SyncedIssue {
        repo: repo.to_owned(),
        tracker: "github".to_owned(),
        host: remote.domain.clone(),
        scope: remote.scope.clone(),
        number,
        display_key: format!("#{number}"),
        title,
        state: state.to_owned(),
        url,
        body,
        author,
        assignees,
        labels,
        comment_count,
        comments: Vec::new(),
        events: Vec::new(),
        created_at,
        updated_at,
    })
}

fn parse_gitlab_issue(repo: &str, remote: &RepoRemote, value: &Value) -> Option<SyncedIssue> {
    let number = value
        .get("iid")
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)?;
    let title = truncate_utf8(value.get("title").and_then(Value::as_str)?, 500);
    let state = match value.get("state").and_then(Value::as_str) {
        Some("closed") => "closed",
        _ => "open",
    };
    let url = value
        .get("web_url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let body = truncate_utf8(
        value
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        MAX_BODY_BYTES,
    );
    let author = parse_actor(value.get("author"), "username");
    let assignees = value
        .get("assignees")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| parse_actor(Some(v), "username"))
                .take(16)
                .collect()
        })
        .unwrap_or_default();
    let labels = value
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| {
                    if let Some(name) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        return Some(IssueLabel {
                            name: name.to_owned(),
                            color: None,
                        });
                    }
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
                .take(32)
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
    Some(SyncedIssue {
        repo: repo.to_owned(),
        tracker: "gitlab".to_owned(),
        host: remote.domain.clone(),
        scope: remote.scope.clone(),
        number,
        display_key: format!("#{number}"),
        title,
        state: state.to_owned(),
        url,
        body,
        author,
        assignees,
        labels,
        comment_count,
        comments: Vec::new(),
        events: Vec::new(),
        created_at,
        updated_at,
    })
}

fn summarize_stderr(stderr: &[u8], fallback: &str) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // `glab` often prints a bare "ERROR" header on line 1 with the actual reason on line 2+.
    let useful: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| !l.eq_ignore_ascii_case("error") && !l.eq_ignore_ascii_case("error:"))
        .take(2)
        .collect();
    let summary = if !useful.is_empty() {
        useful.join(" — ")
    } else if let Some(first) = lines.first() {
        (*first).to_owned()
    } else {
        fallback.to_owned()
    };
    truncate_utf8(&summary, 256)
}

fn parse_comment_id(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.trim().is_empty() => Some(truncate_utf8(s.trim(), 64)),
        _ => None,
    }
}

fn parse_github_comment(value: &Value) -> Option<SyncedIssueComment> {
    let id = parse_comment_id(value.get("id"))?;
    let body = truncate_utf8(
        value
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        MAX_COMMENT_BYTES,
    );
    if body.trim().is_empty() {
        return None;
    }
    let author = parse_actor(value.get("user"), "login");
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let url = value
        .get("html_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| s.starts_with("https://"))
        .map(str::to_owned);
    Some(SyncedIssueComment {
        id,
        author,
        body,
        created_at,
        url,
    })
}

fn parse_gitlab_comment(value: &Value) -> Option<SyncedIssueComment> {
    if value
        .get("system")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let id = parse_comment_id(value.get("id"))?;
    let body = truncate_utf8(
        value
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        MAX_COMMENT_BYTES,
    );
    if body.trim().is_empty() {
        return None;
    }
    let author = parse_actor(value.get("author"), "username");
    let created_at = value
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Some(SyncedIssueComment {
        id,
        author,
        body,
        created_at,
        url: None,
    })
}

fn parse_github_timeline(raw: &[Value]) -> (Vec<SyncedIssueComment>, Vec<SyncedIssueEvent>) {
    let mut comments = Vec::new();
    let mut events = Vec::new();
    for (idx, value) in raw.iter().enumerate() {
        let kind = value
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "commented" => {
                if comments.len() < COMMENTS_PER_ISSUE
                    && let Some(comment) = parse_github_comment(value)
                {
                    comments.push(comment);
                }
            }
            "cross-referenced" if events.len() < EVENTS_PER_ISSUE => {
                let actor = parse_actor(value.get("actor"), "login");
                let created_at = value
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let source_issue = value.get("source").and_then(|s| s.get("issue"));
                let number = source_issue
                    .and_then(|i| i.get("number"))
                    .and_then(Value::as_u64);
                let repo_full = source_issue
                    .and_then(|i| i.get("repository"))
                    .and_then(|r| r.get("full_name"))
                    .and_then(Value::as_str);
                let link_label = match (repo_full, number) {
                    (Some(repo), Some(num)) => Some(format!("{repo}#{num}")),
                    (None, Some(num)) => Some(format!("#{num}")),
                    _ => None,
                };
                let link_url = source_issue
                    .and_then(|i| i.get("html_url"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| s.starts_with("https://"))
                    .map(str::to_owned);
                if link_label.is_some() {
                    let id = parse_comment_id(value.get("id"))
                        .unwrap_or_else(|| format!("xref-{idx}-{created_at}"));
                    events.push(SyncedIssueEvent {
                        id: truncate_utf8(&id, 64),
                        kind: "cross_referenced".to_owned(),
                        actor,
                        text: "referenced this from".to_owned(),
                        link_label,
                        link_url,
                        created_at,
                    });
                }
            }
            "closed" | "reopened" if events.len() < EVENTS_PER_ISSUE => {
                let actor = parse_actor(value.get("actor"), "login");
                let created_at = value
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let id = parse_comment_id(value.get("id"))
                    .unwrap_or_else(|| format!("{kind}-{idx}-{created_at}"));
                let text = if kind == "closed" {
                    "closed this".to_owned()
                } else {
                    "reopened this".to_owned()
                };
                events.push(SyncedIssueEvent {
                    id: truncate_utf8(&id, 64),
                    kind: kind.to_owned(),
                    actor,
                    text,
                    link_label: None,
                    link_url: None,
                    created_at,
                });
            }
            _ => {}
        }
    }
    (comments, events)
}

fn parse_gitlab_notes(raw: &[Value]) -> (Vec<SyncedIssueComment>, Vec<SyncedIssueEvent>) {
    let mut comments = Vec::new();
    let mut events = Vec::new();
    for value in raw {
        let is_system = value
            .get("system")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !is_system {
            if comments.len() < COMMENTS_PER_ISSUE
                && let Some(comment) = parse_gitlab_comment(value)
            {
                comments.push(comment);
            }
        } else if events.len() < EVENTS_PER_ISSUE
            && let Some(id) = parse_comment_id(value.get("id"))
        {
            let body = truncate_utf8(
                value
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim(),
                512,
            );
            if !body.is_empty() {
                let kind = if body == "closed" || body.starts_with("closed ") {
                    "closed"
                } else if body == "reopened" || body.starts_with("reopened ") {
                    "reopened"
                } else {
                    "system"
                };
                events.push(SyncedIssueEvent {
                    id,
                    kind: kind.to_owned(),
                    actor: parse_actor(value.get("author"), "username"),
                    text: body,
                    link_label: None,
                    link_url: None,
                    created_at: value
                        .get("created_at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                });
            }
        }
    }
    (comments, events)
}

async fn fetch_issue_timeline(
    remote: &RepoRemote,
    number: u64,
) -> (Vec<SyncedIssueComment>, Vec<SyncedIssueEvent>) {
    match remote.host {
        GitHost::Github => {
            let bin = find_on_path("gh").unwrap_or_else(|| PathBuf::from("gh"));
            let endpoint = format!(
                "repos/{}/issues/{number}/timeline?per_page={TIMELINE_PER_PAGE}",
                remote.scope
            );
            let mut cmd = Command::new(bin);
            cmd.arg("api").arg(&endpoint);
            if remote.domain != "github.com" {
                cmd.arg("--hostname").arg(&remote.domain);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(COMMENT_FETCH_TIMEOUT, cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    serde_json::from_slice::<Vec<Value>>(&out.stdout)
                        .map(|raw| parse_github_timeline(&raw))
                        .unwrap_or_default()
                }
                _ => (Vec::new(), Vec::new()),
            }
        }
        GitHost::Gitlab => {
            let bin = find_on_path("glab").unwrap_or_else(|| PathBuf::from("glab"));
            let encoded = encode_gitlab_project(&remote.scope);
            let endpoint = format!(
                "projects/{encoded}/issues/{number}/notes?per_page={TIMELINE_PER_PAGE}&sort=asc"
            );
            let mut cmd = Command::new(bin);
            cmd.arg("api")
                .arg(&endpoint)
                .env("GITLAB_HOST", &remote.domain)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(COMMENT_FETCH_TIMEOUT, cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    serde_json::from_slice::<Vec<Value>>(&out.stdout)
                        .map(|raw| parse_gitlab_notes(&raw))
                        .unwrap_or_default()
                }
                _ => (Vec::new(), Vec::new()),
            }
        }
    }
}

async fn populate_issue_comments(remote: &RepoRemote, issues: &mut [SyncedIssue]) {
    let targets: Vec<(usize, u64)> = issues
        .iter()
        .enumerate()
        .take(MAX_ISSUES_WITH_TIMELINE)
        .map(|(idx, issue)| (idx, issue.number))
        .collect();
    if targets.is_empty() {
        return;
    }
    let sem = Arc::new(Semaphore::new(COMMENT_CONCURRENCY));
    let mut join_set = JoinSet::new();
    for (idx, number) in targets {
        let sem = Arc::clone(&sem);
        let remote = remote.clone();
        join_set.spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return (idx, Vec::new(), Vec::new());
            };
            let (comments, events) = fetch_issue_timeline(&remote, number).await;
            (idx, comments, events)
        });
    }
    while let Some(res) = join_set.join_next().await {
        if let Ok((idx, comments, events)) = res
            && let Some(issue) = issues.get_mut(idx)
        {
            issue.comments = comments;
            issue.events = events;
        }
    }
}

/// Fetch up to 50 recent issues (`state=all`) for `repo_name` using `gh` (GitHub) or `glab` (GitLab).
pub(crate) async fn fetch_repo_issues(
    repo_name: &str,
    cfg: &RepoConfig,
) -> Option<RepoIssuesSnapshot> {
    let remote = resolve_repo_remote(cfg)?;
    let fetched_at = now_epoch_sec();
    let tracker = match remote.host {
        GitHost::Github => "github",
        GitHost::Gitlab => "gitlab",
    };

    let result: Result<Vec<SyncedIssue>, String> = match remote.host {
        GitHost::Github => {
            let bin = find_on_path("gh").unwrap_or_else(|| PathBuf::from("gh"));
            let endpoint = format!(
                "repos/{}/issues?state=all&sort=updated&direction=desc&per_page={PER_PAGE}",
                remote.scope
            );
            let mut cmd = Command::new(bin);
            cmd.arg("api").arg(&endpoint);
            if remote.domain != "github.com" {
                cmd.arg("--hostname").arg(&remote.domain);
            }
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(FETCH_TIMEOUT, cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    match serde_json::from_slice::<Vec<Value>>(&out.stdout) {
                        Ok(raw) => Ok(raw
                            .iter()
                            .filter_map(|v| parse_github_issue(repo_name, &remote, v))
                            .collect()),
                        Err(e) => Err(truncate_utf8(&format!("invalid gh JSON: {e}"), 256)),
                    }
                }
                Ok(Ok(out)) => Err(summarize_stderr(&out.stderr, "gh api failed")),
                Ok(Err(e)) => Err(truncate_utf8(&format!("failed to run gh: {e}"), 256)),
                Err(_) => Err("gh api timed out".to_owned()),
            }
        }
        GitHost::Gitlab => {
            let bin = find_on_path("glab").unwrap_or_else(|| PathBuf::from("glab"));
            let encoded = encode_gitlab_project(&remote.scope);
            let endpoint = format!(
                "projects/{encoded}/issues?state=all&order_by=updated_at&sort=desc&per_page={PER_PAGE}&with_labels_details=true"
            );
            let mut cmd = Command::new(bin);
            cmd.arg("api")
                .arg(&endpoint)
                .env("GITLAB_HOST", &remote.domain)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(FETCH_TIMEOUT, cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => {
                    match serde_json::from_slice::<Vec<Value>>(&out.stdout) {
                        Ok(raw) => Ok(raw
                            .iter()
                            .filter_map(|v| parse_gitlab_issue(repo_name, &remote, v))
                            .collect()),
                        Err(e) => Err(truncate_utf8(&format!("invalid glab JSON: {e}"), 256)),
                    }
                }
                Ok(Ok(out)) => Err(summarize_stderr(&out.stderr, "glab api failed")),
                Ok(Err(e)) => Err(truncate_utf8(&format!("failed to run glab: {e}"), 256)),
                Err(_) => Err("glab api timed out".to_owned()),
            }
        }
    };

    let snapshot = match result {
        Ok(mut issues) => {
            populate_issue_comments(&remote, &mut issues).await;
            RepoIssuesSnapshot {
                repo: repo_name.to_owned(),
                tracker: tracker.to_owned(),
                host: remote.domain,
                scope: remote.scope,
                fetched_at,
                issues,
                error: None,
            }
        }
        Err(error) => RepoIssuesSnapshot {
            repo: repo_name.to_owned(),
            tracker: tracker.to_owned(),
            host: remote.domain,
            scope: remote.scope,
            fetched_at,
            issues: Vec::new(),
            error: Some(error),
        },
    };
    snapshot.is_valid().then_some(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_github_and_gitlab_issues_with_body_and_skips_prs() {
        let gh_remote = RepoRemote {
            host: GitHost::Github,
            domain: "github.com".into(),
            scope: "imsobluu/Nimolu".into(),
        };
        let pr = json!({ "number": 9, "title": "PR", "state": "open", "pull_request": {} });
        assert!(parse_github_issue("Nimolu", &gh_remote, &pr).is_none());

        let issue = json!({
            "number": 4,
            "title": "Fix login",
            "state": "open",
            "body": "Steps to reproduce",
            "html_url": "https://github.com/imsobluu/Nimolu/issues/4",
            "user": { "login": "alice" },
            "labels": [{ "name": "bug", "color": "d73a4a" }],
            "comments": 1,
            "created_at": "2026-12-01T00:00:00Z",
            "updated_at": "2026-12-08T00:00:00Z"
        });
        let parsed = parse_github_issue("Nimolu", &gh_remote, &issue).expect("gh issue");
        assert_eq!(parsed.body, "Steps to reproduce");
        assert_eq!(parsed.display_key, "#4");

        let gl_remote = RepoRemote {
            host: GitHost::Gitlab,
            domain: "gitlab-saas.shopeemobile.com".into(),
            scope: "andrew.jetrin/automation-studio".into(),
        };
        let gl_issue = json!({
            "iid": 11,
            "title": "Sync timeout",
            "state": "opened",
            "description": "Internal details",
            "web_url": "https://gitlab-saas.shopeemobile.com/andrew.jetrin/automation-studio/-/issues/11",
            "author": { "username": "andrew.jetrin" },
            "labels": ["ops"],
            "user_notes_count": 0,
            "created_at": "2026-12-02T00:00:00Z",
            "updated_at": "2026-12-08T00:00:00Z"
        });
        let parsed_gl = parse_gitlab_issue("automation-studio", &gl_remote, &gl_issue).expect("gl");
        assert_eq!(parsed_gl.state, "open");
        assert_eq!(parsed_gl.body, "Internal details");
        assert_eq!(
            encode_gitlab_project("andrew.jetrin/automation-studio"),
            "andrew.jetrin%2Fautomation-studio"
        );
    }

    #[test]
    fn parses_github_and_gitlab_comments_and_skips_gitlab_system_notes() {
        let gh_comment = json!({
            "id": 987654,
            "body": "Looks good to me!",
            "user": { "login": "imsobluu", "avatar_url": "https://avatars.githubusercontent.com/u/1" },
            "created_at": "2026-12-08T12:00:00Z",
            "html_url": "https://github.com/imsobluu/factory/issues/39#issuecomment-987654"
        });
        let parsed_gh = parse_github_comment(&gh_comment).expect("gh comment");
        assert_eq!(parsed_gh.id, "987654");
        assert_eq!(parsed_gh.body, "Looks good to me!");
        assert_eq!(
            parsed_gh.author.as_ref().map(|a| a.login.as_str()),
            Some("imsobluu")
        );

        let gl_system = json!({
            "id": 1,
            "system": true,
            "body": "closed",
            "author": { "username": "andrew.jetrin" },
            "created_at": "2026-12-08T12:00:00Z"
        });
        assert!(parse_gitlab_comment(&gl_system).is_none());

        let gl_note = json!({
            "id": 2,
            "system": false,
            "body": "Reproduced on staging",
            "author": { "username": "kan.triyavan" },
            "created_at": "2026-12-08T12:05:00Z"
        });
        let parsed_gl = parse_gitlab_comment(&gl_note).expect("gl note");
        assert_eq!(parsed_gl.id, "2");
        assert_eq!(parsed_gl.body, "Reproduced on staging");
        assert_eq!(
            parsed_gl.author.as_ref().map(|a| a.login.as_str()),
            Some("kan.triyavan")
        );

        let gh_timeline = vec![
            json!({
                "event": "commented",
                "id": 100,
                "body": "Follow-up",
                "user": { "login": "imsobluu" },
                "created_at": "2026-12-08T13:38:21Z"
            }),
            json!({
                "event": "cross-referenced",
                "actor": { "login": "imsobluu" },
                "created_at": "2026-12-08T13:51:55Z",
                "source": {
                    "issue": {
                        "number": 40,
                        "html_url": "https://github.com/imsobluu/factory/pull/40",
                        "repository": { "full_name": "imsobluu/factory" }
                    }
                }
            }),
            json!({
                "event": "closed",
                "id": 102,
                "actor": { "login": "imsobluu" },
                "created_at": "2026-12-08T14:02:20Z"
            }),
        ];
        let (comments, events) = parse_github_timeline(&gh_timeline);
        assert_eq!(comments.len(), 1);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "cross_referenced");
        assert_eq!(events[0].link_label.as_deref(), Some("imsobluu/factory#40"));
        assert_eq!(events[1].kind, "closed");

        let (gl_comments, gl_events) = parse_gitlab_notes(&[gl_system, gl_note]);
        assert_eq!(gl_comments.len(), 1);
        assert_eq!(gl_events.len(), 1);
        assert_eq!(gl_events[0].kind, "closed");

        assert_eq!(
            summarize_stderr(
                b"ERROR\n  dial tcp: lookup gitlab-saas: no such host\n",
                "fallback"
            ),
            "dial tcp: lookup gitlab-saas: no such host"
        );
    }
}
