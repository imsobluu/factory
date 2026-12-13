use crate::{Local, Result, args::Run, client::Api, format};
use factory_core::*;
use factory_worker::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

impl Run {
    fn execution(&self) -> ExecutionOptions {
        ExecutionOptions {
            base: self.base.clone(),
            branch: self.branch.clone(),
            reviewer_cli: self.review.reviewer_cli,
            model: self.model.clone(),
            effort: self.effort.clone(),
            max_repairs: self.max_repairs,
            max_review_fixes: self.max_review_fixes,
            timeout_sec: self.review.timeout,
            skip_holdout: self.review.skip_holdout,
            no_gate: self.no_gate,
            no_commit: self.no_commit,
            no_hydrate: self.no_hydrate,
            no_proxy: self.no_proxy,
            compact_findings: self.compact_findings.clone(),
            full: self.review.full,
            ui: self.review.ui,
            no_ui: self.review.no_ui,
        }
    }
    fn local_request(&self, local: &Local) -> Result<NewRun> {
        let target = local.target(Some(&self.repo), None)?;
        let cfg = &local.config.factory;
        let builder = self.builder.unwrap_or(cfg.default_builder);
        let mut execution = self.execution();
        cfg.sandbox_mode.for_run(self.unsafe_no_sandbox)?;
        if self
            .max_budget_usd
            .is_some_and(|n| !n.is_finite() || n < 0.)
        {
            return Err("budget must be finite and non-negative".into());
        }
        let mut blueprint = self.blueprint.unwrap_or(cfg.default_blueprint);
        let issue = if let (Some(number), Some(label)) = (self.issue, &self.issue_label) {
            if self.blueprint.is_some_and(|b| b != BlueprintKind::Bugfix) {
                return Err("supervised issues require the bugfix blueprint".into());
            }
            blueprint = BlueprintKind::Bugfix;
            execution.full = true;
            let now = chrono::Utc::now().timestamp();
            let approval = if let Some(digest) = &self.approve_scope {
                if self.base.is_some()
                    || self.allow_config_edit
                    || self.unsafe_no_sandbox
                    || self.review.no_ui
                    || self.review.skip_holdout
                    || self.no_gate
                    || self.no_commit
                {
                    return Err("approved runs require the default tip and all gates".into());
                }
                let base = factory_verify::default_tip(target.config)?;
                let policy = factory_verify::candidate_policy(&target.config.path, &base, &base)?;
                if !factory_verify::protected_inputs(target.config, &base, &self.issue_path)?
                    || policy.suite.is_none()
                    || policy.cases.is_empty()
                    || !policy.violations.is_empty()
                {
                    return Err("scope approval requires an existing protected Rust source, a new regression and signed coverage".into());
                }
                execution.base = Some(base.clone());
                Some(factory_verify::ScopeApproval {
                    base,
                    digest: digest.clone(),
                })
            } else {
                None
            };
            let pinned = factory_verify::SupervisedIssue {
                issue: factory_verify::fetch_issue(target.config, number)?,
                supervision: factory_verify::IssueScope {
                    label: label.clone(),
                    paths: self.issue_path.clone(),
                    deadline: now + 3600,
                    approval,
                },
            };
            if pinned.issue.number != number || !pinned.eligible(target.config, &pinned.issue, now)
            {
                return Err(
                    "expected an open labeled GitHub issue and permitted paths or matching T2 scope approval".into(),
                );
            }
            Some(serde_json::to_value(pinned)?)
        } else {
            self.issue.map(|n| json!(n))
        };
        let task = self
            .task
            .clone()
            .or_else(|| self.issue.map(|n| format!("Resolve issue #{n}")));
        let task = task
            .filter(|s| !s.trim().is_empty())
            .ok_or("task or issue is required")?;
        let mut run = NewRun::new(
            target.name,
            task,
            blueprint,
            self.risk_tier
                .unwrap_or(target.config.risk_tier)
                .max(target.config.risk_tier),
            builder,
        );
        run.required_tags = target.config.required_tags.clone();
        run.options = RunOptions {
            draft_pr: self.draft_pr,
            allow_config_edit: self.allow_config_edit,
            unsafe_no_sandbox: self.unsafe_no_sandbox,
            budget: BudgetPolicy {
                max_budget_usd: self.max_budget_usd,
            },
            execution,
            builder_route: None,
        };
        local.config.route_builder(&mut run, self.builder);
        run.options.execution.validate(
            self.draft_pr,
            run.builder,
            local.config.review.cross_model_diversity,
        )?;
        run.issue = issue;
        Ok(run)
    }
}
pub fn outcome(o: RunTaskOutcome) -> Result<()> {
    format::proof(&o.proof, true);
    println!("Packet {}", o.run_dir.join("proof-packet.json").display());
    if !matches!(o.proof.status, RunStatus::Pass | RunStatus::NoChanges) {
        return Err(format!(
            "run ended {:?}; see {}",
            o.proof.status,
            o.run_dir.join("report.md").display()
        )
        .into());
    }
    Ok(())
}
pub async fn dispatch(run: Run, local: Option<&Local>, api: Option<&Api>) -> Result<()> {
    if let Some(api @ Api::Remote { url, .. }) = api {
        if run.issue_label.is_some() {
            return Err("supervised issue runs require embedded execution".into());
        }
        if run.unsafe_no_sandbox || run.allow_config_edit {
            return Err("sandbox and protected-config overrides are local-only".into());
        }
        if run.max_budget_usd.is_some_and(|n| !n.is_finite() || n < 0.) {
            return Err("budget must be finite and non-negative".into());
        }
        let body = json!({"repo":run.repo,"task":run.task,"issue":run.issue,"blueprint":run.blueprint,"risk_tier":run.risk_tier,"builder":run.builder,"draft_pr":run.draft_pr,"max_budget_usd":run.max_budget_usd,"execution":run.execution()});
        let reply = api
            .call(
                if run.dry_run { "runs/plan" } else { "runs" },
                &[],
                Some(body),
            )
            .await?;
        if run.dry_run {
            println!("Dry run\n{}", serde_json::to_string_pretty(&reply)?);
        } else {
            let id: Uuid = serde_json::from_value(reply["run_id"].clone())?;
            println!("Queued {id}\n{url}#run={id}");
        }
    } else {
        let local = local.ok_or("local configuration required")?;
        let request = run.local_request(local)?;
        if run.dry_run {
            println!("Dry run\n{}", serde_json::to_string_pretty(&request)?);
            return Ok(());
        }
        let store = local.store(false)?;
        let (opts, _providers) = local.task_options(&store, request, None).await?;
        if let Some(digest) = &run.approve_scope {
            claim_scope(&local.root, digest, opts.request.run_id)?;
        }
        outcome(run_factory_task(opts, store.as_ref()).await?)?;
    }
    Ok(())
}
pub async fn fleet(
    local: &Local,
    path: &Path,
    concurrency: Option<u32>,
    draft_pr: bool,
    dry: bool,
) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        repo: String,
        task: Option<String>,
        issue: Option<u64>,
        blueprint: Option<BlueprintKind>,
        risk_tier: Option<RiskTier>,
        builder: Option<AgentCli>,
    }
    let entries: Vec<Entry> = serde_json::from_reader(std::fs::File::open(path)?)?;
    let mut tasks = Vec::new();
    for e in entries {
        let run = Run {
            repo: e.repo,
            task: e.task,
            issue: e.issue,
            blueprint: e.blueprint,
            risk_tier: e.risk_tier,
            builder: e.builder,
            draft_pr,
            dry_run: dry,
            ..Default::default()
        }
        .local_request(local)?;
        if dry {
            println!("Dry run {}", serde_json::to_string(&run)?);
        }
        tasks.push(FleetTaskSpec { request: run });
    }
    let Some(first) = tasks.first() else {
        return Ok(());
    };
    if dry {
        return Ok(());
    }
    let store = local.store(false)?;
    let (template, _providers) = local
        .task_options(&store, first.request.clone(), concurrency)
        .await?;
    let results = run_factory_fleet(template, tasks, store).await?;
    let mut failed = 0;
    for result in results {
        if let Err(e) = result.map_err(Into::into).and_then(outcome) {
            eprintln!("{e}");
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!("{failed} fleet jobs failed").into());
    }
    Ok(())
}
pub fn hunt(
    repo: String,
    kind: BlueprintKind,
    task: Option<String>,
    draft_pr: bool,
    dry_run: bool,
) -> Run {
    let goal = match kind {
        BlueprintKind::Security => {
            "Inspect protective checks in this repository and harden one concrete weakness using an inert regression fixture."
        }
        BlueprintKind::Bugfix => {
            "Identify and fix a concrete correctness defect with a deterministic regression test."
        }
        _ => "Identify repository drift and apply the smallest verifiable cleanup.",
    };
    Run {
        repo,
        task: Some(task.unwrap_or_else(|| goal.into())),
        blueprint: Some(kind),
        draft_pr,
        dry_run,
        ..Default::default()
    }
}
pub fn compact(
    repo: String,
    findings: &Value,
    min: u64,
    draft_pr: bool,
    dry_run: bool,
) -> Result<Option<Run>> {
    let mut items: Vec<RecurringFinding> = serde_json::from_value(findings["recurring"].clone())?;
    items.retain(|f| f.occurrences >= min);
    if items.is_empty() {
        println!("No recurring BLOCK findings meet the threshold.");
        return Ok(None);
    }
    let task = "Promote the selected recurring BLOCK findings into deterministic repository checks with tests.".to_owned();
    Ok(Some(Run {
        repo,
        task: Some(task),
        blueprint: Some(BlueprintKind::Compact),
        compact_findings: items,
        draft_pr,
        dry_run,
        ..Default::default()
    }))
}

