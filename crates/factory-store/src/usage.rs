use crate::{
    Result, SqliteStore,
    db::{list, name},
};
use factory_core::AgentCli;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, Copy, Deserialize, Serialize)]
pub enum UsageWindow {
    #[serde(rename = "24h")]
    Day,
    #[serde(rename = "7d")]
    Week,
    #[default]
    #[serde(rename = "30d")]
    Month,
    #[serde(rename = "90d")]
    Quarter,
    #[serde(rename = "all")]
    All,
}

#[derive(Debug, Default, Serialize)]
pub struct UsageTotals {
    pub total_usd: f64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_rate_pct: f64,
    pub run_count: u64,
    pub turn_count: u64,
}

#[derive(Debug, Serialize)]
pub struct UsageBucket {
    pub start_at: i64,
    pub cost_by_provider: BTreeMap<String, f64>,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Serialize)]
pub struct UsageGroup {
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Default, Serialize)]
pub struct UsageBreakdown {
    pub provider: Vec<UsageGroup>,
    pub model: Vec<UsageGroup>,
    pub repo: Vec<UsageGroup>,
    pub worker: Vec<UsageGroup>,
}

#[derive(Debug, Serialize)]
pub struct UsageReport {
    pub window: UsageWindow,
    pub start_at: Option<i64>,
    pub end_at: i64,
    pub bucket_seconds: i64,
    pub totals: UsageTotals,
    pub buckets: Vec<UsageBucket>,
    pub breakdowns: UsageBreakdown,
}

impl SqliteStore {
    pub fn get_usage(&self, window: UsageWindow) -> Result<UsageReport> {
        self.get_filtered_usage(window, None)
    }

    pub fn get_filtered_usage(
        &self,
        window: UsageWindow,
        provider: Option<AgentCli>,
    ) -> Result<UsageReport> {
        let db = self.connection()?;
        let end_at: i64 = db.query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        let days = match window {
            UsageWindow::Day => Some(1),
            UsageWindow::Week => Some(7),
            UsageWindow::Month => Some(30),
            UsageWindow::Quarter => Some(90),
            UsageWindow::All => None,
        };
        let start_at = days.map(|days| end_at - days * 86_400);
        let bucket_seconds = if matches!(window, UsageWindow::Day) {
            3600
        } else {
            86_400
        };
        // The time filter uses turn timestamps so long-running and reassigned runs are counted
        // where their work happened. Model rows retain the CLI to distinguish shared names.
        let groups = list(
            &db,
            "WITH dimensions(kind) AS (VALUES (0), (1), (2), (3), (4), (5), (6)),
             grouped AS (
                SELECT kind,
                    CASE kind
                        WHEN 1 THEN t.created_at / ?3 * ?3
                        WHEN 2 THEN t.cli
                        WHEN 3 THEN nullif(trim(t.model), '')
                        WHEN 4 THEN r.repo
                        WHEN 5 THEN t.worker_id
                        WHEN 6 THEN t.created_at / ?3 * ?3
                    END AS key,
                    CASE WHEN kind IN (3, 6) THEN t.cli END AS provider,
                    t.*
                FROM turns t JOIN runs r USING (run_id) CROSS JOIN dimensions
                WHERE t.created_at BETWEEN ?1 AND ?2 AND (?4 IS NULL OR t.cli = ?4)
             )
             SELECT kind, key, provider, sum(cost_usd), sum(input_tokens),
                sum(cached_input_tokens), sum(output_tokens), count(DISTINCT run_id), count(*)
             FROM grouped GROUP BY kind, key, provider
             ORDER BY kind, key, provider",
            params![
                start_at.unwrap_or(i64::MIN),
                end_at,
                bucket_seconds,
                provider.map(name).transpose()?
            ],
            |row| {
                let input_tokens: u64 = row.get(4)?;
                let cached_input_tokens: u64 = row.get(5)?;
                let totals = UsageTotals {
                    total_usd: row.get(3)?,
                    input_tokens,
                    cached_input_tokens,
                    output_tokens: row.get(6)?,
                    cache_hit_rate_pct: if input_tokens == 0 {
                        0.0
                    } else {
                        100.0 * cached_input_tokens as f64 / input_tokens as f64
                    },
                    run_count: row.get(7)?,
                    turn_count: row.get(8)?,
                };
                let kind: i64 = row.get(0)?;
                Ok((
                    kind,
                    if matches!(kind, 1 | 6) {
                        row.get(1)?
                    } else {
                        0
                    },
                    UsageGroup {
                        name: if matches!(kind, 1 | 6) {
                            None
                        } else {
                            row.get(1)?
                        },
                        provider: row.get(2)?,
                        totals,
                    },
                ))
            },
        )?;
        let mut report = UsageReport {
            window,
            start_at,
            end_at,
            bucket_seconds,
            totals: UsageTotals::default(),
            buckets: Vec::new(),
            breakdowns: UsageBreakdown::default(),
        };
        let mut provider_costs = BTreeMap::<i64, BTreeMap<String, f64>>::new();
        for (kind, start_at, group) in groups {
            match kind {
                0 => report.totals = group.totals,
                1 => report.buckets.push(UsageBucket {
                    start_at,
                    cost_by_provider: BTreeMap::new(),
                    totals: group.totals,
                }),
                2 => report.breakdowns.provider.push(group),
                3 => report.breakdowns.model.push(group),
                4 => report.breakdowns.repo.push(group),
                5 => report.breakdowns.worker.push(group),
                6 => {
                    if let Some(provider) = group.provider {
                        provider_costs
                            .entry(start_at)
                            .or_default()
                            .insert(provider, group.totals.total_usd);
                    }
                }
                _ => return Err(crate::StoreError::Invalid("unknown usage breakdown")),
            }
        }
        if let Some(start) = start_at {
            let mut populated = std::mem::take(&mut report.buckets).into_iter().peekable();
            report.buckets = (start.div_euclid(bucket_seconds)..=end_at.div_euclid(bucket_seconds))
                .map(|bucket| {
                    let start_at = bucket * bucket_seconds;
                    if populated.peek().is_some_and(|b| b.start_at == start_at)
                        && let Some(bucket) = populated.next()
                    {
                        return bucket;
                    }
                    UsageBucket {
                        start_at,
                        cost_by_provider: BTreeMap::new(),
                        totals: UsageTotals::default(),
                    }
                })
                .collect();
        }
        for bucket in &mut report.buckets {
            bucket.cost_by_provider = provider_costs.remove(&bucket.start_at).unwrap_or_default();
        }
        Ok(report)
    }
}
