use crate::{
    Result, SqliteStore,
    db::{list, name, named},
};
use factory_core::{AgentCli, TranscriptUsageRecord, Uuid};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
mod report;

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
    pub input_usd: f64,
    pub cache_read_usd: f64,
    pub cache_write_usd: f64,
    pub output_usd: f64,
    pub speed_premium_usd: f64,
    pub unpriced_records: u64,
    pub unpriced_tokens: u64,
    pub reasoning_tokens: u64,
    pub t3_records: u64,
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
    pub t3_synced_at: Option<i64>,
    #[serde(skip)]
    pub unlisted_models: std::collections::BTreeSet<String>,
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
        self.usage_report(window, providers, account, environments, None, None)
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
            reported: Option<f64>,
            cache_creation_1h: u64,
            speed: Option<String>,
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
        let cache_creation_1h = record.cache_creation_1h_tokens.min(cache_write);
        let reported = record
            .reported_cost_usd
            .filter(|cost| cost.is_finite() && *cost >= 0.0);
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
                        fast_usd, ultrafast_usd, reported_cost_usd, cache_creation_1h_tokens, speed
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
                        reported: row.get(11)?,
                        cache_creation_1h: row.get(12)?,
                        speed: row.get(13)?,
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
            if prev.reported == reported
                && prev.cache_creation_1h == cache_creation_1h
                && prev.speed == record.speed
            {
                return Ok(false);
            }
            // Metadata-only rescans must not touch execution costs, timestamps or attribution.
            tx.execute(
                "UPDATE transcript_usage
                 SET reported_cost_usd=?2, cache_creation_1h_tokens=?3, speed=?4
                 WHERE turn_id=?1",
                params![&turn_key, reported, cache_creation_1h, &record.speed],
            )?;
            tx.commit()?;
            return Ok(true);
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
                output_tokens, transcript_sha256, created_at,
                reported_cost_usd, cache_creation_1h_tokens, speed
             ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)
             ON CONFLICT(turn_id) DO UPDATE SET
                repo=excluded.repo,
                worker_id=excluded.worker_id,
                cli=excluded.cli,
                model=excluded.model,
                effort=excluded.effort,
                cost_usd=excluded.cost_usd,
                reported_cost_usd=excluded.reported_cost_usd,
                cache_creation_1h_tokens=excluded.cache_creation_1h_tokens,
                speed=excluded.speed,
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
                reported,
                cache_creation_1h,
                &record.speed,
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
