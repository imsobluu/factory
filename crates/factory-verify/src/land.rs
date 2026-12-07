use crate::{
    Result, VerifyError,
    git::{git, names},
    issues::host_command,
    list_worktrees,
    process::checked,
    remove_worktree,
};
use factory_core::{GitHost, RepoConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Default, Debug, Clone, Copy)]
pub enum MergeStrategy {
    #[default]
    Squash,
    Merge,
    Rebase,
}
pub struct LandOptions<'a> {
    pub repo_name: &'a str,
    pub repo_config: &'a RepoConfig,
    pub number: u64,
    pub worktrees_root: &'a Path,
    pub strategy: MergeStrategy,
    pub ready: bool,
    pub skip_checks: bool,
    pub dry_run: bool,
    pub keep_branch: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandResult {
    pub ok: bool,
    pub dry_run: bool,
    pub merged: bool,
    pub head_sha: String,
    pub removed: Vec<PathBuf>,
    pub synced: bool,
}

fn view(repo: &RepoConfig, number: &str) -> Result<Value> {
    let mut cmd = host_command(repo);
    match repo.host {
        GitHost::Github => cmd.args([
            "pr",
            "view",
            number,
            "--json",
            "state,isDraft,headRefName,headRefOid,isCrossRepository,mergeable,statusCheckRollup",
        ]),
        GitHost::Gitlab => cmd.args(["mr", "view", number, "--output", "json"]),
    };
    Ok(serde_json::from_slice(&checked(&mut cmd)?)?)
}

pub async fn published_request_merged(
    repo: &RepoConfig,
    url: &str,
    branch: &str,
    sha: &str,
) -> Result<bool> {
    let marker = match repo.host {
        GitHost::Github => "/pull/",
        GitHost::Gitlab => "/-/merge_requests/",
    };
    let Some((_, number)) = url.rsplit_once(marker) else {
        return Ok(false);
    };
    let Ok(number) = number.parse::<std::num::NonZeroU64>() else {
        return Ok(false);
    };
    let mut cmd = tokio::process::Command::from(host_command(repo));
    let number = number.to_string();
    match repo.host {
        GitHost::Github => cmd.args([
            "pr",
            "view",
            &number,
            "--json",
            "state,url,headRefName,headRefOid",
        ]),
        GitHost::Gitlab => cmd.args(["mr", "view", &number, "--output", "json"]),
    };
    let output =
        crate::process::run(&mut cmd, None, std::time::Duration::from_secs(5), 65536).await?;
    if !output.status.success() {
        return Ok(false);
    }
    let pr: Value = serde_json::from_slice(&output.stdout)?;
    Ok(match repo.host {
        GitHost::Github => {
            pr["state"] == "MERGED"
                && pr["url"] == url
                && pr["headRefName"] == branch
                && pr["headRefOid"] == sha
        }
        GitHost::Gitlab => {
            pr["state"] == "merged"
                && pr["web_url"] == url
                && pr["source_branch"] == branch
                && pr["sha"] == sha
        }
    })
}

struct Head<'a> {
    sha: &'a str,
    branch: &'a str,
    draft: bool,
    same_repo: bool,
}
fn inspect(host: GitHost, v: &Value, skip: bool) -> Result<Head<'_>> {
    let (state, sha, branch, draft, conflict, same_repo, green) = match host {
        GitHost::Github => (
            "OPEN",
            &v["headRefOid"],
            &v["headRefName"],
            v["isDraft"].as_bool(),
            v["mergeable"] != "MERGEABLE",
            v["isCrossRepository"].as_bool() == Some(false),
            v["statusCheckRollup"].as_array().is_some_and(|checks| {
                !checks.is_empty()
                    && checks.iter().all(|c| match c["__typename"].as_str() {
                        Some("CheckRun") => {
                            c["status"] == "COMPLETED"
                                && matches!(
                                    c["conclusion"].as_str(),
                                    Some("SUCCESS" | "SKIPPED" | "NEUTRAL")
                                )
                        }
                        Some("StatusContext") => c["state"] == "SUCCESS",
                        _ => false,
                    })
            }),
        ),
        GitHost::Gitlab => (
            "opened",
            &v["sha"],
            &v["source_branch"],
            v["draft"].as_bool().or(v["work_in_progress"].as_bool()),
            v["has_conflicts"].as_bool() != Some(false),
            v["source_project_id"].is_u64() && v["source_project_id"] == v["target_project_id"],
            v["head_pipeline"]["status"] == "success" && v["head_pipeline"]["sha"] == v["sha"],
        ),
    };
    if v["state"] != state || conflict {
        return Err(VerifyError::Invalid(
            "request is closed, conflicted or mergeability is unknown".into(),
        ));
    }
    let sha = sha
        .as_str()
        .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| VerifyError::Invalid("missing or invalid remote head SHA".into()))?;
    let branch = branch
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| VerifyError::Invalid("missing source branch".into()))?;
    let draft = draft.ok_or_else(|| VerifyError::Invalid("missing draft status".into()))?;
    if !skip && !green {
        return Err(VerifyError::Invalid(
            "CI has not passed for the request head".into(),
        ));
    }
    Ok(Head {
        sha,
        branch,
        draft,
        same_repo,
    })
}

