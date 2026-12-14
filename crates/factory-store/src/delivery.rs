use super::*;

pub(super) fn check_candidate(run: &NewRun, p: &ProofPacket) -> Result<()> {
    let Some(a) = p.verification_attempts.last() else {
        return Err(StoreError::Invalid("draft lacks verification attempt"));
    };
    let mut expected = VerificationPlan::for_candidate(
        run.run_id,
        run.blueprint,
        &a.plan.base,
        &a.plan.tree,
        a.plan.policy_digest.clone(),
    );
    expected.required.extend(a.plan.required.iter().cloned());
    if p.repo != run.repo
        || p.blueprint != run.blueprint
        || p.risk_tier < run.risk_tier
        || p.commit_sha.as_ref().is_none_or(String::is_empty)
        || p.branch.as_ref().is_none_or(String::is_empty)
        || !p.publication_blockers(&expected).is_empty()
    {
        return Err(StoreError::Invalid("incomplete draft evidence"));
    }
    Ok(())
}

pub(super) fn read(db: &Connection, id: Uuid) -> Result<Option<DeliveryIntent>> {
    let row: Option<(String, bool)> = db
        .query_row(
            "SELECT proof_json,requested FROM delivery_intents WHERE run_id=?",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(json, requested)| {
        Ok(DeliveryIntent {
            proof: serde_json::from_str(&json)?,
            requested,
        })
    })
    .transpose()
}

impl SqliteStore {
    pub fn delivery(
        &self,
        lease: &Lease,
        action: DeliveryAction,
    ) -> Result<Option<DeliveryIntent>> {
        self.write(|db| advance(db, lease, action))
    }
}

fn advance(
    db: &Connection,
    lease: &Lease,
    action: DeliveryAction,
) -> Result<Option<DeliveryIntent>> {
    require_lease(db, lease)?;
    let id = lease.run_id;
    let run = get_run(db, id)?
        .ok_or(StoreError::Invalid("missing run"))?
        .request;
    if !run.options.draft_pr || run.options.unsafe_no_sandbox {
        return Err(StoreError::Invalid("draft delivery not authorized"));
    }
    if let Some(expiry) = run.issue.as_ref().and_then(|issue| issue.get("expires_at")) {
        let now: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        if expiry.as_i64().is_none_or(|end| end <= now)
            || run.risk_tier == RiskTier::T2
            || run.options.allow_config_edit
        {
            return Err(StoreError::Invalid("ineligible automatic delivery"));
        }
    }
    match action {
        DeliveryAction::Inspect => (),
        DeliveryAction::Prepare(p) => {
            check_candidate(&run, &p)?;
            if p.pr_url.is_some() || read(db, id)?.is_some() {
                return Err(StoreError::Invalid("delivery already prepared"));
            }
            db.execute(
                "INSERT INTO delivery_intents(run_id,proof_json) VALUES(?,?)",
                params![id.to_string(), serde_json::to_string(&p)?],
            )?;
        }
        DeliveryAction::Request { commit } => {
            let changed = db.execute(
                "UPDATE delivery_intents SET requested=1
                 WHERE run_id=? AND requested=0 AND json_extract(proof_json,'$.commit_sha')=?",
                params![id.to_string(), commit],
            )?;
            if changed != 1 {
                return Err(StoreError::Invalid(
                    "missing, changed or already requested delivery",
                ));
            }
        }
    }
    read(db, id)
}
