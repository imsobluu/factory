use crate::Result;
use factory_core::{FactoryConfig, FactoryDefaults, RepoConfig, RunRecord, RunStatus, StateStore};
use factory_store::SqliteStore;
use factory_verify::{
    WorktreeMeta, list_worktree_metadata, prune_worktrees, published_request_merged,
    remote_branch_deleted, remove_worktree, unlocked_worktree_head,
};
use std::{collections::BTreeSet, fs, io, path::Path};
use tokio::{runtime::Handle, sync::watch};

fn expired(run: &RunRecord, config: &FactoryDefaults, now: i64) -> bool {
    let hours = match run.status {
        RunStatus::Queued | RunStatus::Running => return false,
        RunStatus::Pass | RunStatus::NoChanges => config.worktree_retention_hours,
        _ => config.failed_worktree_retention_hours,
    };
    now.saturating_sub(run.updated_at) >= i64::from(hours) * 3600
}

async fn published_and_finished(
    run: &RunRecord,
    repo: &RepoConfig,
    branch: &str,
    head: &str,
) -> bool {
    let Some(proof) = &run.proof_packet else {
        return false;
    };
    let Some(url) = &proof.pr_url else {
        return false;
    };
    run.status == RunStatus::Pass
        && run.request.options.draft_pr
        && proof.branch.as_deref() == Some(branch)
        && proof.commit_sha.as_deref() == Some(head)
        && (remote_branch_deleted(repo, branch).await.unwrap_or(false)
            || published_request_merged(repo, url, branch, head)
                .await
                .unwrap_or(false))
}

pub(crate) fn sweep(
    root: &Path,
    config: &FactoryConfig,
    worker: &SqliteStore,
    shutdown: &watch::Receiver<bool>,
) -> Result<()> {
    let worktrees = root.join("worktrees");
    if !config.factory.worktree_gc_enabled || !real_directory(&worktrees)? {
        return Ok(());
    }
    let candidates = list_worktree_metadata(&worktrees, None)?;
    if candidates.is_empty() {
        return Ok(());
    }
    worker.reap_expired_leases()?;
    // Match `factory clean`'s lock order and fence standalone runs using the same root.
    let local = SqliteStore::open(root.join("state/factory.db"))?;
    let now = chrono::Utc::now().timestamp();
    let mut affected = BTreeSet::new();
    let mut pruned_worktrees = 0;
    let mut reclaimed_bytes = 0u64;
    for tree in candidates {
        if *shutdown.borrow() {
            break;
        }
        match prune_candidate(&tree, config, &local, worker, now, shutdown) {
            Ok(Some(bytes)) => {
                pruned_worktrees += 1;
                reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
                affected.insert(tree.repo_dir);
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(run_id = %tree.run_id, %e, "worker worktree GC skipped candidate")
            }
        }
    }
    for repo in affected {
        if let Err(e) = prune_worktrees(&repo) {
            tracing::warn!(repo = %repo.display(), %e, "git worktree prune failed");
        }
    }
    tracing::info!(
        pruned_worktrees,
        reclaimed_bytes,
        "worker worktree GC finished"
    );
    Ok(())
}

fn prune_candidate(
    tree: &WorktreeMeta,
    config: &FactoryConfig,
    local: &SqliteStore,
    worker: &SqliteStore,
    now: i64,
    shutdown: &watch::Receiver<bool>,
) -> Result<Option<u64>> {
    let Some(repo) = config.repos.get(&tree.repo_name) else {
        return Ok(None);
    };
    let Some(run) = worker.get_run(tree.run_id)? else {
        return Ok(None);
    };
    if run.request.repo != tree.repo_name
        || !run.status.is_terminal()
        || repo.path.canonicalize()? != tree.repo_dir
        || !real_directory(&tree.worktree_dir)?
    {
        return Ok(None);
    }
    let force = expired(&run, &config.factory, now);
    if !force && !(run.status == RunStatus::Pass && run.request.options.draft_pr) {
        return Ok(None);
    }
    let Some(head) = unlocked_worktree_head(tree)? else {
        return Ok(None);
    };
    if !force
        && !Handle::current().block_on(published_and_finished(&run, repo, &tree.branch, &head))
    {
        return Ok(None);
    }
    let bytes = worktree_bytes(&tree.worktree_dir)?;
    let removed = local.with_idle_worktree(tree.run_id, |_| -> Result<_> {
        worker.with_idle_worktree(tree.run_id, |current| -> Result<_> {
            // Recheck after the remote queries and file walk, with new leases fenced out.
            if *shutdown.borrow()
                || current.as_ref() != Some(&run)
                || unlocked_worktree_head(tree)?.as_deref() != Some(&head)
            {
                return Ok(false);
            }
            remove_worktree(tree, force, false)?;
            Ok(true)
        })
    })?;
    Ok((removed.flatten() == Some(true)).then_some(bytes))
}

