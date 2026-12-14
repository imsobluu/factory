use crate::{
    Result, VerifyError,
    paths::{beneath, component, open_regular, read_prefix},
    process::{arg, checked, command, text},
};
use factory_core::{RepoConfig, Uuid};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fs, io,
    ops::Deref,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::NamedTempFile;

pub(crate) fn git_cmd(dir: &Path) -> Command {
    let mut cmd = command(dir, "git");
    cmd.args([
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "--no-optional-locks",
    ]);
    cmd
}
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(text(checked(git_cmd(dir).args(args))?)?
        .trim_end_matches(['\r', '\n'])
        .into())
}
pub(crate) fn names(dir: &Path, args: &[&str]) -> Result<Vec<String>> {
    text(checked(git_cmd(dir).args(args))?).map(|s| {
        s.split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    })
}
pub(crate) use resolve_commit as commit;

pub fn resolve_commit(dir: &Path, reference: &str) -> Result<String> {
    git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{reference}^{{commit}}"),
        ],
    )
}

pub fn compute_worktree_tree_sha(worktree_dir: &Path) -> Result<String> {
    let index = worktree_dir.join(git(worktree_dir, &["rev-parse", "--git-path", "index"])?);
    let scratch = tempfile::tempdir()?;
    let copy = scratch.path().join("index");
    match fs::File::open(index) {
        Ok(mut source) => {
            let mut dest = fs::File::create_new(&copy)?;
            io::copy(&mut source, &mut dest)?;
            // Git uses the index timestamp to recognize racily clean stat entries.
            dest.set_modified(source.metadata()?.modified()?)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let mut cmd = git_cmd(worktree_dir);
    checked(cmd.env("GIT_INDEX_FILE", &copy).args(["add", "-A", ":/"]))?;
    Ok(text(checked(
        git_cmd(worktree_dir)
            .env("GIT_INDEX_FILE", &copy)
            .arg("write-tree"),
    )?)?
    .trim()
    .into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeMeta {
    pub run_id: Uuid,
    pub repo_name: String,
    pub repo_dir: PathBuf,
    pub worktree_dir: PathBuf,
    pub branch: String,
    pub base_sha: String,
    pub meta_path: PathBuf,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInfo {
    #[serde(flatten)]
    pub meta: WorktreeMeta,
    pub head_sha: Option<String>,
    pub dirty: bool,
}
impl Deref for WorktreeInfo {
    type Target = WorktreeMeta;
    fn deref(&self) -> &Self::Target {
        &self.meta
    }
}

fn git_worktree_path(path: &Path) -> Result<Cow<'_, str>> {
    let value = arg(path)?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        // Git for Windows reports slash-separated paths and rejects the verbatim prefix.
        let converted = match path.components().next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::VerbatimDisk(_) => value[4..].replace('\\', "/"),
                Prefix::VerbatimUNC(..) => format!("//{}", value[8..].replace('\\', "/")),
                Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                    return Err(VerifyError::Invalid(
                        "unsupported Windows Git worktree path".into(),
                    ));
                }
                Prefix::UNC(..) | Prefix::Disk(_) => value.replace('\\', "/"),
            },
            _ => value.replace('\\', "/"),
        };
        Ok(Cow::Owned(converted))
    }
    #[cfg(not(windows))]
    Ok(Cow::Borrowed(value))
}

pub fn create_worktree(
    worktrees_root: &Path,
    repo_name: &str,
    config: &RepoConfig,
    run_id: Uuid,
    task: &str,
    prefix: &str,
) -> Result<WorktreeMeta> {
    create_worktree_at(
        worktrees_root,
        repo_name,
        config,
        run_id,
        task,
        prefix,
        &Default::default(),
    )
}

