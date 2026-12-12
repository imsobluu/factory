use crate::{
    Result, SqliteStore,
    db::{list, name, named},
};
use factory_core::{AgentCli, TranscriptUsageRecord, Uuid};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Stored turn target for Coordinator-side transcript rescanning.
#[derive(Debug, Clone)]
pub struct TranscriptTarget {
    pub run_id: Uuid,
    pub repo: String,
    pub worker_id: String,
    pub turn_id: Uuid,
    pub cli: AgentCli,
    pub created_at: i64,
}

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
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_rate_pct: f64,
    pub cache_savings_usd: f64,
    pub fast_usd: f64,
    pub ultrafast_usd: f64,
    pub run_count: u64,
    pub turn_count: u64,
}

#[derive(Debug, Serialize)]
pub struct UsageBucket {
    pub start_at: i64,
    pub cost_by_provider: BTreeMap<String, f64>,
    pub tokens_by_provider: BTreeMap<String, u64>,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Serialize)]
pub struct ModelUsageBucket {
    pub start_at: i64,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Serialize)]
pub struct UsageGroup {
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    /// Only model groups have a series, with one entry per occupied report bucket.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub buckets: Vec<ModelUsageBucket>,
    #[serde(flatten)]
    pub totals: UsageTotals,
}

#[derive(Debug, Default, Serialize)]
pub struct UsageBreakdown {
    pub provider: Vec<UsageGroup>,
    pub account: Vec<UsageGroup>,
    pub model: Vec<UsageGroup>,
    pub repo: Vec<UsageGroup>,
    pub worker: Vec<UsageGroup>,
}

#[derive(Debug, Serialize)]
pub struct UsageAccount {
    pub account_id: String,
    pub provider: String,
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UsageReport {
    pub managed_only: bool,
    pub window: UsageWindow,
    pub start_at: Option<i64>,
    pub end_at: i64,
    pub bucket_seconds: i64,
    pub totals: UsageTotals,
    pub buckets: Vec<UsageBucket>,
    pub breakdowns: UsageBreakdown,
    /// All choices in the window, providers and environments, even with one account selected.
    pub accounts: Vec<UsageAccount>,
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
        let providers = provider
            .as_ref()
            .map_or(AgentCli::ALL.as_slice(), std::slice::from_ref);
        self.get_account_usage(window, providers, None)
    }

    pub fn get_account_usage(
        &self,
        window: UsageWindow,
        providers: &[AgentCli],
        account: Option<&str>,
    ) -> Result<UsageReport> {
        self.get_scoped_usage(window, providers, account, None)
    }

