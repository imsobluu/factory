use crate::{
    Result, SqliteStore,
    db::{list, name, named},
};
use factory_core::{AgentCli, Uuid};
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

/// Cached usage record extracted from a Coordinator-stored Factory run transcript.
#[derive(Debug, Clone)]
pub struct TranscriptUsageRecord {
    pub turn_id: Uuid,
    pub run_id: Uuid,
    pub repo: String,
    pub worker_id: String,
    pub cli: AgentCli,
    pub model: String,
    pub effort: Option<String>,
    pub cost_usd: f64,
    pub cache_savings_usd: f64,
    pub fast_usd: f64,
    pub ultrafast_usd: f64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub transcript_sha256: String,
    pub created_at: Option<i64>,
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
        // Usage is aggregated exclusively from the cached `transcript_usage` index populated by
        // scanning Coordinator-stored Factory run transcripts.
        let groups = list(
            &db,
            "WITH dimensions(kind) AS (VALUES (0), (1), (2), (3), (4), (5), (6)),
             grouped AS (
                SELECT kind,
                    CASE kind
                        WHEN 1 THEN t.created_at / ?3 * ?3
                        WHEN 2 THEN t.cli
                        WHEN 3 THEN CASE WHEN lower(trim(t.model)) IN ('', 'unknown') THEN NULL ELSE trim(t.model) END
                        WHEN 4 THEN t.repo
                        WHEN 5 THEN nullif(trim(t.worker_id), '')
                        WHEN 6 THEN t.created_at / ?3 * ?3
                    END AS key,
                    CASE WHEN kind IN (3, 6) THEN t.cli END AS provider,
                    t.*
                FROM transcript_usage t CROSS JOIN dimensions
                WHERE t.created_at BETWEEN ?1 AND ?2 AND (?4 IS NULL OR t.cli = ?4)
             )
             SELECT kind, key, provider, sum(cost_usd), sum(cache_savings_usd),
                sum(fast_usd), sum(ultrafast_usd), sum(input_tokens),
                sum(cached_input_tokens), sum(cache_write_tokens), sum(output_tokens),
                count(DISTINCT run_id), count(*)
             FROM grouped GROUP BY kind, key, provider
             ORDER BY kind, key, provider",
            params![
                start_at.unwrap_or(i64::MIN),
                end_at,
                bucket_seconds,
                provider.map(name).transpose()?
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
        let mut provider_tokens = BTreeMap::<i64, BTreeMap<String, u64>>::new();
        for (kind, start_at, group) in groups {
            match kind {
                0 => report.totals = group.totals,
                1 => report.buckets.push(UsageBucket {
                    start_at,
                    cost_by_provider: BTreeMap::new(),
                    tokens_by_provider: BTreeMap::new(),
                    totals: group.totals,
                }),
                2 => report.breakdowns.provider.push(group),
                3 => report.breakdowns.model.push(group),
                4 => report.breakdowns.repo.push(group),
                5 => report.breakdowns.worker.push(group),
                6 => {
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
                        input_tokens, cached_input_tokens, cache_write_tokens, output_tokens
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
