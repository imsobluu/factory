use crate::{Result, SqliteStore, db::*};
use factory_core::{
    ProviderInstanceSummary, ProviderPlanLimits, RateLimitSnapshot, RunOptions, Uuid,
};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct LimitsReport {
    pub managed_only: bool,
    pub sampled_at: i64,
    pub provider_instances: Vec<ManagedLimits>,
    pub active_runs: Vec<ActiveBudget>,
    pub burn: Burn,
}

#[derive(Debug, Serialize)]
pub struct ManagedLimits {
    #[serde(flatten)]
    pub instance: ProviderInstanceSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_limits: Option<ProviderPlanLimits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limits: Option<RateLimitSnapshot>,
}

#[derive(Debug, Serialize)]
pub struct ActiveBudget {
    run_id: Uuid,
    repo: String,
    worker_id: String,
    spent_usd: f64,
    cap_usd: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct Burn {
    cost_24h_usd: f64,
    cost_7d_usd: f64,
}

impl SqliteStore {
    pub fn get_limits(&self) -> Result<LimitsReport> {
        let instances = self.list_provider_instances()?;
        let db = self.connection()?;
        let sampled_at: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let provider_instances = instances
            .into_iter()
            .map(|rec| ManagedLimits {
                instance: rec.summary(sampled_at),
                plan_limits: None,
                rate_limits: None,
            })
            .collect();
        let active_runs = list(
            &db,
            "SELECT r.run_id, r.repo, l.worker_id, r.total_cost_usd, r.options_json
             FROM runs r JOIN leases l USING (run_id)
             WHERE r.status='running' AND l.expires_at > ? ORDER BY r.created_at DESC, r.rowid DESC",
            [sampled_at],
            |r| {
                Ok(ActiveBudget {
                    run_id: from_name(r.get(0)?, 0)?,
                    repo: r.get(1)?,
                    worker_id: r.get(2)?,
                    spent_usd: r.get(3)?,
                    cap_usd: json::<RunOptions>(r, 4)?.budget.max_budget_usd,
                })
            },
        )?;
        let burn = db.query_row(
            "SELECT coalesce(sum(cost_usd) FILTER (WHERE created_at >= ?1 - 86400), 0),
                    coalesce(sum(cost_usd), 0)
             FROM turns WHERE created_at BETWEEN ?1 - 604800 AND ?1",
            [sampled_at],
            |r| {
                Ok(Burn {
                    cost_24h_usd: r.get(0)?,
                    cost_7d_usd: r.get(1)?,
                })
            },
        )?;
        Ok(LimitsReport {
            managed_only: true,
            sampled_at,
            provider_instances,
            active_runs,
            burn,
        })
    }
}