fn real_directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn worktree_bytes(root: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let device = fs::symlink_metadata(root)?.dev();
    let mut bytes = 0u64;
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            #[cfg(unix)]
            if meta.dev() != device {
                return Err(io::Error::other("worktree spans multiple filesystems"));
            }
            if meta.is_dir() {
                dirs.push(entry.path());
            } else if meta.is_file() {
                #[cfg(unix)]
                if meta.nlink() == 1 {
                    bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
                }
                #[cfg(not(unix))]
                {
                    bytes = bytes.saturating_add(meta.len());
                }
            }
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::{AgentCli, BlueprintKind, ExecutionOptions, NewRun, RiskTier};
    use std::{path::PathBuf, process::Command};

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        config: FactoryConfig,
        local_store: SqliteStore,
        worker: SqliteStore,
        stop: watch::Receiver<bool>,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let mut config =
                FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
            let repo = config.repos.get_mut("factory").unwrap();
            repo.path = root.join("repo");
            let remote = root.join("remote");
            fs::create_dir(&remote).unwrap();
            fs::create_dir(&repo.path).unwrap();
            git(&remote, &["init", "--bare", "-q"]);
            git(&repo.path, &["init", "-qb", "main"]);
            git(
                &repo.path,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "fixture",
                ],
            );
            git(
                &repo.path,
                &["remote", "add", "origin", remote.to_str().unwrap()],
            );
            fs::create_dir(root.join("state")).unwrap();
            let local_store = SqliteStore::open(root.join("state/factory.db")).unwrap();
            let worker = SqliteStore::open(root.join("state/worker.db")).unwrap();
            let registration = crate::remote::registration("fixture", &config);
            local_store.register_local_worker(&registration).unwrap();
            worker.register_local_worker(&registration).unwrap();
            Self {
                _dir: dir,
                root,
                config,
                local_store,
                worker,
                stop: watch::channel(false).1,
            }
        }

        fn run(&self, status: RunStatus, published: bool) -> (WorktreeMeta, NewRun, i64) {
            let repo = &self.config.repos["factory"];
            let mut run = NewRun::new(
                "factory",
                "fixture",
                BlueprintKind::Feature,
                RiskTier::T1,
                AgentCli::Codex,
            );
            run.options.draft_pr = published;
            let lease = self
                .worker
                .start_local_attempt(&run, "fixture", 90, false)
                .unwrap();
            let tree = factory_verify::create_worktree_at(
                &self.root.join("worktrees"),
                "factory",
                repo,
                run.run_id,
                &run.task,
                "factory",
                &ExecutionOptions {
                    base: Some("HEAD".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            if status.is_terminal() {
                let mut proof = crate::runner::initial_proof(&run);
                proof.status = status;
                if published {
                    use factory_core::{
                        GateOutcome, ReviewRole, ReviewVerdict, ReviewerSummary, StepSummary,
                        StructuredReview, VerificationAttempt, VerificationPlan,
                    };
                    let verified =
                        crate::runner::git(&tree.worktree_dir, &["rev-parse", "HEAD^{tree}"])
                            .unwrap();
                    let plan = VerificationPlan::for_candidate(
                        run.run_id,
                        run.blueprint,
                        &tree.base_sha,
                        &verified,
                        "fixture".into(),
                    );
                    let mut attempt = VerificationAttempt::new(plan.clone()).unwrap();
                    for id in &plan.required {
                        attempt.record(id, GateOutcome::Pass)
                    }
                    proof.verification_attempts.push(attempt);
                    proof.base_sha = Some(tree.base_sha.clone());
                    proof.verified_tree_sha = Some(verified);
                    proof.verify.ok = true;
                    proof.verify.secrets_ok = true;
                    proof.verify.tamper_ok = true;
                    proof.verify.steps.push(StepSummary {
                        name: "test".into(),
                        ok: true,
                        duration_ms: 1,
                        exit_code: Some(0),
                    });
                    proof.holdout.ok = true;
                    proof.holdout.status = "PASS".into();
                    proof.review.ok = true;
                    proof.review.results.push(ReviewerSummary {
                        role: ReviewRole::Change,
                        cli: AgentCli::Claude,
                        error: None,
                        review: Some(StructuredReview {
                            verdict: ReviewVerdict::Pass,
                            summary: "fixture".into(),
                            findings: vec![],
                        }),
                    });
                    proof.branch = Some(tree.branch.clone());
                    proof.commit_sha = Some(tree.base_sha.clone());
                    proof.pr_url = Some("https://example.invalid/team/repo/pull/7".into());
                }
                self.worker
                    .complete_run(&lease, status, Some(&proof))
                    .unwrap();
            }
            let updated_at = self.worker.get_run(run.run_id).unwrap().unwrap().updated_at;
            (tree, run, updated_at)
        }

        async fn prune(&self, tree: &WorktreeMeta, now: i64) -> Result<Option<u64>> {
            tokio::task::block_in_place(|| {
                prune_candidate(
                    tree,
                    &self.config,
                    &self.local_store,
                    &self.worker,
                    now,
                    &self.stop,
                )
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preserves_active_and_recent_worktrees_and_reclaims_expired_builds() {
        let f = Fixture::new();
        let (active, _, updated) = f.run(RunStatus::Running, false);
        assert_eq!(f.prune(&active, updated + 100 * 3600).await.unwrap(), None);
        assert!(active.worktree_dir.is_dir());

        let (completed, request, updated) = f.run(RunStatus::Pass, false);
        assert_eq!(
            f.prune(&completed, updated + 24 * 3600 - 1).await.unwrap(),
            None
        );
        let ongoing = f
            .local_store
            .start_local_attempt(&request, "fixture", 90, false)
            .unwrap();
        assert_eq!(
            f.prune(&completed, updated + 24 * 3600).await.unwrap(),
            None
        );
        assert!(completed.worktree_dir.is_dir());
        f.local_store
            .complete_run(&ongoing, RunStatus::NoChanges, None)
            .unwrap();
        assert!(
            f.prune(&completed, updated + 24 * 3600)
                .await
                .unwrap()
                .is_some()
        );

        for status in [
            RunStatus::FailVerify,
            RunStatus::InfraError,
            RunStatus::Interrupted,
        ] {
            let (failed, _, updated) = f.run(status, false);
            let target = failed.worktree_dir.join("target");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("local-build"), vec![1; 8192]).unwrap();
            assert_eq!(
                f.prune(&failed, updated + 72 * 3600 - 1).await.unwrap(),
                None
            );
            assert!(target.is_dir());
            assert!(
                f.prune(&failed, updated + 72 * 3600)
                    .await
                    .unwrap()
                    .unwrap()
                    >= 8192
            );
            assert!(!failed.worktree_dir.exists() && !failed.meta_path.exists());
            git(
                &failed.repo_dir,
                &[
                    "show-ref",
                    "--verify",
                    &format!("refs/heads/{}", failed.branch),
                ],
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn deleted_remote_branch_allows_early_cleanup_of_only_clean_unlocked_worktrees() {
        let f = Fixture::new();
        let (tree, _, updated) = f.run(RunStatus::Pass, true);
        git(
            &tree.repo_dir,
            &["worktree", "lock", tree.worktree_dir.to_str().unwrap()],
        );
        assert_eq!(f.prune(&tree, updated + 24 * 3600).await.unwrap(), None);
        git(
            &tree.repo_dir,
            &["worktree", "unlock", tree.worktree_dir.to_str().unwrap()],
        );

        let dirty = tree.worktree_dir.join("unpushed");
        fs::write(&dirty, "local work").unwrap();
        assert!(f.prune(&tree, updated).await.is_err());
        assert!(dirty.is_file());
        fs::remove_file(dirty).unwrap();
        let mut disabled = f.config.clone();
        disabled.factory.worktree_gc_enabled = false;
        tokio::task::block_in_place(|| sweep(&f.root, &disabled, &f.worker, &f.stop)).unwrap();
        assert!(tree.worktree_dir.is_dir());
        tokio::task::block_in_place(|| sweep(&f.root, &f.config, &f.worker, &f.stop)).unwrap();
        assert!(!tree.worktree_dir.exists());
    }
}
