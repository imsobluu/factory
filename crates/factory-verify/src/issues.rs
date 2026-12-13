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
            && !scope.paths.is_empty()
            && scope.paths.iter().all(|path| {
                path.split('/')
                    .all(|s| !matches!(s, "" | "." | ".." | ".git"))
                    && path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
            })
            && !crate::select_reviewers(repo, &scope.paths, false, false, false)
                .iter()
                .any(|item| item.role == factory_core::ReviewRole::Security)
    }

    pub fn permits_tree(&self, dir: &std::path::Path, base: &str, tree: &str) -> Result<bool> {
        let changes = crate::git::names(
            dir,
            &["diff", "--raw", "-z", "--no-renames", base, tree, "--"],
        )?;
        let (entries, remainder) = changes.as_chunks::<2>();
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
