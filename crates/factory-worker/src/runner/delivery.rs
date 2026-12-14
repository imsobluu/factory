use super::*;
use serde_json::Value;

pub(super) fn supervised(t: &Task<'_>) -> Result<Option<SupervisedIssue>> {
    t.opts
        .request
        .issue
        .as_ref()
        .filter(|v| v.get("supervision").is_some())
        .map(|v| serde_json::from_value(v.clone()).map_err(Into::into))
        .transpose()
}

pub(super) fn issue_eligible(t: &Task<'_>) -> Result<bool> {
    let Some(issue) = &t.opts.request.issue else {
        return Ok(true);
    };
    if let Some(mut pinned) = supervised(t)? {
        if let Some((tree, deadline)) = &t.opts.renewal {
            if pinned.supervision.approval.is_none() || t.tree()? != *tree {
                return Ok(false);
            }
            pinned.supervision.deadline = *deadline;
        }
        let run = &t.opts.request;
        let opts = &run.options;
        if let Some(approval) = &pinned.supervision.approval {
            if t.remote.is_some()
                || !opts.draft_pr
                || run.risk_tier != RiskTier::T2
                || approval.base != t.meta.base_sha
                || opts.execution.base.as_ref() != Some(&approval.base)
                || default_tip(t.repo)? != approval.base
            {
                return Ok(false);
            }
            let policy = candidate_policy(&t.meta.worktree_dir, &approval.base, &approval.base)?;
            if policy.suite.is_none() || policy.cases.is_empty() || !policy.violations.is_empty() {
                return Ok(false);
            }
        }
        return Ok(t.remote.is_none()
            && issue.get("expires_at").is_none()
            && run.blueprint == BlueprintKind::Bugfix
            && opts.execution.full
            && !opts.execution.no_ui
            && !opts.execution.no_gate
            && !opts.execution.skip_holdout
            && !opts.allow_config_edit
            && !opts.unsafe_no_sandbox
            && pinned.eligible(
                t.repo,
                &fetch_issue(t.repo, pinned.issue.number)?,
                now_epoch_sec(),
            ));
    }
    let Some(deadline) = issue.get("expires_at") else {
        return Ok(true);
    };
    let Some(expires) = deadline.as_i64() else {
        return Ok(false);
    };
    if expires <= now_epoch_sec()
        || t.repo.risk_tier == RiskTier::T2
        || t.opts.request.risk_tier == RiskTier::T2
    {
        return Ok(false);
    }
    let Some(number) = issue.get("number").and_then(Value::as_u64) else {
        return Ok(issue["external_id"]
            .as_str()
            .is_some_and(|s| s.starts_with("qa:")));
    };
    let live = fetch_issue(t.repo, number)?;
    let Some(label) = issue["label"].as_str() else {
        return Ok(false);
    };
    let Some(approval) = label_approval(t.repo, number, label)? else {
        return Ok(false);
    };
    Ok(live.number == number
        && issue["approval"] == serde_json::to_value(approval)?
        && issue["url"] == live.url
        && matches!(live.state.to_ascii_lowercase().as_str(), "open" | "opened")
        && live.labels.iter().any(|l| issue["label"] == *l)
        && issue["revision"] == sha256(&serde_json::to_vec(&(&live.title, &live.body))?))
}

fn ref_sha(t: &Task<'_>, branch: &str) -> Result<Option<String>> {
    let reference = format!("refs/heads/{branch}");
    let out = git(
        &t.meta.worktree_dir,
        &[
            "ls-remote",
            "--refs",
            "--",
            t.repo.remote.as_deref().unwrap_or("origin"),
            &reference,
        ],
    )?;
    if out.is_empty() {
        return Ok(None);
    }
    let Some((sha, name)) = out.split_once('\t') else {
        return Err(WorkerError::Invalid(
            "invalid remote branch response".into(),
        ));
    };
    if name != reference {
        return Err(WorkerError::Invalid("ambiguous remote branch".into()));
    }
    Ok(Some(sha.into()))
}