pub fn clean(
    local: &Local,
    repo: Option<&str>,
    all: bool,
    force: bool,
    delete_branch: bool,
) -> Result<()> {
    let db = local.store(false)?;
    let worker = local.store(true)?;
    for wt in factory_verify::list_worktrees(&local.root.join("worktrees"), repo)? {
        let id = wt.run_id;
        let cfg = local
            .config
            .repos
            .get(&wt.repo_name)
            .ok_or("worktree belongs to an unregistered repo")?;
        if cfg.path.canonicalize()? != wt.repo_dir {
            return Err("worktree repository path mismatch".into());
        }
        db.with_idle_worktree(id, |a| -> Result<()> {
            worker.with_idle_worktree(id, |b| -> Result<()> {
                let eligible = b.or(a).is_some_and(|r| {
                    r.request.repo == wt.repo_name
                        && (all || matches!(r.status, RunStatus::Pass | RunStatus::NoChanges))
                });
                if eligible && (!wt.dirty || force) {
                    factory_verify::remove_worktree(&wt.meta, force, delete_branch)?;
                    println!("Removed {}", wt.worktree_dir.display());
                }
                Ok(())
            })?;
            Ok(())
        })?;
    }
    Ok(())
}

fn claim_scope(root: &Path, digest: &str, id: Uuid) -> Result<()> {
    use std::io::Write;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid approval digest".into());
    }
    let dir = root.join("state/supervision");
    std::fs::create_dir_all(&dir)?;
    let mut file = std::fs::File::create_new(dir.join(digest)).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => std::io::Error::new(
            e.kind(),
            "scope already claimed. Inspect the original run before resuming",
        ),
        _ => e,
    })?;
    writeln!(file, "{id}")?;
    file.sync_all()?;
    Ok(())
}

#[test]
fn a_scope_can_only_launch_once_per_controller() {
    let tmp = tempfile::tempdir().unwrap();
    let digest = "a".repeat(64);
    let id = Uuid::new_v4();
    claim_scope(tmp.path(), &digest, id).unwrap();
    assert!(claim_scope(tmp.path(), &digest, Uuid::new_v4()).is_err());
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("state/supervision").join(&digest))
            .unwrap()
            .trim(),
        id.to_string()
    );
}
