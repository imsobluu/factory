use crate::{Local, Result, args::QaArgs};
use factory_core::*;
use factory_verify::*;
use serde_json::json;
use std::time::Duration;

pub fn assess(
    local: &Local,
    repo: &str,
    paths: &[String],
    base: &str,
    issue: Option<(u64, String)>,
) -> Result<()> {
    let cfg = local.target(Some(repo), None)?.config;
    if !valid_scope(paths) || resolve_commit(&cfg.path, base)? != base || default_tip(cfg)? != base
    {
        return Err("assessment requires exact files and the current default commit".into());
    }
    let policy = candidate_policy(&cfg.path, base, base)?;
    let protected = security_sensitive(cfg, paths);
    let route =
        if policy.suite.is_none() || policy.cases.is_empty() || !policy.violations.is_empty() {
            "blocked"
        } else if protected {
            "security_review"
        } else if cfg.risk_tier == RiskTier::T2 {
            "supervised"
        } else {
            "budget_and_label_required"
        };
    let mut plan = json!({"repo":repo,"base":base,"paths":paths,"risk":cfg.risk_tier,"route":route,
        "tags":cfg.required_tags,"signed_cases":policy.cases,"automatic":false});
    if let Some((number, label)) = issue {
        let live = fetch_issue(cfg, number)?;
        if live.number != number
            || !live.state.eq_ignore_ascii_case("open")
            || label.trim().is_empty()
            || !live.labels.contains(&label)
        {
            return Err("issue is not open with the required label".into());
        }
        plan["issue"] = json!(number);
        if cfg.risk_tier == RiskTier::T2
            && route == "security_review"
            && protected_inputs(cfg, base, paths)?
        {
            plan["approval"] = json!(scope_digest(cfg, &live, paths, &label, base)?);
        }
    }
    println!("{}", serde_json::to_string(&plan)?);
    Ok(())
}

fn candidate(local: &Local, event: &IntakeEvent, budget: f64, draft: bool) -> Result<NewRun> {
    let cfg = local
        .config
        .repos
        .get(&event.repo)
        .ok_or("unknown discovery repository")?;
    if !budget.is_finite() || budget <= 0.0 || cfg.risk_tier == RiskTier::T2 {
        return Err("automatic intake requires a positive finite spend cap and T0/T1 risk".into());
    }
    let mut run = NewRun::new(
        &event.repo,
        format!("{}\n{}", event.title, event.detail),
        BlueprintKind::Bugfix,
        cfg.risk_tier,
        local.config.factory.default_builder,
    );
    run.required_tags = cfg.required_tags.clone();
    run.options.budget.max_budget_usd = Some(budget);
    run.options.draft_pr = draft;
    if draft {
        run.required_tags
            .push(factory_core::DELIVERY_CAPABILITY.into());
        run.max_attempts = 2;
        run.options.execution.full = true;
    }
    run.issue = Some(
        json!({"source":event.source,"external_id":event.external_id,"fingerprint":event.fingerprint(),"expires_at":chrono::Utc::now().timestamp()+3600}),
    );
    local.config.route_builder(&mut run, None);
    Ok(run)
}

pub fn dispatch(
    local: &Local,
    repo: &str,
    label: &str,
    approver: &str,
    budget: f64,
    draft: bool,
) -> Result<()> {
    let target = local.target(Some(repo), None)?;
    if automation_paused(&local.root) {
        return Err("automation paused".into());
    }
    if label.trim().is_empty() || approver.trim().is_empty() {
        return Err("an approved label is required".into());
    }
    let store = local.store(false)?;
    let (source, host) = match target.config.host {
        GitHost::Github => (IntakeSourceKind::Github, "github"),
        GitHost::Gitlab => (IntakeSourceKind::Gitlab, "gitlab"),
    };
    for issue in list_issues(target.config, Some(label), 100)? {
        if !matches!(issue.state.to_lowercase().as_str(), "open" | "opened")
            || !issue.labels.iter().any(|s| s == label)
            || issue.body.trim().is_empty()
        {
            continue;
        }
        let Some(approval) = label_approval(target.config, issue.number, label)? else {
            continue;
        };
        if !approval.actor.eq_ignore_ascii_case(approver) {
            continue;
        }
        let event = IntakeEvent {
            repo: repo.into(),
            source,
            external_id: Some(format!("{host}-issue:{}", issue.number)),
            title: issue.title.chars().take(512).collect(),
            detail: issue.body.chars().take(8192).collect(),
            affected_path: None,
        };
        let mut run = candidate(local, &event, budget, draft)?;
        if let Some(snapshot) = run.issue.as_mut() {
            snapshot["number"] = json!(issue.number);
            snapshot["approval"] = json!(approval);
            snapshot["url"] = json!(issue.url);
            snapshot["label"] = json!(label);
            snapshot["revision"] =
                json!(sha256(&serde_json::to_vec(&(&issue.title, &issue.body))?));
        }
        if store.record_intake(&event, Some(&run))?.queued {
            println!("Queued {} for issue #{}", run.run_id, issue.number);
            return Ok(());
        }
    }
    println!("No new eligible issues");
    Ok(())
}

#[derive(serde::Serialize)]
struct Observation {
    id: Uuid,
    evidence: Vec<EvidenceFile>,
    #[serde(skip)]
    symptom: Option<String>,
}