    /// Select managed turns by the worker that recorded each turn.
    pub fn get_scoped_usage(
        &self,
        window: UsageWindow,
        providers: &[AgentCli],
        account: Option<&str>,
        environments: Option<&[String]>,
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
        // Use the original turn for attribution, even after a rescan on a different
        // worker. Only include instances still configured for that turn's provider.
        // Dimension 3 includes both a summary (distinct runs over the entire window)
        // and sparse time buckets. Dimension 7 always enumerates the full account menu.
        let groups = list(
            &db,
            "WITH dimensions(kind, bucketed) AS (
                VALUES (0,0), (1,1), (2,0), (3,0), (3,1), (4,0), (5,0), (6,1), (7,0)
             ),
             environments(id) AS (SELECT value FROM json_each(?6)),
             attributed AS (
                SELECT u.*, coalesce(a.worker_id, u.worker_id) AS recorded_worker,
                    u.cli || ':' || a.account_id AS account_key,
                    coalesce(p.display_name, p.label) AS account_label, p.accent_color
                FROM transcript_usage u
                JOIN turns a ON a.turn_id=u.turn_id AND a.run_id=u.run_id AND a.cli=u.cli
                JOIN provider_instances p ON a.account_id GLOB 'coord:*'
                    AND p.provider=u.cli AND p.id=substr(a.account_id, 7)
                WHERE u.created_at BETWEEN ?1 AND ?2 AND u.cli IN (SELECT value FROM json_each(?4))
                    AND (?6 IS NULL OR coalesce(a.worker_id, u.worker_id) IN environments)
             ),
             grouped AS (
                SELECT kind,
                    CASE kind
                        WHEN 2 THEN t.cli
                        WHEN 3 THEN CASE WHEN lower(trim(t.model)) IN ('', 'unknown') THEN NULL ELSE trim(t.model) END
                        WHEN 4 THEN t.repo
                        WHEN 5 THEN nullif(trim(t.recorded_worker), '')
                        WHEN 7 THEN t.account_key
                    END AS key,
                    CASE WHEN kind IN (3, 6, 7) THEN t.cli END AS provider,
                    CASE WHEN bucketed THEN t.created_at / ?3 * ?3 END AS bucket_at,
                    t.*
                FROM attributed t CROSS JOIN dimensions
                WHERE kind=7 OR ?5 IS NULL OR t.account_key=?5
             )
             SELECT kind, key, provider, sum(cost_usd), sum(cache_savings_usd),
                sum(fast_usd), sum(ultrafast_usd), sum(input_tokens),
                sum(cached_input_tokens), sum(cache_write_tokens), sum(output_tokens),
                count(DISTINCT run_id), count(*), max(CASE WHEN kind=7 THEN account_label END),
                max(CASE WHEN kind=7 THEN accent_color END), bucket_at
             FROM grouped GROUP BY kind, key, provider, bucket_at
             ORDER BY kind, key, provider, bucket_at NULLS FIRST",
            params![
                start_at.unwrap_or(i64::MIN),
                end_at,
                bucket_seconds,
                serde_json::to_string(providers)?,
                account,
                environments.map(serde_json::to_string).transpose()?,
            ],
            |row| {
                let input_tokens: u64 = row.get(7)?;
                let cached_input_tokens: u64 = row.get(8)?;
                let totals = UsageTotals {
                    total_usd: row.get(3)?,
                    cache_savings_usd: row.get(4)?,
                    fast_usd: row.get(5)?,
                    ultrafast_usd: row.get(6)?,
                    input_tokens,
                    cached_input_tokens,
                    cache_write_tokens: row.get(9)?,
                    output_tokens: row.get(10)?,
                    cache_hit_rate_pct: if input_tokens == 0 {
                        0.0
                    } else {
                        100.0 * cached_input_tokens as f64 / input_tokens as f64
                    },
                    run_count: row.get(11)?,
                    turn_count: row.get(12)?,
                };
                let kind: i64 = row.get(0)?;
                Ok((
                    kind,
                    row.get::<_, Option<i64>>(15)?,
                    UsageGroup {
                        name: if kind == 7 { row.get(13)? } else { row.get(1)? },
                        provider: row.get(2)?,
                        account_id: if kind == 7 { row.get(1)? } else { None },
                        accent_color: row.get(14)?,
                        buckets: Vec::new(),
                        totals,
                    },
                ))
            },
        )?;
        let mut report = UsageReport {
            managed_only: true,
            window,
            start_at,
            end_at,
            bucket_seconds,
            totals: UsageTotals::default(),
            buckets: Vec::new(),
            breakdowns: UsageBreakdown::default(),
            accounts: Vec::new(),
        };
        let mut provider_costs = BTreeMap::<i64, BTreeMap<String, f64>>::new();
        let mut provider_tokens = BTreeMap::<i64, BTreeMap<String, u64>>::new();
        for (kind, start_at, group) in groups {
            match (kind, start_at) {
                (0, None) => report.totals = group.totals,
                (1, Some(start_at)) => report.buckets.push(UsageBucket {
                    start_at,
                    cost_by_provider: BTreeMap::new(),
                    tokens_by_provider: BTreeMap::new(),
                    totals: group.totals,
                }),
                (2, None) => report.breakdowns.provider.push(group),
                (3, None) => report.breakdowns.model.push(group),
                (3, Some(start_at)) => {
                    // NULLS FIRST places the model summary immediately before its series.
                    let model = report
                        .breakdowns
                        .model
                        .last_mut()
                        .filter(|m| m.name == group.name && m.provider == group.provider)
                        .ok_or(crate::StoreError::Invalid("missing model usage summary"))?;
                    model.buckets.push(ModelUsageBucket {
                        start_at,
                        totals: group.totals,
                    });
                }
                (4, None) => report.breakdowns.repo.push(group),
                (5, None) => report.breakdowns.worker.push(group),
                (6, Some(start_at)) => {
                    if let Some(provider) = group.provider {
                        let total_tokens = group
                            .totals
                            .input_tokens
                            .saturating_add(group.totals.output_tokens);
                        provider_costs
                            .entry(start_at)
                            .or_default()
                            .insert(provider.clone(), group.totals.total_usd);
                        provider_tokens
                            .entry(start_at)
                            .or_default()
                            .insert(provider, total_tokens);
                    }
                }
                (7, None) => {
                    if let (Some(id), Some(provider)) = (&group.account_id, &group.provider) {
                        report.accounts.push(UsageAccount {
                            account_id: id.clone(),
                            provider: provider.clone(),
                            name: group.name.clone(),
                            accent_color: group.accent_color.clone(),
                        });
                        if account.is_none_or(|selected| selected == id) {
                            report.breakdowns.account.push(group);
                        }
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
                        tokens_by_provider: BTreeMap::new(),
                        totals: UsageTotals::default(),
                    }
                })
                .collect();
        }
        for bucket in &mut report.buckets {
            bucket.cost_by_provider = provider_costs.remove(&bucket.start_at).unwrap_or_default();
            bucket.tokens_by_provider =
                provider_tokens.remove(&bucket.start_at).unwrap_or_default();
        }
        Ok(report)
    }

    /// Look up `(repo, worker_id, cli, created_at)` for a recorded turn belonging to `run_id`.
    pub fn turn_transcript_context(
        &self,
        run_id: Uuid,
        turn_id: Uuid,
    ) -> Result<Option<(String, String, AgentCli, i64)>> {
        let db = self.connection()?;
        Ok(db
            .query_row(
                "SELECT r.repo, COALESCE(t.worker_id, r.assigned_worker_id, ''), t.cli, t.created_at
                 FROM turns t JOIN runs r USING (run_id)
                 WHERE t.run_id=? AND t.turn_id=?",
                params![run_id.to_string(), turn_id.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        named::<AgentCli>(row, 2)?,
                        row.get(3)?,
                    ))
                },
            )
            .optional()?)
    }

    /// Return the cached transcript SHA-256 for `turn_id`, if already scanned.
    pub fn transcript_usage_sha(&self, turn_id: Uuid) -> Result<Option<String>> {
        let db = self.connection()?;
        Ok(db
            .query_row(
                "SELECT transcript_sha256 FROM transcript_usage WHERE turn_id=?",
                [turn_id.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// List all recorded turn targets for Coordinator-side transcript rescanning.
    pub fn list_turn_transcript_targets(&self) -> Result<Vec<TranscriptTarget>> {
        let db = self.connection()?;
        list(
            &db,
            "SELECT t.run_id, r.repo, COALESCE(t.worker_id, r.assigned_worker_id, ''), t.turn_id, t.cli, t.created_at
             FROM turns t JOIN runs r USING (run_id)
             ORDER BY t.created_at DESC",
            [],
            |row| {
                Ok(TranscriptTarget {
                    run_id: named::<Uuid>(row, 0)?,
                    repo: row.get(1)?,
                    worker_id: row.get(2)?,
                    turn_id: named::<Uuid>(row, 3)?,
                    cli: named::<AgentCli>(row, 4)?,
                    created_at: row.get(5)?,
                })
            },
        )
    }

    /// Cache parsed usage from a Coordinator-stored Factory transcript and authoritatively sync
    /// the corresponding `turns` and `runs` rows. Returns `true` if the cache changed.
    pub fn upsert_transcript_usage(&self, record: &TranscriptUsageRecord) -> Result<bool> {
        struct Existing {
            sha: String,
            model: String,
            effort: Option<String>,
            cost: f64,
            savings: f64,
            fast: f64,
            ultrafast: f64,
            inp: u64,
            cached: u64,
            cache_write: u64,
            out: u64,
        }
        let mut db = self.connection()?;
        let tx = db.transaction()?;
        let turn_key = record.turn_id.to_string();
        let run_key = record.run_id.to_string();
        let cached_input = record.cached_input_tokens.min(record.input_tokens);
        let cache_write = record
            .cache_write_tokens
            .min(record.input_tokens.saturating_sub(cached_input));
        let cost_usd = if record.cost_usd.is_finite() && record.cost_usd >= 0.0 {
            record.cost_usd
        } else {
            0.0
        };
        let cache_savings_usd =
            if record.cache_savings_usd.is_finite() && record.cache_savings_usd >= 0.0 {
                record.cache_savings_usd
            } else {
                0.0
            };
        let fast_usd = if record.fast_usd.is_finite() && record.fast_usd >= 0.0 {
            record.fast_usd
        } else {
            0.0
        };
        let ultrafast_usd = if record.ultrafast_usd.is_finite() && record.ultrafast_usd >= 0.0 {
            record.ultrafast_usd
        } else {
            0.0
        };
        let existing = tx
            .query_row(
                "SELECT transcript_sha256, model, effort, cost_usd, cache_savings_usd,
                        input_tokens, cached_input_tokens, cache_write_tokens, output_tokens,
                        fast_usd, ultrafast_usd
                 FROM transcript_usage WHERE turn_id=?",
                [&turn_key],
                |row| {
                    Ok(Existing {
                        sha: row.get(0)?,
                        model: row.get(1)?,
                        effort: row.get(2)?,
                        cost: row.get(3)?,
                        savings: row.get(4)?,
                        inp: row.get(5)?,
                        cached: row.get(6)?,
                        cache_write: row.get(7)?,
                        out: row.get(8)?,
                        fast: row.get(9)?,
                        ultrafast: row.get(10)?,
                    })
                },
            )
            .optional()?;
        if let Some(prev) = existing
            && prev.sha == record.transcript_sha256
            && prev.model == record.model
            && prev.effort == record.effort
            && (prev.cost - cost_usd).abs() < 1e-12
            && (prev.savings - cache_savings_usd).abs() < 1e-12
            && (prev.fast - fast_usd).abs() < 1e-12
            && (prev.ultrafast - ultrafast_usd).abs() < 1e-12
            && prev.inp == record.input_tokens
            && prev.cached == cached_input
            && prev.cache_write == cache_write
            && prev.out == record.output_tokens
        {
            return Ok(false);
        }
        let created_at = match record.created_at {
            Some(ts) => ts,
            None => tx
                .query_row(
                    "SELECT created_at FROM turns WHERE turn_id=?",
                    [&turn_key],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or_else(|| {
                    tx.query_row("SELECT unixepoch()", [], |row| row.get(0))
                        .unwrap_or(0)
                }),
        };
        tx.execute(
            "INSERT INTO transcript_usage(
                turn_id, run_id, repo, worker_id, cli, model, effort,
                cost_usd, cache_savings_usd, fast_usd, ultrafast_usd,
                input_tokens, cached_input_tokens, cache_write_tokens,
                output_tokens, transcript_sha256, created_at
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
             ON CONFLICT(turn_id) DO UPDATE SET
                repo=excluded.repo,
                worker_id=excluded.worker_id,
                cli=excluded.cli,
                model=excluded.model,
                effort=excluded.effort,
                cost_usd=excluded.cost_usd,
                cache_savings_usd=excluded.cache_savings_usd,
                fast_usd=excluded.fast_usd,
                ultrafast_usd=excluded.ultrafast_usd,
                input_tokens=excluded.input_tokens,
                cached_input_tokens=excluded.cached_input_tokens,
                cache_write_tokens=excluded.cache_write_tokens,
                output_tokens=excluded.output_tokens,
                transcript_sha256=excluded.transcript_sha256,
                created_at=excluded.created_at",
            params![
                &turn_key,
                &run_key,
                &record.repo,
                &record.worker_id,
                name(record.cli)?,
                &record.model,
                &record.effort,
                cost_usd,
                cache_savings_usd,
                fast_usd,
                ultrafast_usd,
                record.input_tokens,
                cached_input,
                cache_write,
                record.output_tokens,
                &record.transcript_sha256,
                created_at,
            ],
        )?;
        // Authoritatively sync `turns` and `runs` totals so Proof Packets and live budget checks
        // match the scanned transcript.
        let updated_turn = tx.execute(
            "UPDATE turns
             SET model=?, effort=COALESCE(?, effort), cost_usd=?, input_tokens=?,
                 cached_input_tokens=?, output_tokens=?
             WHERE run_id=? AND turn_id=?",
            params![
                &record.model,
                &record.effort,
                cost_usd,
                record.input_tokens,
                cached_input,
                record.output_tokens,
                &run_key,
                &turn_key,
            ],
        )?;
        if updated_turn > 0 {
            tx.execute(
                "UPDATE runs
                 SET total_cost_usd = COALESCE((SELECT sum(cost_usd) FROM turns WHERE run_id=?1), 0),
                     input_tokens = COALESCE((SELECT sum(input_tokens) FROM turns WHERE run_id=?1), 0),
                     output_tokens = COALESCE((SELECT sum(output_tokens) FROM turns WHERE run_id=?1), 0),
                     cached_input_tokens = COALESCE((SELECT sum(cached_input_tokens) FROM turns WHERE run_id=?1), 0),
                     updated_at = unixepoch()
                 WHERE run_id=?1",
                params![&run_key],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }
}