fn matching_draft(repo: &RepoConfig, branch: &str, commit: &str) -> Result<Option<String>> {
    let mut cmd = match repo.host {
        GitHost::Github => {
            let mut c = Command::new("gh");
            c.args([
                "pr",
                "list",
                "--state",
                "all",
                "--head",
                branch,
                "--json",
                "headRefName,baseRefName,headRefOid,isCrossRepository,isDraft,state,url",
            ]);
            c
        }
        GitHost::Gitlab => {
            let mut c = Command::new("glab");
            c.args([
                "mr",
                "list",
                "--all",
                "--source-branch",
                branch,
                "--output",
                "json",
            ]);
            c
        }
    };
    if let Some(project) = &repo.remote_pattern {
        cmd.args(["-R", project]);
    }
    let out = cmd.current_dir(&repo.path).output()?;
    if !out.status.success() {
        return Err(WorkerError::Invalid("cannot reconcile draft state".into()));
    }
    let rows: Vec<Value> = serde_json::from_slice(&out.stdout)?;
    if rows.is_empty() {
        return Ok(None);
    }
    if let [r] = rows.as_slice() {
        let url = match repo.host {
            GitHost::Github
                if r["headRefName"] == branch
                    && r["baseRefName"] == repo.default_branch
                    && r["headRefOid"] == commit
                    && r["isCrossRepository"] == false
                    && r["isDraft"] == true
                    && r["state"] == "OPEN" =>
            {
                r["url"].as_str()
            }
            GitHost::Gitlab
                if r["source_branch"] == branch
                    && r["target_branch"] == repo.default_branch
                    && r["sha"] == commit
                    && r["source_project_id"].as_u64().is_some()
                    && r["source_project_id"] == r["target_project_id"]
                    && r["draft"] == true
                    && r["state"] == "opened" =>
            {
                r["web_url"].as_str()
            }
            _ => None,
        };
        if let Some(url) = url.filter(|s| s.starts_with("https://") || s.starts_with("http://")) {
            return Ok(Some(url.into()));
        }
    }
    Err(WorkerError::Invalid(
        "conflicting or closed draft, manual reconciliation required".into(),
    ))
}

pub(super) async fn inspect(t: &Task<'_>, resume: bool) -> Result<Option<DeliveryIntent>> {
    let path = t.dir.join("delivery.json");
    if let Some(remote) = t.remote {
        let intent = remote.delivery(DeliveryAction::Inspect).await?;
        if intent.is_none() && path.try_exists()? {
            return Err(WorkerError::Invalid(
                "local delivery lacks coordinator receipt".into(),
            ));
        }
        return Ok(intent);
    }
    if resume && path.try_exists()? {
        return Ok(Some(DeliveryIntent {
            proof: serde_json::from_reader(fs::File::open(path)?)?,
            requested: t.dir.join("draft-requested").try_exists()?,
        }));
    }
    Ok(None)
}

pub(super) fn restore(t: &Task<'_>, p: &mut ProofPacket, saved: ProofPacket) -> Result<RunStatus> {
    if saved.run_id != t.lease.run_id
        || saved.repo != t.opts.request.repo
        || saved.blueprint != t.opts.request.blueprint
        || saved.branch.as_ref() != Some(&t.meta.branch)
        || saved.base_sha.as_ref() != Some(&t.meta.base_sha)
    {
        return Ok(RunStatus::Block);
    }
    *p = saved;
    let wt = &t.meta.worktree_dir;
    let Some(commit) = p.commit_sha.as_deref() else {
        return Ok(RunStatus::Block);
    };
    if git(wt, &["rev-parse", "HEAD"])? == t.meta.base_sha {
        if git(wt, &["rev-parse", "--abbrev-ref", "HEAD"])? != t.meta.branch
            || t.tree()? != git(wt, &["rev-parse", "HEAD^{tree}"])?
            || ref_sha(t, &t.meta.branch)?.as_deref() != Some(commit)
        {
            return Err(WorkerError::Invalid(
                "cannot recover sealed branch, reconcile manually".into(),
            ));
        }
        git(
            wt,
            &[
                "fetch",
                "--no-tags",
                "--",
                t.repo.remote.as_deref().unwrap_or("origin"),
                &format!("refs/heads/{}", t.meta.branch),
            ],
        )?;
        if git(wt, &["rev-list", "--parents", "-1", "FETCH_HEAD"])?
            != format!("{commit} {}", t.meta.base_sha)
            || Some(git(wt, &["rev-parse", "FETCH_HEAD^{tree}"])?) != p.verified_tree_sha
        {
            return Ok(RunStatus::FailBranchDrift);
        }
        git(wt, &["merge", "--ff-only", "--no-edit", commit])?;
    }
    Ok(RunStatus::Pass)
}