async fn probe(
    local: &Local,
    meta: &WorktreeMeta,
    config: &RepoConfig,
    attempt: Uuid,
    plan: Option<&str>,
) -> Result<Observation> {
    let t = RepoTarget {
        name: &meta.repo_name,
        repo_dir: meta.worktree_dir.clone(),
        config,
    };
    let mut spec = holdout_sandbox_spec(local.sandbox_spec(&t, false)?, &local.config, t.name)?;
    spec.policy.deny_write.push(t.repo_dir.clone());
    let backend = factory_sandbox::default_backend(SandboxMode::Strict)?;
    let script = resolve_discovery_script(&local.config.factory.holdouts_dir, t.name, &t.repo_dir)?;
    let evidence = local
        .root
        .join("runs")
        .join(attempt.to_string())
        .join("evidence");
    let result = run_discovery_holdout(
        &HoldoutRunOptions {
            sandbox: Some((backend.as_ref(), &spec)),
            sandbox_mode: SandboxMode::Strict,
            script: &script,
            repo_name: t.name,
            repo_dir: &t.repo_dir,
            factory_root: &local.root,
            evidence_dir: &evidence,
            port_base: 24000,
            timeout: Duration::from_secs(300),
        },
        plan,
    )
    .await?;
    let symptom = match result.status.as_str() {
        "PASS" => None,
        "FAIL" => Some(
            result
                .symptom_summary
                .filter(|s| {
                    !s.trim().is_empty()
                        && s != "External holdout failed."
                        && s != "Invalid holdout symptom file"
                })
                .ok_or("QA failure lacks a sanitized symptom")?,
        ),
        _ => return Err("QA infrastructure failed or suite skipped".into()),
    };
    Ok(Observation {
        id: attempt,
        evidence: result.evidence,
        symptom,
    })
}

async fn sweep(
    local: &Local,
    repo: &str,
    base: Option<String>,
    id: Uuid,
    plan: Option<&str>,
) -> Result<(String, Vec<Observation>)> {
    let repo_cfg = local.target(Some(repo), None)?.config;
    let mut opts = ExecutionOptions {
        base,
        ..Default::default()
    };
    let mut observations = vec![];
    for attempt in [id, Uuid::new_v4()] {
        let meta = create_worktree_at(
            &local.root.join("worktrees"),
            repo,
            repo_cfg,
            attempt,
            "discovery",
            "qa",
            &opts,
        )?;
        opts.base = Some(meta.base_sha.clone());
        let result = probe(local, &meta, repo_cfg, attempt, plan).await;
        remove_discovery_worktree(&meta)?;
        observations.push(result?);
    }
    Ok((opts.base.ok_or("missing QA base")?, observations))
}

pub async fn qa(local: &Local, args: QaArgs) -> Result<()> {
    let QaArgs {
        plan_json,
        repo,
        base,
        every,
        enqueue,
        draft_pr: draft,
        max_budget_usd: budget,
        json,
    } = args;
    let repo = repo.as_str();
    if enqueue
        && (!budget.is_some_and(|n| n.is_finite() && n > 0.0)
            || local.target(Some(repo), None)?.config.risk_tier == RiskTier::T2)
    {
        return Err("QA enqueue requires a positive finite cap and T0/T1 repository".into());
    }
    if draft && base.is_some() {
        return Err("automatic QA drafts require the current default branch".into());
    }
    let db = local.store(false)?;
    loop {
        let id = Uuid::new_v4();
        if automation_paused(&local.root) {
            return Err("automation paused".into());
        }
        let slot = every.map_or_else(
            || id.to_string(),
            |n| format!("{n}-{}", chrono::Utc::now().timestamp() / i64::from(n)),
        );
        if db.begin_discovery(repo, &slot, id)? {
            match sweep(local, repo, base.clone(), id, plan_json.as_deref()).await {
                Err(e) => {
                    db.finish_discovery(id, "infrastructure", "", "")?;
                    if every.is_none() {
                        return Err(e);
                    }
                    eprintln!("QA {id} infrastructure failure: {e}")
                }
                Ok((sha, observations)) => {
                    let [first, second] = observations.as_slice() else {
                        return Err("QA requires exactly two observations".into());
                    };
                    let symptom = &second.symptom;
                    let status = if first.symptom != *symptom {
                        "flaky"
                    } else if symptom.is_some() {
                        "confirmed"
                    } else {
                        "clean"
                    };
                    let summary = symptom.clone().unwrap_or_default();
                    if status != "confirmed" {
                        db.finish_discovery(id, status, &sha, &summary)?;
                    }
                    if !json {
                        println!("QA {id} {sha} {status}");
                    }
                    let mut intake = None;
                    if status == "confirmed" {
                        let event = IntakeEvent {
                            repo: repo.into(),
                            source: IntakeSourceKind::Generic,
                            external_id: Some(format!("qa:{}", sha256(summary.as_bytes()))),
                            title: "Reproduced QA failure".into(),
                            detail: summary,
                            affected_path: None,
                        };
                        let mut run = if enqueue {
                            Some(candidate(
                                local,
                                &event,
                                budget.ok_or("budget required")?,
                                draft,
                            )?)
                        } else {
                            None
                        };
                        if let Some(r) = &mut run {
                            r.options.execution.base = Some(sha.clone());
                        }
                        let decision = db.confirm_discovery(id, &sha, &event, run.as_ref())?;
                        if !json {
                            println!("{}", serde_json::to_string(&decision)?);
                        }
                        intake = Some(decision);
                    }
                    if json {
                        println!(
                            "{}",
                            json!({"id":id,"repo":repo,"base":sha,"status":status,"attempts":observations,"intake":intake})
                        );
                    }
                }
            }
        } else if json {
            println!("{}", json!({"repo":repo,"status":"busy"}));
        } else {
            println!("QA slot already claimed")
        }
        let Some(interval) = every else { return Ok(()) };
        tokio::time::sleep(Duration::from_secs(interval.into())).await;
    }
}