fn ensure_local_repo(config: &RepoConfig, remote: &str) -> Result<()> {
    let path = &config.path;
    if path.as_os_str().is_empty() {
        return Err(VerifyError::Invalid(
            "no local repository path configured".into(),
        ));
    }
    match fs::read_dir(path) {
        Ok(mut entries) => {
            if entries.next().transpose()?.is_some() {
                if !path.join(".git").try_exists()? {
                    // A bare repo is valid. An unrelated directory inside another checkout is not.
                    git(path, &["rev-parse", "--resolve-git-dir", "."]).map_err(|_| {
                        VerifyError::Invalid(
                            "local repository path is nonempty and is not a Git repository".into(),
                        )
                    })?;
                }
                return Ok(());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let url = config.clone_url().ok_or_else(|| {
        VerifyError::Invalid(format!(
            "local repository path is missing or empty and no remote_url is configured ({})",
            path.display()
        ))
    })?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let clone = tempfile::tempdir_in(parent)?;
    let output = git_cmd(clone.path())
        .args(["clone", "--no-tags", "--origin", remote, "--", &url, "."])
        .output()?;
    if !output.status.success() {
        if path.join(".git").is_dir() {
            return Ok(());
        }
        return Err(VerifyError::Command {
            program: "git clone".into(),
            code: output.status.code(),
        });
    }
    // Windows cannot rename over an empty directory. remove_dir never removes its contents.
    #[cfg(windows)]
    match fs::remove_dir(path) {
        Ok(()) => {}
        Err(_) if path.join(".git").is_dir() => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    match fs::rename(clone.path(), path) {
        Ok(()) => Ok(()),
        Err(_) if path.join(".git").is_dir() => Ok(()), // A concurrent clone was published first.
        Err(e) => Err(e.into()),
    }
}

pub fn create_worktree_at(
    worktrees_root: &Path,
    repo_name: &str,
    config: &RepoConfig,
    run_id: Uuid,
    task: &str,
    prefix: &str,
    options: &factory_core::ExecutionOptions,
) -> Result<WorktreeMeta> {
    component(repo_name)?;
    let remote = config.remote.as_deref().unwrap_or("origin");
    ensure_local_repo(config, remote)?;
    let repo_dir = config.path.canonicalize()?;
    let common = git(
        &repo_dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let registration = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(Path::new(&common).join("factory-worktree.lock"))?;
    registration.lock()?;
    let def = &config.default_branch;
    let base_sha = if let Some(base) = &options.base {
        commit(&repo_dir, base)?
    } else {
        git(
            &repo_dir,
            &["check-ref-format", &format!("refs/heads/{def}")],
        )?;
        git(&repo_dir, &["remote", "get-url", "--", remote])?;
        git(
            &repo_dir,
            &[
                "fetch",
                "--no-tags",
                "--",
                remote,
                &format!("refs/heads/{def}:refs/remotes/{remote}/{def}"),
            ],
        )?;
        commit(&repo_dir, &format!("refs/remotes/{remote}/{def}"))?
    };
    let slug = task
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let slug = slug[..slug.len().min(36)].trim_end_matches('-');
    let branch = format!(
        "{prefix}/{}-{}",
        if slug.is_empty() { "task" } else { slug },
        &run_id.simple().to_string()[..8]
    );
    let branch = options.branch.clone().unwrap_or(branch);
    if branch.starts_with('-') || branch.starts_with("@{") {
        return Err(VerifyError::Invalid("invalid branch name".into()));
    }
    if prefix.starts_with('-') || prefix.is_empty() {
        return Err(VerifyError::Invalid("invalid branch prefix".into()));
    }
    git(&repo_dir, &["check-ref-format", "--branch", &branch])?;
    fs::create_dir_all(worktrees_root)?;
    let root = beneath(worktrees_root, Path::new(repo_name))?;
    fs::create_dir_all(&root)?;
    let dir = root.join(run_id.to_string());
    let meta = WorktreeMeta {
        run_id,
        repo_name: repo_name.into(),
        repo_dir,
        worktree_dir: dir,
        branch,
        base_sha,
        meta_path: root.join(format!("{run_id}.meta.json")),
    };
    let git_path = git_worktree_path(&meta.worktree_dir)?;
    let tmp = NamedTempFile::new_in(&root)?;
    serde_json::to_writer(tmp.as_file(), &meta)?;
    tmp.as_file().sync_all()?;
    git(
        &meta.repo_dir,
        &[
            "worktree",
            "add",
            "-b",
            &meta.branch,
            "--",
            git_path.as_ref(),
            &meta.base_sha,
        ],
    )?;
    if let Err(e) = tmp.persist_noclobber(&meta.meta_path) {
        git(&meta.repo_dir, &["worktree", "remove", "--", &git_path])?;
        git(
            &meta.repo_dir,
            &[
                "update-ref",
                "-d",
                &format!("refs/heads/{}", meta.branch),
                &meta.base_sha,
            ],
        )?;
        return Err(e.error.into());
    }
    Ok(meta)
}

pub fn list_worktree_metadata(root: &Path, repo_filter: Option<&str>) -> Result<Vec<WorktreeMeta>> {
    let mut result = Vec::new();
    if !root.try_exists()? {
        return Ok(result);
    }
    for repo in fs::read_dir(root.canonicalize()?)? {
        let repo = repo?;
        if !repo.file_type()?.is_dir()
            || repo_filter
                .is_some_and(|r| !repo.file_name().to_string_lossy().eq_ignore_ascii_case(r))
        {
            continue;
        }
        for file in fs::read_dir(repo.path())? {
            let file = file?;
            if !file.file_type()?.is_file()
                || !file.file_name().to_string_lossy().ends_with(".meta.json")
            {
                continue;
            }
            let meta: WorktreeMeta =
                serde_json::from_reader(open_regular(&repo.path(), Path::new(&file.file_name()))?)?;
            if meta.meta_path != file.path()
                || file.path() != repo.path().join(format!("{}.meta.json", meta.run_id))
                || meta.worktree_dir != repo.path().join(meta.run_id.to_string())
                || meta.repo_name.as_str() != repo.file_name()
            {
                return Err(VerifyError::Invalid(
                    "worktree metadata path mismatch".into(),
                ));
            }
            result.push(meta);
        }
    }
    result.sort_by_key(|w| (w.repo_name.clone(), w.run_id));
    Ok(result)
}

pub fn list_worktrees(root: &Path, repo_filter: Option<&str>) -> Result<Vec<WorktreeInfo>> {
    list_worktree_metadata(root, repo_filter)?
        .into_iter()
        .map(|meta| {
            let exists = beneath(
                root,
                &Path::new(&meta.repo_name).join(meta.run_id.to_string()),
            )?
            .try_exists()?;
            Ok(WorktreeInfo {
                head_sha: if exists {
                    Some(commit(&meta.worktree_dir, "HEAD")?)
                } else {
                    None
                },
                dirty: exists
                    && !git(
                        &meta.worktree_dir,
                        &["status", "--porcelain", "--untracked-files=all"],
                    )?
                    .is_empty(),
                meta,
            })
        })
        .collect()
}

/// Read the head from the registered linked worktree and respect Git's worktree locks.
pub fn unlocked_worktree_head(meta: &WorktreeMeta) -> Result<Option<String>> {
    let Some(parent) = meta.worktree_dir.parent() else {
        return Ok(None);
    };
    if beneath(parent, Path::new(&meta.run_id.to_string()))? != meta.worktree_dir {
        return Ok(None);
    }
    let path = git_worktree_path(&meta.worktree_dir)?;
    let registered = format!("worktree {path}");
    let branch = format!("branch refs/heads/{}", meta.branch);
    let list = git(&meta.repo_dir, &["worktree", "list", "--porcelain", "-z"])?;
    for entry in list.split("\0\0").skip(1) {
        let mut fields = entry.split('\0');
        if fields.next() != Some(&registered) {
            continue;
        }
        let head = fields.next().and_then(|f| f.strip_prefix("HEAD "));
        if fields.next() == Some(&branch)
            && !fields.any(|f| f.starts_with("locked") || f.starts_with("prunable"))
            && fs::symlink_metadata(&meta.worktree_dir)?.is_dir()
        {
            open_regular(&meta.worktree_dir, Path::new(".git"))?;
            let common_dir = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
            if git(&meta.worktree_dir, &common_dir)? == git(&meta.repo_dir, &common_dir)? {
                return Ok(head.map(str::to_owned));
            }
        }
    }
    Ok(None)
}

pub fn prune_worktrees(repo_dir: &Path) -> Result<()> {
    git(repo_dir, &["worktree", "prune"])?;
    Ok(())
}

pub async fn remote_branch_deleted(repo: &RepoConfig, branch: &str) -> Result<bool> {
    use crate::process::run;
    use std::time::Duration;

    let remote = repo.remote.as_deref().unwrap_or("origin");
    let reference = format!("refs/heads/{branch}");
    git(&repo.path, &["check-ref-format", &reference])?;
    let fetch = git(&repo.path, &["remote", "get-url", "--all", "--", remote])?;
    let push = git(
        &repo.path,
        &["remote", "get-url", "--push", "--all", "--", remote],
    )?;
    if fetch != push || fetch.contains('\n') {
        return Ok(false);
    }
    let mut cmd = tokio::process::Command::from(git_cmd(&repo.path));
    cmd.args([
        "ls-remote",
        "--exit-code",
        "--refs",
        "--",
        remote,
        &reference,
    ]);
    let output = run(&mut cmd, None, Duration::from_secs(5), 8192).await?;
    Ok(output.status.code() == Some(2))
}

pub fn remove_discovery_worktree(meta: &WorktreeMeta) -> Result<()> {
    if meta.branch != format!("qa/discovery-{}", &meta.run_id.simple().to_string()[..8])
        || unlocked_worktree_head(meta)?.as_ref() != Some(&meta.base_sha)
    {
        return Err(VerifyError::Invalid("discovery worktree changed".into()));
    }
    remove_worktree(meta, false, false)?;
    let reference = format!("refs/heads/{}", meta.branch);
    if names(&meta.repo_dir, &["worktree", "list", "--porcelain", "-z"])?
        .contains(&format!("branch {reference}"))
    {
        return Err(VerifyError::Invalid("discovery branch in use".into()));
    }
    git(
        &meta.repo_dir,
        &["update-ref", "--no-deref", "-d", &reference, &meta.base_sha],
    )?;
    Ok(())
}

pub fn remove_worktree(meta: &WorktreeMeta, force: bool, delete_branch: bool) -> Result<()> {
    let exists = meta.worktree_dir.try_exists()?;
    if exists
        && git(&meta.worktree_dir, &["symbolic-ref", "HEAD"])?
            != format!("refs/heads/{}", meta.branch)
    {
        return Err(VerifyError::Invalid("worktree branch changed".into()));
    }
    let git_path = git_worktree_path(&meta.worktree_dir)?;
    let entry = format!("worktree {git_path}");
    if exists || names(&meta.repo_dir, &["worktree", "list", "--porcelain", "-z"])?.contains(&entry)
    {
        let mut args = vec!["worktree", "remove"];
        if force {
            args.push("--force");
        }
        args.extend(["--", &git_path]);
        git(&meta.repo_dir, &args)?;
    }
    if delete_branch {
        git(
            &meta.repo_dir,
            &[
                "branch",
                if force { "-D" } else { "-d" },
                "--",
                &meta.branch,
            ],
        )?;
    }
    match fs::remove_file(&meta.meta_path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffContext {
    pub branch: String,
    pub head_sha: String,
    pub base_ref: String,
    pub changed_files: Vec<String>,
    pub diff_stat: String,
    pub diff_excerpt: String,
}

pub fn collect_diff_context(
    repo_dir: &Path,
    base_ref: Option<&str>,
    default_branch: &str,
    remote: &str,
) -> Result<DiffContext> {
    let head_sha = commit(repo_dir, "HEAD")?;
    let branch = git(repo_dir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let (base_ref, base) = if let Some(r) = base_ref {
        (r.to_owned(), commit(repo_dir, r)?)
    } else {
        [
            format!("{remote}/{default_branch}"),
            format!("origin/{default_branch}"),
            default_branch.to_owned(),
            "HEAD~1".into(),
        ]
        .into_iter()
        .find_map(|r| commit(repo_dir, &r).ok().map(|c| (r, c)))
        .ok_or_else(|| VerifyError::Invalid("no diff base found".into()))?
    };
    let base = git(repo_dir, &["merge-base", &base, &head_sha])?;
    let mut changed_files = names(
        repo_dir,
        &["diff", "--no-renames", "--name-only", "-z", &base, "--"],
    )?;
    let untracked = names(
        repo_dir,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )?;
    let mut diff_stat = git(
        repo_dir,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--stat",
            &base,
            "--",
        ],
    )?;
    let mut cmd = git_cmd(repo_dir);
    cmd.args(["diff", "--no-ext-diff", "--no-textconv", &base, "--"])
        .stdout(std::process::Stdio::piped());
    let mut child = cmd.spawn()?;
    use std::io::Read;
    let mut preview = Vec::new();
    let mut pipe = child
        .stdout
        .take()
        .ok_or_else(|| VerifyError::Invalid("missing diff output".into()))?;
    const CAP: usize = 28_000;
    pipe.by_ref()
        .take((4 * CAP + 1) as u64)
        .read_to_end(&mut preview)?;
    io::copy(&mut pipe, &mut io::sink())?;
    if !child.wait()?.success() {
        return Err(VerifyError::Invalid("git diff failed".into()));
    }
    let mut preview = String::from_utf8_lossy(&preview).into_owned();
    for path in &untracked {
        diff_stat.push_str(&format!("\n + {path} (untracked)"));
        if preview.len() > 4 * CAP {
            continue;
        }
        if let Ok(file) = open_regular(repo_dir, Path::new(path)) {
            let bytes = read_prefix(file, 16 * 1024 + 1)?;
            if bytes.len() <= 16 * 1024 && !bytes.contains(&0) {
                preview.push_str(&format!(
                    "\n+++ b/{path} (untracked)\n{}",
                    String::from_utf8_lossy(&bytes)
                ));
            }
        }
    }
    const NOTICE: &str = "\n[diff truncated]";
    if preview.chars().nth(CAP).is_some() {
        preview = preview.chars().take(CAP - NOTICE.len()).collect();
        preview.push_str(NOTICE);
    }
    changed_files.extend(untracked);
    changed_files.sort();
    changed_files.dedup();
    Ok(DiffContext {
        branch,
        head_sha,
        base_ref,
        changed_files,
        diff_stat,
        diff_excerpt: preview,
    })
}

pub fn commit_tree(repo: &Path, sha: &str) -> Result<String> {
    let id = resolve_commit(repo, sha)?;
    git(repo, &["rev-parse", "--verify", &format!("{id}^{{tree}}")])
}
