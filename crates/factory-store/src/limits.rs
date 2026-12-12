use crate::{Result, SqliteStore, db::*};
use factory_core::{
    AccountKind, AccountStatus, AccountTelemetry, AgentCli, ProviderInstanceSummary,
    ProviderPlanLimits, RateLimitSnapshot, RunOptions, Uuid,
};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Serialize)]
pub struct LimitsReport {
    pub sampled_at: i64,
    pub providers: BTreeMap<AgentCli, AccountCounts>,
    pub provider_instances: Vec<ManagedLimits>,
    pub workers: Vec<WorkerAccounts>,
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

#[derive(Debug, Default, Serialize)]
pub struct AccountCounts {
    active: u32,
    standby: u32,
    cooldown: u32,
}

#[derive(Debug, Serialize)]
pub struct WorkerAccounts {
    worker_id: String,
    label: String,
    accounts: Vec<AccountTelemetry>,
    plan_limits: Vec<ProviderPlanLimits>,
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
    pub fn get_limits(&self, stale_sec: u32) -> Result<LimitsReport> {
        let instances = self.list_provider_instances()?;
        let db = self.connection()?;
        let sampled_at: i64 = db.query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let mut workers = list(
            &db,
            "SELECT worker_id, label,
                    CASE WHEN ?1 - accounts_sampled_at < ?2 THEN accounts_json ELSE NULL END,
                    coalesce(max(0, ?1 - accounts_sampled_at), 0),
                    CASE WHEN ?1 - plan_limits_sampled_at < ?2 THEN plan_limits_json ELSE NULL END
             FROM workers
             WHERE ?1 - last_heartbeat_at < ?2
               AND (?1 - accounts_sampled_at < ?2 OR ?1 - plan_limits_sampled_at < ?2)
             ORDER BY worker_id",
            rusqlite::params![sampled_at, stale_sec],
            |r| {
                let mut accounts: Vec<AccountTelemetry> = r
                    .get::<_, Option<String>>(2)?
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            2,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .unwrap_or_default();
                let age = r.get::<_, u32>(3)?;
                for account in &mut accounts {
                    account.cooldown_remaining_sec =
                        account.cooldown_remaining_sec.saturating_sub(age);
                    if account.status == AccountStatus::Cooldown
                        && account.cooldown_remaining_sec == 0
                    {
                        account.status = AccountStatus::Standby;
                    }
                }
                let plan_limits: Vec<ProviderPlanLimits> = r
                    .get::<_, Option<String>>(4)?
                    .map(|s| serde_json::from_str(&s))
                    .transpose()
                    .map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            4,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                    .unwrap_or_default();
                Ok(WorkerAccounts {
                    worker_id: r.get(0)?,
                    label: r.get(1)?,
                    accounts,
                    plan_limits,
                })
            },
        )?;
        // A managed login may run on many workers. Show only its newest observation
        // under the configured instance, never as a separate worker login.
        let mut observed = BTreeMap::new();
        for worker in &mut workers {
            worker.plan_limits.retain(|plan| {
                let Some(id) = &plan.instance_id else {
                    return true;
                };
                if (-30..=600).contains(&sampled_at.saturating_sub(plan.checked_at))
                    && !plan.windows.is_empty()
                    && plan.error.is_none()
                {
                    let key = (plan.provider, id.clone());
                    if observed
                        .get(&key)
                        .is_none_or(|old: &ProviderPlanLimits| old.checked_at < plan.checked_at)
                    {
                        observed.insert(key, plan.clone());
                    }
                }
                false
            });
        }
        let provider_instances = instances
            .into_iter()
            .map(|rec| {
                let plan_limits = observed
                    .remove(&(rec.provider, rec.id.clone()))
                    .filter(|_| rec.auth_kind == AccountKind::OAuth);
                ManagedLimits {
                    instance: rec.summary(sampled_at),
                    plan_limits,
                    rate_limits: None,
                }
            })
            .collect();
        let mut providers: BTreeMap<_, AccountCounts> = AgentCli::ALL
            .into_iter()
            .map(|cli| (cli, AccountCounts::default()))
            .collect();
        for account in workers.iter().flat_map(|worker| &worker.accounts) {
            let counts = providers.entry(account.provider).or_default();
            match account.status {
                AccountStatus::Active => counts.active += 1,
                AccountStatus::Standby => counts.standby += 1,
                AccountStatus::Cooldown => counts.cooldown += 1,
            }
        }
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
            sampled_at,
            providers,
            provider_instances,
            workers,
            active_runs,
            burn,
        })
    }
}