fn checked_out(dir: &Path, branch: &str) -> Result<Option<PathBuf>> {
    let mut path = None;
    for field in names(dir, &["worktree", "list", "--porcelain", "-z"])? {
        if let Some(p) = field.strip_prefix("worktree ") {
            path = Some(PathBuf::from(p));
        }
        if field == format!("branch refs/heads/{branch}") {
            return Ok(path);
        }
    }
    Ok(None)
}

pub fn land_pull_request(opts: &LandOptions<'_>) -> Result<LandResult> {
    if opts.number == 0 {
        return Err(VerifyError::Invalid("PR/MR number must be positive".into()));
    }
    let repo = opts.repo_config;
    let n = &opts.number.to_string();
    let initial = view(repo, n)?;
    let h = inspect(repo.host, &initial, opts.skip_checks)?;
    if h.draft && !opts.ready {
        return Err(VerifyError::Invalid("draft requires --ready".into()));
    }
    let mut result = LandResult {
        ok: true,
        dry_run: opts.dry_run,
        merged: false,
        head_sha: h.sha.into(),
        removed: Vec::new(),
        synced: false,
    };
    if opts.dry_run {
        return Ok(result);
    }
    if h.draft {
        let mut cmd = host_command(repo);
        match repo.host {
            GitHost::Github => cmd.args(["pr", "ready", n]),
            GitHost::Gitlab => cmd.args(["mr", "update", n, "--ready"]),
        };
        checked(&mut cmd)?;
    }
    let delete_remote = !opts.keep_branch && h.same_repo && h.branch != repo.default_branch;
    let mut merge = host_command(repo);
    match repo.host {
        GitHost::Github => {
            merge.args([
                "pr",
                "merge",
                n,
                "--match-head-commit",
                h.sha,
                match opts.strategy {
                    MergeStrategy::Squash => "--squash",
                    MergeStrategy::Merge => "--merge",
                    MergeStrategy::Rebase => "--rebase",
                },
            ]);
            if delete_remote {
                merge.arg("--delete-branch");
            }
        }
        GitHost::Gitlab => {
            merge.args([
                "mr",
                "merge",
                n,
                "--yes",
                "--auto-merge=false",
                "--sha",
                h.sha,
            ]);
            if delete_remote {
                merge.arg("--remove-source-branch");
            }
            match opts.strategy {
                MergeStrategy::Squash => {
                    merge.arg("--squash");
                }
                MergeStrategy::Rebase => {
                    merge.arg("--rebase");
                }
                MergeStrategy::Merge => {}
            }
        }
    }
    checked(&mut merge)?;
    let post = view(repo, n)?;
    let (merged, head) = match repo.host {
        GitHost::Github => (post["state"] == "MERGED", &post["headRefOid"]),
        GitHost::Gitlab => (post["state"] == "merged", &post["sha"]),
    };
    if !merged || head != h.sha {
        result.ok = false;
        return Ok(result);
    }
    result.merged = true;
    let dir = repo.path.canonicalize()?;
    if h.same_repo && h.branch != repo.default_branch {
        for wt in list_worktrees(opts.worktrees_root, Some(opts.repo_name))? {
            if wt.repo_dir != dir
                || wt.branch != h.branch
                || wt.dirty
                || wt.head_sha.as_deref() != Some(h.sha)
            {
                continue;
            }
            if git(&wt.worktree_dir, &["symbolic-ref", "HEAD"])?
                != format!("refs/heads/{}", h.branch)
            {
                continue;
            }
            remove_worktree(&wt, false, false)?;
            result.removed.push(wt.worktree_dir.clone());
        }
        if !opts.keep_branch && !result.removed.is_empty() && checked_out(&dir, h.branch)?.is_none()
        {
            // Compare-and-delete refuses a branch that advanced during cleanup.
            git(
                &dir,
                &[
                    "update-ref",
                    "-d",
                    &format!("refs/heads/{}", h.branch),
                    h.sha,
                ],
            )?;
        }
    }
    if let Some(wt) = checked_out(&dir, &repo.default_branch)?
        && wt.is_dir()
        && git(&wt, &["status", "--porcelain", "--untracked-files=all"])?.is_empty()
    {
        let remote = repo.remote.as_deref().unwrap_or("origin");
        git(&wt, &["remote", "get-url", "--", remote])?;
        git(
            &wt,
            &["pull", "--ff-only", "--", remote, &repo.default_branch],
        )?;
        result.synced = true;
    }
    Ok(result)
}
