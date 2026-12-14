use crate::{Local, Result, args::AutomationAction, evaluate};
use factory_core::*;
use factory_verify::{
    SupervisedIssue, candidate_policy, check_recorded_attestation, resolve_commit,
};
use serde_json::json;
use std::{collections::HashSet, fs, io::ErrorKind};

pub fn control(local: &Local, action: AutomationAction) -> Result<()> {
    let path = automation_marker(&local.root);
    match action {
        AutomationAction::Pause => {
            fs::create_dir_all(local.root.join("state"))?;
            match fs::File::create_new(&path) {
                Ok(f) => f.sync_all()?,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e.into()),
            }
        }
        AutomationAction::Resume => match fs::remove_file(path) {
            Ok(()) => (),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        },
        AutomationAction::Status => (),
    }
    println!(
        "{}",
        json!({"paused":automation_paused(&local.root),"root":local.root})
    );
    Ok(())
}

fn audit(local: &Local, repo: &RepoConfig, record: &RunRecord) -> Result<String> {
    let r = &record.request;
    let opts = &r.options;
    let exec = &opts.execution;
    let pinned: SupervisedIssue = serde_json::from_value(r.issue.clone().ok_or("missing issue")?)?;
    if r.blueprint != BlueprintKind::Bugfix
        || opts.unsafe_no_sandbox
        || opts.allow_config_edit
        || !exec.full
        || exec.no_gate
        || exec.skip_holdout
        || exec.no_ui
        || !pinned.eligible(repo, &pinned.issue, record.created_at)
        || evaluate::score(record) != Some(true)
    {
        return Err("ineligible scope or incomplete verification".into());
    }
    let p = record.proof_packet.as_ref().ok_or("missing proof")?;
    let plan = &p
        .verification_attempts
        .last()
        .ok_or("missing attempt")?
        .plan;
    let builder = p.builder_routing.as_ref().ok_or("missing builder")?.cli;
    if record.verified_tree_sha.as_ref() != Some(&plan.tree)
        || p.risk_tier != r.risk_tier
        || r.risk_tier < repo.risk_tier
        || opts.draft_pr != p.pr_url.is_some()
        || p.review.results.iter().any(|x| x.cli == builder)
        || !p
            .review
            .results
            .iter()
            .any(|x| x.role == ReviewRole::Change)
        || (factory_verify::security_sensitive(repo, &pinned.supervision.paths)
            && !p
                .review
                .results
                .iter()
                .any(|x| x.role == ReviewRole::Security))
        || !pinned.permits_tree(&repo.path, &plan.base, &plan.tree)?
    {
        return Err("inconsistent scope, tree, delivery or independent review".into());
    }
    if opts.draft_pr {
        let sha = p.commit_sha.as_deref().ok_or("missing commit")?;
        if resolve_commit(&repo.path, &format!("{sha}^"))? != plan.base
            || factory_verify::commit_tree(&repo.path, sha)? != plan.tree
        {
            return Err("commit mismatch".into());
        }
    }
    let policy = candidate_policy(&repo.path, &plan.base, &plan.tree)?;
    if !policy.violations.is_empty()
        || policy.digest != plan.policy_digest
        || policy.cases.is_empty()
        || !policy.cases.is_subset(&plan.required)
        || policy
            .mutations
            .iter()
            .any(|m| !plan.required.contains(&m.gate()))
    {
        return Err("incomplete policy coverage".into());
    }
    let evidence = local
        .root
        .join("runs")
        .join(format!("{}-{}", r.repo, r.run_id))
        .join("evidence");
    check_recorded_attestation(&evidence, &policy, &plan.tree, &p.holdout.evidence)?;
    Ok(plan.tree.clone())
}

const TARGET: usize = 10;

pub fn report(local: &Local, name: &str) -> Result<()> {
    let repo = local.target(Some(name), None)?.config;
    let db = local.store(false)?;
    let records = db.list_runs(Some(name), None, 1000, 0)?;
    let (count, rows) = consecutive(records.iter().filter_map(|record| {
        let r = &record.request;
        r.issue.as_ref()?.get("supervision")?;
        let result = if !record.status.is_terminal() {
            Err("pending")
        } else if record.status != RunStatus::Pass {
            Err("run did not pass")
        } else {
            audit(local, repo, record).map_err(|e| {
                eprintln!("{}: {e}", r.run_id);
                "incomplete or inconsistent evidence"
            })
        };
        Some((
            json!({"run":r.run_id,"status":record.status,"draft":r.options.draft_pr}),
            result,
        ))
    }));
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"repo":name,"consecutive":count,"target":TARGET,"runs":rows,"paused":automation_paused(&local.root),"publication_authorized":false})
        )?
    );
    Ok(())
}

fn consecutive(
    records: impl Iterator<Item = (serde_json::Value, std::result::Result<String, &'static str>)>,
) -> (usize, Vec<serde_json::Value>) {
    let mut seen = HashSet::new();
    let mut rows = vec![];
    for (mut row, result) in records {
        let failure = result
            .and_then(|tree| {
                if seen.insert(tree) {
                    Ok(())
                } else {
                    Err("repeated tree")
                }
            })
            .err();
        row["blocker"] = json!(failure);
        rows.push(row);
        if failure.is_some() || seen.len() == TARGET {
            break;
        }
    }
    (seen.len(), rows)
}

#[test]
fn qualification_stops_on_failure_replay_or_ten_distinct_successes() {
    let run = |value| (json!({}), value);
    let success = |i: usize| run(Ok(i.to_string()));
    assert_eq!(consecutive((0..11).map(success)).0, 10);
    assert_eq!(consecutive((0..9).map(success)).0, 9);
    for blocker in [run(Err("missing evidence")), success(0)] {
        let (count, rows) = consecutive([success(0), blocker, success(1)].into_iter());
        assert_eq!(count, 1);
        assert_eq!(rows.len(), 2);
        assert!(rows[1]["blocker"].is_string());
    }
}
