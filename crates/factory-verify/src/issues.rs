use crate::{
    Result, VerifyError,
    process::{checked, command},
};
use factory_core::{GitHost, RepoConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::Command;

pub(crate) fn host_command(repo: &RepoConfig) -> Command {
    let mut cmd = command(
        &repo.path,
        match repo.host {
            GitHost::Github => "gh",
            GitHost::Gitlab => "glab",
        },
    );
    if let Some(project) = repo.remote_pattern.as_deref().filter(|p| !p.is_empty()) {
        cmd.args(["-R", project]);
    }
    cmd
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueInfo {
    pub host: GitHost,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub url: String,
    pub state: String,
    pub labels: Vec<String>,
}
#[derive(Deserialize)]
struct Issue {
    #[serde(alias = "iid")]
    number: u64,
    title: String,
    #[serde(default, alias = "description")]
    body: Option<String>,
    #[serde(alias = "web_url")]
    url: String,
    state: String,
    #[serde(default)]
    labels: Vec<Value>,
}
impl Issue {
    fn info(self, host: GitHost) -> IssueInfo {
        IssueInfo {
            host,
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            url: self.url,
            state: self.state,
            labels: self
                .labels
                .iter()
                .filter_map(|l| l.as_str().or_else(|| l["name"].as_str()))
                .map(str::to_owned)
                .collect(),
        }
    }
}
const FIELDS: &str = "number,title,body,url,state,labels";
pub fn list_issues(repo: &RepoConfig, label: Option<&str>, limit: u32) -> Result<Vec<IssueInfo>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut cmd = host_command(repo);
    cmd.args(["issue", "list"]);
    match repo.host {
        GitHost::Github => cmd.args(["--state", "open", "--json", FIELDS, "--limit"]),
        GitHost::Gitlab => cmd.args(["--output", "json", "--per-page"]),
    }
    .arg(limit.to_string());
    if let Some(l) = label {
        cmd.arg("--label").arg(l);
    }
    Ok(serde_json::from_slice::<Vec<Issue>>(&checked(&mut cmd)?)?
        .into_iter()
        .take(limit as usize)
        .map(|i| i.info(repo.host))
        .collect())
}
pub fn fetch_issue(repo: &RepoConfig, number: u64) -> Result<IssueInfo> {
    if number == 0 {
        return Err(VerifyError::Invalid("issue number must be positive".into()));
    }
    let mut cmd = host_command(repo);
    cmd.args(["issue", "view", &number.to_string()]);
    match repo.host {
        GitHost::Github => cmd.args(["--json", FIELDS]),
        GitHost::Gitlab => cmd.args(["--output", "json"]),
    };
    Ok(serde_json::from_slice::<Issue>(&checked(&mut cmd)?)?.info(repo.host))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisedIssue {
    #[serde(flatten)]
    pub issue: IssueInfo,
    pub supervision: IssueScope,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueScope {
    pub label: String,
    pub paths: Vec<String>,
    pub deadline: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ScopeApproval>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeApproval {
    pub base: String,
    pub digest: String,
}

pub fn security_sensitive(repo: &RepoConfig, paths: &[String]) -> bool {
    crate::select_reviewers(repo, paths, false, false, false)
        .iter()
        .any(|item| item.role == factory_core::ReviewRole::Security)
}

pub fn valid_scope(paths: &[String]) -> bool {
    !paths.is_empty()
        && paths
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == paths.len()
        && paths.iter().all(|path| {
            path.split('/')
                .all(|s| !matches!(s, "" | "." | "..") && !s.eq_ignore_ascii_case(".git"))
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        })
}

pub fn protected_scope(paths: &[String]) -> bool {
    let [source, regression] = paths else {
        return false;
    };
    valid_scope(paths)
        && source.ends_with(".rs")
        && source.split('/').any(|part| part == "src")
        && !source.split('/').any(|part| part == "tests")
        && !source.ends_with("/build.rs")
        && regression.ends_with(".rs")
        && regression.split('/').any(|part| part == "tests")
        && paths
            .iter()
            .all(|path| path.split('/').all(|part| !part.starts_with('.')))
}

pub fn protected_inputs(repo: &RepoConfig, base: &str, paths: &[String]) -> Result<bool> {
    if !protected_scope(paths) || !security_sensitive(repo, paths) {
        return Ok(false);
    }
    let entries = crate::git::names(
        &repo.path,
        &["ls-tree", "-z", base, "--", &paths[0], &paths[1]],
    )?;
    Ok(entries.len() == 1
        && entries[0].starts_with("100644 blob ")
        && entries[0]
            .split_once('\t')
            .is_some_and(|(_, name)| name == paths[0]))
}

pub fn scope_digest(
    repo: &RepoConfig,
    issue: &IssueInfo,
    paths: &[String],
    label: &str,
    base: &str,
) -> Result<String> {
    Ok(factory_core::sha256(&serde_json::to_vec(&(
        "factory-supervision-v1",
        &repo.remote_pattern,
        &repo.default_branch,
        repo.risk_tier,
        issue.number,
        &issue.url,
        &issue.title,
        &issue.body,
        paths,
        label,
        base,
    ))?))
}

pub fn default_tip(repo: &RepoConfig) -> Result<String> {
    let reference = format!("refs/heads/{}", repo.default_branch);
    let output = crate::git::git(
        &repo.path,
        &[
            "ls-remote",
            "--refs",
            "--",
            repo.remote.as_deref().unwrap_or("origin"),
            &reference,
        ],
    )?;
    let (sha, name) = output
        .split_once('\t')
        .ok_or_else(|| VerifyError::Invalid("missing default branch".into()))?;
    if name != reference
        || !matches!(sha.len(), 40 | 64)
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(VerifyError::Invalid("unexpected default branch".into()));
    }
    Ok(sha.to_owned())
}

impl SupervisedIssue {
    pub fn eligible(&self, repo: &RepoConfig, live: &IssueInfo, now: i64) -> bool {
        let scope = &self.supervision;
        repo.host == GitHost::Github
            && live.host == repo.host
            && self.issue.number > 0
            && self.issue.number == live.number
            && self.issue.url == live.url
            && live.url.ends_with(&format!("/issues/{}", live.number))
            && self.issue.title == live.title
            && self.issue.body == live.body
            && live.state.eq_ignore_ascii_case("open")
            && !scope.label.trim().is_empty()
            && live.labels.contains(&scope.label)
            && now < scope.deadline
            && valid_scope(&scope.paths)
            && match &scope.approval {
                None => !security_sensitive(repo, &scope.paths),
                Some(approval) => {
                    repo.risk_tier == factory_core::RiskTier::T2
                        && protected_scope(&scope.paths)
                        && security_sensitive(repo, &scope.paths)
                        && repo.remote_pattern.as_ref().is_some_and(|name| {
                            live.url == format!("https://github.com/{name}/issues/{}", live.number)
                        })
                        && scope_digest(repo, live, &scope.paths, &scope.label, &approval.base)
                            .is_ok_and(|digest| digest == approval.digest)
                }
            }
    }

    pub fn permits_tree(&self, dir: &std::path::Path, base: &str, tree: &str) -> Result<bool> {
        let changes = crate::git::names(
            dir,
            &["diff", "--raw", "-z", "--no-renames", base, tree, "--"],
        )?;
        let (entries, remainder) = changes.as_chunks::<2>();
        if let Some(approval) = &self.supervision.approval
            && (approval.base != base
                || !protected_scope(&self.supervision.paths)
                || entries.len() != 2
                || !entries.iter().any(|[header, path]| {
                    path == &self.supervision.paths[0] && header.ends_with(" M")
                })
                || !entries.iter().any(|[header, path]| {
                    path == &self.supervision.paths[1] && header.ends_with(" A")
                }))
        {
            return Ok(false);
        }
        Ok(!entries.is_empty()
            && remainder.is_empty()
            && entries.iter().all(|[header, path]| {
                let fields = header.split_whitespace().collect::<Vec<_>>();
                matches!(
                    fields.as_slice(),
                    [":100644", "100644", _, _, "M"] | [":000000", "100644", _, _, "A"]
                ) && self.supervision.paths.contains(path)
            }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelApproval {
    pub actor: String,
    pub actor_id: u64,
    pub event_id: u64,
}

pub fn label_approval(
    repo: &RepoConfig,
    number: u64,
    label: &str,
) -> Result<Option<LabelApproval>> {
    let project = repo.remote_pattern.as_deref().filter(|v| !v.is_empty());
    if project.is_some_and(|name| {
        name.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
    }) {
        return Err(VerifyError::Invalid("invalid forge project".into()));
    }
    let (program, path) = match repo.host {
        GitHost::Github => (
            "gh",
            format!(
                "repos/{}/issues/{number}/events?per_page=100",
                project.unwrap_or("{owner}/{repo}")
            ),
        ),
        GitHost::Gitlab => (
            "glab",
            format!(
                "projects/{}/issues/{number}/resource_label_events?per_page=100",
                project.unwrap_or(":id").replace('/', "%2F")
            ),
        ),
    };
    let bytes = checked(command(&repo.path, program).args(["api", &path, "--paginate"]))?;
    latest_approval(repo.host, label, &bytes)
}

fn latest_approval(host: GitHost, label: &str, bytes: &[u8]) -> Result<Option<LabelApproval>> {
    let invalid = || VerifyError::Invalid("invalid label history".into());
    let mut latest = None;
    let mut seen = std::collections::BTreeSet::new();
    for page in serde_json::Deserializer::from_slice(bytes).into_iter::<Vec<Value>>() {
        for row in page? {
            let (action, actor, login) = match host {
                GitHost::Github => (&row["event"], &row["actor"], "login"),
                GitHost::Gitlab => (&row["action"], &row["user"], "username"),
            };
            let added = match (host, action.as_str()) {
                (GitHost::Github, Some("labeled")) | (GitHost::Gitlab, Some("add")) => true,
                (GitHost::Github, Some("unlabeled")) | (GitHost::Gitlab, Some("remove")) => false,
                _ => continue,
            };
            if row["label"]["name"].as_str().ok_or_else(invalid)? != label {
                continue;
            }
            let event_id = row["id"]
                .as_u64()
                .filter(|id| *id > 0)
                .ok_or_else(invalid)?;
            if !seen.insert(event_id) {
                return Err(invalid());
            }
            if latest.as_ref().is_some_and(|(id, _)| *id > event_id) {
                continue;
            }
            let approval = if added {
                Some(LabelApproval {
                    actor: actor[login]
                        .as_str()
                        .filter(|v| !v.trim().is_empty())
                        .ok_or_else(invalid)?
                        .to_owned(),
                    actor_id: actor["id"]
                        .as_u64()
                        .filter(|id| *id > 0)
                        .ok_or_else(invalid)?,
                    event_id,
                })
            } else {
                None
            };
            latest = Some((event_id, approval));
        }
    }
    Ok(latest.and_then(|(_, approval)| approval))
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    #[test]
    fn labels_bind_the_last_application_across_pages() -> Result<()> {
        let add = r#"[{"event":"labeled","id":1,"label":{"name":"ok"},"actor":{"id":5,"login":"owner"}}]"#;
        let remove = r#"[{"event":"unlabeled","id":2,"label":{"name":"ok"}}]"#;
        let replace = r#"[{"event":"labeled","id":3,"label":{"name":"ok"},"actor":{"id":6,"login":"other"}}]"#;
        let read = |s: &str| latest_approval(GitHost::Github, "ok", s.as_bytes());
        assert_eq!(read(&format!("{remove}{add}"))?, None);
        assert_eq!(
            read(&format!("{add}{remove}{replace}"))?.unwrap().actor,
            "other"
        );
        assert!(read(&format!("{add}{add}")).is_err());
        assert!(read(&add.replace("login", "author")).is_err());
        let lab = add
            .replace("event", "action")
            .replace("labeled", "add")
            .replace("actor", "user")
            .replace("login", "username");
        assert_eq!(
            latest_approval(GitHost::Gitlab, "ok", lab.as_bytes())?,
            read(add)?
        );
        Ok(())
    }
}
