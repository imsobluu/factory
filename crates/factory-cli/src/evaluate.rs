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

fn measured(attempt: Option<&VerificationAttempt>, expected: &VerificationPlan) -> Option<bool> {
    let attempt = attempt?;
    if attempt.plan != *expected
        || attempt.digest != expected.digest().ok()?
        || expected.version != 1
        || attempt
            .results
            .values()
            .any(|outcome| !matches!(outcome, GateOutcome::Pass | GateOutcome::Fail))
    {
        return None;
    }
    if expected
        .required
        .iter()
        .any(|gate| attempt.results.get(gate) == Some(&GateOutcome::Fail))
    {
        return Some(false);
    }
    attempt.evaluate(expected).is_empty().then_some(true)
}

pub(crate) fn score(record: &RunRecord) -> Option<bool> {
    let p = record.proof_packet.as_ref()?;
    let a = p.verification_attempts.last()?;
    if p.status != record.status
        || p.run_id != record.request.run_id
        || p.repo != record.request.repo
        || p.blueprint != record.request.blueprint
        || p.base_sha.as_ref() != Some(&a.plan.base)
        || p.builder_routing.is_none()
        || p.holdout.infra_error
    {
        return None;
    }
    let mut plan = VerificationPlan::for_candidate(
        record.request.run_id,
        record.request.blueprint,
        &a.plan.base,
        &a.plan.tree,
        a.plan.policy_digest.clone(),
    );
    plan.required.extend(a.plan.required.iter().cloned());
    match (measured(Some(a), &plan)?, record.status) {
        (true, RunStatus::Pass) if p.publication_blockers(&plan).is_empty() => Some(true),
        (false, RunStatus::Block | RunStatus::FailVerify | RunStatus::FailRepro) => Some(false),
        _ => None,
    }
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
    let mut targets = BTreeSet::new();
    let mut controls = BTreeSet::new();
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
        let task = left
            .task
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if pair.control {
            controls.insert(task);
        } else {
            targets.insert(task);
        }
        if !controls.is_disjoint(&targets) {
            return Err("control task also used as a target".into());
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
        let (Some(before), Some(after)) = (score(&a), score(&b)) else {
            missing += 1;
            results.push(json!({"baseline":left.run_id,"candidate":right.run_id,"control":pair.control,"incomplete":true,"cost_usd":[a.usage.cost_usd,b.usage.cost_usd]}));
            continue;
        };
        if old
            .verification_attempts
            .last()
            .map(|v| &v.plan.policy_digest)
            != new
                .verification_attempts
                .last()
                .map(|v| &v.plan.policy_digest)
        {
            return Err("verification policy mismatch".into());
        }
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
    fn absent_or_invalid_attempts_are_not_measured_failures() {
        let plan = VerificationPlan::for_candidate(
            Uuid::new_v4(),
            BlueprintKind::Feature,
            "base",
            "tree",
            "policy".into(),
        );
        let mut attempt = VerificationAttempt::new(plan.clone()).unwrap();
        assert_eq!(measured(None, &plan), None);
        assert_eq!(measured(Some(&attempt), &plan), None);
        attempt.record("stack", GateOutcome::Fail);
        assert_eq!(measured(Some(&attempt), &plan), Some(false));
        attempt.record("review", GateOutcome::Unavailable);
        assert_eq!(measured(Some(&attempt), &plan), None);
        attempt.results = plan
            .required
            .iter()
            .map(|gate| (gate.clone(), GateOutcome::Pass))
            .collect();
        assert_eq!(measured(Some(&attempt), &plan), Some(true));
        attempt.digest.clear();
        assert_eq!(measured(Some(&attempt), &plan), None);
    }

    #[test]
    fn a_win_cannot_hide_a_regression_or_dropout() {
        assert_eq!(verdict(3, 1, 0, 2), "reject");
        assert_eq!(verdict(3, 0, 1, 2), "inconclusive");
        assert_eq!(verdict(1, 0, 0, 2), "inconclusive");
        assert_eq!(verdict(2, 0, 0, 2), "eligible_for_review");
    }
}