pub(super) async fn publish(
    t: &Task<'_>,
    p: &mut ProofPacket,
    recovering: bool,
    requested: bool,
) -> Result<RunStatus> {
    let status = t.blocking(|| validate(t, p))?;
    if status != RunStatus::Pass {
        return Ok(status);
    }
    if !recovering {
        if let Some(remote) = t.remote {
            remote
                .delivery(DeliveryAction::Prepare(Box::new(p.clone())))
                .await?;
        }
        atomic_write(&t.dir.join("delivery.json"), &serde_json::to_vec(p)?)?;
    }
    let status = t.blocking(|| push(t, p, recovering, requested))?;
    if status != RunStatus::Pass || p.pr_url.is_some() {
        return Ok(status);
    }
    if requested || t.dir.join("draft-requested").try_exists()? {
        return Err(WorkerError::Invalid(
            "draft request outcome uncertain, reconcile before retry".into(),
        ));
    }
    if let Some(remote) = t.remote {
        let commit = p
            .commit_sha
            .clone()
            .ok_or_else(|| WorkerError::Invalid("missing commit".into()))?;
        remote.delivery(DeliveryAction::Request { commit }).await?;
    }
    t.blocking(|| create(t, p))
}

fn validate(t: &Task<'_>, p: &ProofPacket) -> Result<RunStatus> {
    let m = &t.meta;
    let wt = &m.worktree_dir;
    let run = &t.opts.request;
    let (Some(tree), Some(commit)) = (&p.verified_tree_sha, &p.commit_sha) else {
        return Ok(RunStatus::Block);
    };
    let policy = candidate_policy(wt, &m.base_sha, tree)?;
    let mut plan = VerificationPlan::for_candidate(
        run.run_id,
        run.blueprint,
        &m.base_sha,
        tree,
        policy.digest,
    );
    plan.required.extend(policy.cases);
    for attempt in &p.verification_attempts {
        plan.required.extend(
            attempt
                .plan
                .required
                .iter()
                .filter(|k| k.starts_with("journey/"))
                .cloned(),
        );
    }
    plan.required
        .extend(policy.mutations.iter().map(Mutation::gate));
    let automated = run
        .issue
        .as_ref()
        .is_some_and(|v| v.get("expires_at").is_some());
    if let Some(pinned) = supervised(t)?
        && !pinned.permits_tree(wt, &m.base_sha, tree)?
    {
        return Ok(RunStatus::Block);
    }
    if !run.options.draft_pr
        || !p.publication_blockers(&plan).is_empty()
        || !policy.violations.is_empty()
        || (automated
            && (p.risk_tier == RiskTier::T2
                || policy.suite.is_none()
                || run.options.unsafe_no_sandbox
                || run.options.allow_config_edit))
    {
        return Ok(RunStatus::Block);
    }
    if git(wt, &["rev-parse", "--abbrev-ref", "HEAD"])? != m.branch
        || git(wt, &["rev-parse", "HEAD"])? != *commit
        || git(wt, &["rev-parse", "HEAD^"])? != m.base_sha
        || git(wt, &["rev-parse", "HEAD^{tree}"])? != *tree
        || t.tree()? != *tree
    {
        return Ok(RunStatus::FailTreeMutated);
    }
    if !t.scan(false, true)? {
        return Ok(RunStatus::FailVerify);
    }
    if !issue_eligible(t)? || ref_sha(t, &t.repo.default_branch)?.as_ref() != Some(&m.base_sha) {
        return Ok(RunStatus::Block);
    }
    t.fence()?;
    Ok(RunStatus::Pass)
}

