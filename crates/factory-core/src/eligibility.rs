use crate::{BlueprintKind, ProofPacket, Uuid};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateOutcome {
    Pass,
    Fail,
    Skipped,
    Unavailable,
    InfrastructureError,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationPlan {
    pub version: u32,
    pub run_id: Uuid,
    pub base: String,
    pub tree: String,
    pub policy_digest: String,
    pub required: BTreeSet<String>,
}

impl VerificationPlan {
    pub fn digest(&self) -> Result<String, serde_json::Error> {
        serde_json::to_vec(self).map(|bytes| crate::sha256(&bytes))
    }
    pub fn for_candidate(
        run_id: Uuid,
        blueprint: BlueprintKind,
        base: &str,
        tree: &str,
        policy_digest: String,
    ) -> Self {
        let mut required = BTreeSet::from([
            "policy".into(),
            "tamper".into(),
            "secrets".into(),
            "stack".into(),
            "review".into(),
            "holdout".into(),
        ]);
        if matches!(blueprint, BlueprintKind::Bugfix | BlueprintKind::Security) {
            required.insert("reproduction".into());
        }
        Self {
            version: 1,
            run_id,
            base: base.into(),
            tree: tree.into(),
            policy_digest,
            required,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationAttempt {
    pub id: Uuid,
    pub plan: VerificationPlan,
    pub digest: String,
    pub results: BTreeMap<String, GateOutcome>,
    pub blockers: Vec<String>,
}

impl VerificationAttempt {
    pub fn new(plan: VerificationPlan) -> Result<Self, serde_json::Error> {
        Ok(Self {
            id: Uuid::new_v4(),
            digest: plan.digest()?,
            plan,
            results: BTreeMap::new(),
            blockers: vec![],
        })
    }
    pub fn record(&mut self, gate: &str, outcome: GateOutcome) {
        if self.results.insert(gate.into(), outcome).is_some() {
            self.results.insert(gate.into(), GateOutcome::Fail);
        }
    }
    pub fn evaluate(&self, expected: &VerificationPlan) -> Vec<String> {
        let mut reasons = vec![];
        if self.plan != *expected
            || expected.version != 1
            || expected.required.is_empty()
            || expected.digest().as_ref().ok() != Some(&self.digest)
        {
            reasons.push("stale or inconsistent plan".into());
        }
        for key in &expected.required {
            let result = self
                .results
                .get(key)
                .copied()
                .unwrap_or(GateOutcome::Unavailable);
            if result != GateOutcome::Pass {
                reasons.push(format!("{key}: {result:?}"));
            }
        }
        reasons
    }
}

impl ProofPacket {
    pub fn publication_blockers(&self, expected: &VerificationPlan) -> Vec<String> {
        let Some(attempt) = self.verification_attempts.last() else {
            return vec!["no verification plan".into()];
        };
        let mut reasons = attempt.evaluate(expected);
        if !self.verify.ok
            || !self.verify.secrets_ok
            || !self.verify.tamper_ok
            || self.verify.steps.is_empty()
            || self.verify.steps.iter().any(|step| !step.ok)
            || self.holdout.status != "PASS"
            || !self.holdout.ok
            || self.holdout.skipped
            || self.holdout.infra_error
            || !self.review.ok
            || self.review.results.is_empty()
            || self.review.results.iter().any(|result| {
                result.error.is_some()
                    || result
                        .review
                        .as_ref()
                        .is_none_or(|r| r.verdict != crate::ReviewVerdict::Pass)
            })
            || (expected.required.contains("reproduction")
                && (self.repro.base_failed != Some(true)
                    || self.repro.patched_passed != Some(true)))
        {
            reasons.push("inconsistent verification summaries".into());
        }
        if self
            .verification_attempts
            .iter()
            .filter(|a| a.id == attempt.id)
            .count()
            != 1
        {
            reasons.push("duplicate verification attempt".into())
        }
        if self.run_id != expected.run_id
            || self.base_sha.as_ref() != Some(&expected.base)
            || self.verified_tree_sha.as_ref() != Some(&expected.tree)
        {
            reasons.push("proof identity mismatch".into());
        }
        reasons
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_complete_current_results_pass() {
        let plan = VerificationPlan::for_candidate(
            Uuid::new_v4(),
            BlueprintKind::Bugfix,
            "base",
            "tree",
            "policy".into(),
        );
        let mut a = VerificationAttempt::new(plan.clone()).unwrap();
        assert_eq!(a.evaluate(&plan).len(), 7);
        for gate in &plan.required {
            a.record(gate, GateOutcome::Pass);
        }
        assert!(a.evaluate(&plan).is_empty());
        for state in [
            GateOutcome::Skipped,
            GateOutcome::Unavailable,
            GateOutcome::Cancelled,
            GateOutcome::Fail,
            GateOutcome::InfrastructureError,
        ] {
            let mut bad = a.clone();
            bad.results.insert("holdout".into(), state);
            assert_eq!(bad.evaluate(&plan).len(), 1);
        }
        let mut changed = plan.clone();
        changed.tree.push('x');
        assert!(!a.evaluate(&changed).is_empty());
        a.record("review", GateOutcome::Pass);
        assert!(!a.evaluate(&plan).is_empty());
    }
}
