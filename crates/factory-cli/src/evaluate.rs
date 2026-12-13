use crate::{Local, Result};
use factory_core::*;
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeSet, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Experiment {
    minimum_wins: u32,
    pairs: Vec<Pair>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    baseline: Uuid,
    candidate: Uuid,
    control: bool,
}

fn score(record: &RunRecord) -> Result<bool> {
    let Some(p) = record.proof_packet.as_ref() else {
        return Ok(false);
    };
    let Some(a) = p.verification_attempts.last() else {
        return Ok(false);
    };
    let mut plan = VerificationPlan::for_candidate(
        record.request.run_id,
        record.request.blueprint,
        &a.plan.base,
        &a.plan.tree,
        a.plan.policy_digest.clone(),
    );
    plan.required.extend(a.plan.required.iter().cloned());
    Ok(record.status == RunStatus::Pass
        && p.status == RunStatus::Pass
        && !record.request.options.unsafe_no_sandbox
        && p.publication_blockers(&plan).is_empty())
}

fn verdict(wins: u32, losses: u32, missing: u32, minimum: u32) -> &'static str {
    if losses > 0 {
        "reject"
    } else if missing > 0 || wins < minimum {
        "inconclusive"
    } else {
        "eligible_for_review"
    }
}

pub fn evaluate(local: &Local, file: &Path) -> Result<()> {
    let experiment: Experiment = serde_json::from_reader(std::fs::File::open(file)?)?;
    if experiment.minimum_wins == 0
        || !experiment.pairs.iter().any(|p| p.control)
        || !experiment.pairs.iter().any(|p| !p.control)
    {
        return Err("require a positive win threshold, a target and an unrelated control".into());
    }
    let db = local.store(false)?;
    let mut seen = BTreeSet::new();
    let (mut wins, mut losses, mut missing) = (0, 0, 0);
    let mut results = vec![];
    for pair in experiment.pairs {
        if !seen.insert(pair.baseline) || !seen.insert(pair.candidate) {
            return Err("duplicate experiment run".into());
        }
        let (Some(a), Some(b)) = (db.get_run(pair.baseline)?, db.get_run(pair.candidate)?) else {
            missing += 1;
            continue;
        };
        let left = &a.request;
        let right = &b.request;
        if left.repo != right.repo
            || left.task != right.task
            || left.blueprint != right.blueprint
            || left.risk_tier != right.risk_tier
            || left.issue != right.issue
            || left.builder != right.builder
            || left.options != right.options
            || left.options.draft_pr
            || left.options.unsafe_no_sandbox
            || left.options.allow_config_edit
        {
            return Err("incompatible pair or unsafe evaluation options".into());
        }
        let (Some(old), Some(new)) = (&a.proof_packet, &b.proof_packet) else {
            missing += 1;
            continue;
        };
        if old.base_sha.is_none()
            || old.base_sha != new.base_sha
            || old.builder_routing != new.builder_routing
        {
            return Err("base or routing mismatch".into());
        }
        if !a.status.is_terminal()
            || !b.status.is_terminal()
            || [a.status, b.status].iter().any(|s| {
                matches!(
                    s,
                    RunStatus::InfraError
                        | RunStatus::Interrupted
                        | RunStatus::Error
                        | RunStatus::BudgetExceeded
                )
            })
        {
            missing += 1;
            continue;
        }
        let before = score(&a)?;
        let after = score(&b)?;
        if before && !after {
            losses += 1
        }
        if !before && after && !pair.control {
            wins += 1
        }
        if pair.control && !before {
            missing += 1
        }
        results.push(json!({"baseline":left.run_id,"candidate":right.run_id,"control":pair.control,"pass":[before,after],"cost_usd":[a.usage.cost_usd,b.usage.cost_usd]}));
    }
    let decision = verdict(wins, losses, missing, experiment.minimum_wins);
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"decision":decision,"wins":wins,"regressions":losses,"incomplete":missing,"pairs":results})
        )?
    );
    if decision != "eligible_for_review" {
        return Err("experiment did not qualify for review".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_win_cannot_hide_a_regression_or_dropout() {
        assert_eq!(verdict(3, 1, 0, 2), "reject");
        assert_eq!(verdict(3, 0, 1, 2), "inconclusive");
        assert_eq!(verdict(1, 0, 0, 2), "inconclusive");
        assert_eq!(verdict(2, 0, 0, 2), "eligible_for_review");
    }
}