fn push(t: &Task<'_>, p: &mut ProofPacket, recovering: bool, requested: bool) -> Result<RunStatus> {
    let m = &t.meta;
    let wt = &m.worktree_dir;
    let Some(commit) = p.commit_sha.as_ref() else {
        return Ok(RunStatus::Block);
    };
    match ref_sha(t, &m.branch)? {
        Some(remote) if recovering && remote == *commit => (),
        Some(_) => return Ok(RunStatus::FailBranchDrift),
        None if requested => return Ok(RunStatus::FailBranchDrift),
        None => {
            t.fence()?;
            git(
                wt,
                &[
                    "push",
                    &format!("--force-with-lease=refs/heads/{}:", m.branch),
                    "--",
                    t.repo.remote.as_deref().unwrap_or("origin"),
                    &format!("{commit}:refs/heads/{}", m.branch),
                ],
            )?;
        }
    }
    if ref_sha(t, &m.branch)?.as_ref() != Some(commit)
        || ref_sha(t, &t.repo.default_branch)?.as_ref() != Some(&m.base_sha)
        || !issue_eligible(t)?
    {
        return Ok(RunStatus::FailBranchDrift);
    }
    t.fence()?;
    if recovering && let Some(existing) = matching_draft(t.repo, &m.branch, commit)? {
        if !requested {
            return Ok(RunStatus::Block);
        }
        p.pr_url = Some(existing);
        t.event(RunPhase::PrOpened, "reconciled matching draft")?;
        return Ok(RunStatus::Pass);
    }
    Ok(RunStatus::Pass)
}

fn create(t: &Task<'_>, p: &mut ProofPacket) -> Result<RunStatus> {
    let m = &t.meta;
    let wt = &m.worktree_dir;
    let run = &t.opts.request;
    let (Some(tree), Some(commit), Some(attempt)) = (
        &p.verified_tree_sha,
        &p.commit_sha,
        p.verification_attempts.last(),
    ) else {
        return Ok(RunStatus::Block);
    };
    let plan = &attempt.plan;
    let marker = t.dir.join("draft-requested");
    let title = run
        .task
        .lines()
        .next()
        .unwrap_or("Factory change")
        .chars()
        .take(180)
        .collect::<String>();
    let issue = run
        .issue
        .as_ref()
        .and_then(|v| v.as_u64().or_else(|| v["number"].as_u64()))
        .map(|n| format!("Related issue #{n}\n\n"))
        .unwrap_or_default();
    let body = format!(
        "{issue}Factory run `{}` ({:?}, {:?})\n\nBase `{}`\n\nVerified tree `{tree}`\n\nCommit `{commit}`\n\nRegression on base {:?}, after fix {:?}. {} deterministic checks, {} journey cases, {} reviewers. External verification passed.\n\nInspect the Proof Packet with factory proof before merging.",
        run.run_id,
        run.blueprint,
        p.risk_tier,
        m.base_sha,
        p.repro.base_failed,
        p.repro.patched_passed,
        p.verify.steps.len(),
        plan.required
            .iter()
            .filter(|k| k.starts_with("journey/"))
            .count(),
        p.review.results.len()
    );
    t.fence()?;
    fs::File::create_new(marker)?.sync_all()?;
    let mut cmd = match t.repo.host {
        GitHost::Github => {
            let mut c = Command::new("gh");
            c.args([
                "pr",
                "create",
                "--draft",
                "--head",
                &m.branch,
                "--base",
                &t.repo.default_branch,
                "--title",
                &title,
                "--body",
                &body,
            ]);
            c
        }
        GitHost::Gitlab => {
            let mut c = Command::new("glab");
            c.args([
                "mr",
                "create",
                "--draft",
                "--source-branch",
                &m.branch,
                "--target-branch",
                &t.repo.default_branch,
                "--title",
                &title,
                "--description",
                &body,
                "--yes",
            ]);
            c
        }
    };
    if let Some(project) = &t.repo.remote_pattern {
        cmd.args(["-R", project]);
    }
    let out = cmd.current_dir(wt).output()?;
    if !out.status.success() {
        return Err(WorkerError::Invalid("draft request creation failed".into()));
    }
    p.pr_url = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .find(|s| s.starts_with("https://") || s.starts_with("http://"))
        .map(str::to_owned);
    if p.pr_url.is_none() {
        return Err(WorkerError::Invalid("draft request URL missing".into()));
    }
    t.event(RunPhase::PrOpened, "opened draft request")?;
    Ok(RunStatus::Pass)
}
