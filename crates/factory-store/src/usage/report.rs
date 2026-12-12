//! Price each observation before grouping it. Tier thresholds, cache TTLs and
//! reported costs cannot be reconstructed from daily or per-model sums.
use super::*;
use crate::usage_sync::Native;
use factory_core::usage_pricing::{PricedUsage, RateTable, UsageEvent, UsagePricingSettings};
use std::collections::{BTreeSet, HashSet};

#[derive(Default)]
struct Sum {
    totals: UsageTotals,
    sessions: HashSet<usize>,
}

struct Charge<'a> {
    usage: &'a UsageEvent,
    price: PricedUsage,
    fast: f64,
    ultrafast: f64,
    session: usize,
    imported: bool,
}

impl Charge<'_> {
    fn input(&self) -> u64 {
        let u = self.usage;
        u.uncached_input_tokens + u.cached_input_tokens + u.cache_creation_tokens
    }
    fn tokens(&self) -> u64 {
        self.input() + self.usage.output_tokens
    }
}

impl Sum {
    fn add(&mut self, c: &Charge<'_>) {
        let p = &c.price;
        let t = &mut self.totals;
        let u = c.usage;
        t.total_usd += p.cost_usd;
        t.input_usd += p.input_usd;
        t.output_usd += p.output_usd;
        t.cache_read_usd += p.cache_read_usd;
        t.cache_write_usd += p.cache_write_usd;
        t.cache_savings_usd += p.cache_savings_usd;
        t.speed_premium_usd += p.speed_premium_usd;
        t.fast_usd += c.fast;
        t.ultrafast_usd += c.ultrafast;
        t.input_tokens += c.input();
        t.cached_input_tokens += u.cached_input_tokens;
        t.cache_write_tokens += u.cache_creation_tokens;
        t.output_tokens += u.output_tokens;
        t.reasoning_tokens += u.reasoning_tokens;
        t.turn_count += 1;
        t.t3_records += u64::from(c.imported);
        if p.unpriced {
            t.unpriced_records += 1;
            t.unpriced_tokens += c.tokens();
        }
        self.sessions.insert(c.session);
    }

    fn finish(mut self) -> UsageTotals {
        let t = &mut self.totals;
        t.run_count = self.sessions.len() as u64;
        if t.input_tokens > 0 {
            t.cache_hit_rate_pct = 100.0 * t.cached_input_tokens as f64 / t.input_tokens as f64;
        }
        self.totals
    }
}

#[derive(Default)]
struct Group {
    total: Sum,
    series: BTreeMap<i64, Sum>,
}

impl Group {
    fn finish(self, name: Option<String>, provider: Option<String>) -> UsageGroup {
        UsageGroup {
            name,
            provider,
            account_id: None,
            accent_color: None,
            totals: self.total.finish(),
            buckets: self
                .series
                .into_iter()
                .map(|(start_at, sum)| ModelUsageBucket {
                    start_at,
                    totals: sum.finish(),
                })
                .collect(),
        }
    }
}

#[derive(Default)]
struct Bucket {
    sum: Sum,
    costs: BTreeMap<String, f64>,
    tokens: BTreeMap<String, u64>,
}

#[derive(Default)]
struct Groups {
    sessions: BTreeMap<String, usize>,
    totals: Sum,
    provider: BTreeMap<String, Group>,
    model: BTreeMap<(Option<String>, String), Group>,
    worker: BTreeMap<Option<String>, Group>,
    repo: BTreeMap<Option<String>, Group>,
    accounts: BTreeMap<String, Group>,
    buckets: BTreeMap<i64, Bucket>,
    unlisted: BTreeSet<String>,
}

struct Observation<'a> {
    session: &'a str,
    usage: &'a UsageEvent,
    native: Option<&'a Native>,
    account: &'a UsageAccount,
}

impl Groups {
    fn record(
        &mut self,
        row: Observation<'_>,
        start: i64,
        selected: Option<&str>,
        pricing: Option<(&RateTable, &UsagePricingSettings)>,
    ) {
        let id = &row.account.account_id;
        let account = self.accounts.entry(id.clone()).or_default();
        if selected.is_some_and(|s| s != id) {
            return;
        }
        let usage = row.usage;
        let (price, fast, ultrafast) = if let Some((rates, settings)) = pricing {
            if let Some(key) = settings.refresh_key(usage)
                && !self.unlisted.contains(key)
                && rates.is_unlisted_model(key)
            {
                self.unlisted.insert(key.to_owned());
            }
            let p = rates.price(usage, settings);
            let cost = p.cost_usd;
            match usage.speed.as_str() {
                "fast" => (p, cost, 0.0),
                "ultrafast" => (p, 0.0, cost),
                _ => (p, 0.0, 0.0),
            }
        } else if let Some(n) = row.native {
            (
                PricedUsage {
                    model: usage.model.clone(),
                    cost_usd: n.cost,
                    cache_savings_usd: n.savings,
                    ..Default::default()
                },
                n.fast,
                n.ultrafast,
            )
        } else {
            (
                PricedUsage {
                    model: usage.model.clone(),
                    cost_usd: usage.reported_cost_usd.unwrap_or_default(),
                    unpriced: usage.reported_cost_usd.is_none(),
                    ..Default::default()
                },
                0.0,
                0.0,
            )
        };
        let next = self.sessions.len();
        let session = *self.sessions.entry(row.session.into()).or_insert(next);
        let c = Charge {
            usage,
            price,
            fast,
            ultrafast,
            session,
            imported: row.native.is_none(),
        };
        let name = c.price.model.trim();
        let model =
            (!name.is_empty() && !name.eq_ignore_ascii_case("unknown")).then(|| name.to_owned());
        let provider = &row.account.provider;
        let worker = row.native.map_or("T3 Code", |n| n.worker.trim());
        let repo = row.native.map(|n| n.repo.clone());
        let bucket = self.buckets.entry(start).or_default();
        *bucket.costs.entry(provider.clone()).or_default() += c.price.cost_usd;
        *bucket.tokens.entry(provider.clone()).or_default() += c.tokens();
        let model = self.model.entry((model, provider.clone())).or_default();
        account.total.add(&c);
        self.totals.add(&c);
        bucket.sum.add(&c);
        model.total.add(&c);
        model.series.entry(start).or_default().add(&c);
        self.provider
            .entry(provider.clone())
            .or_default()
            .total
            .add(&c);
        self.repo.entry(repo).or_default().total.add(&c);
        self.worker
            .entry((!worker.is_empty()).then(|| worker.into()))
            .or_default()
            .total
            .add(&c);
    }
}

impl SqliteStore {
    pub fn usage_report(
        &self,
        window: UsageWindow,
        providers: &[AgentCli],
        account: Option<&str>,
        environments: Option<&[String]>,
        day_starts: Option<&[i64]>,
        pricing: Option<(&RateTable, &UsagePricingSettings)>,
    ) -> Result<UsageReport> {
        let end_at: i64 = self
            .connection()?
            .query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let days = match window {
            UsageWindow::Day => Some(1),
            UsageWindow::Week => Some(7),
            UsageWindow::Month => Some(30),
            UsageWindow::Quarter => Some(90),
            UsageWindow::All => None,
        };
        // Nightly requests the viewer's last N calendar days, including today.
        // Browser-provided local midnights preserve DST transitions without
        // requiring the coordinator's time zone to match the operator's.
        let start_at = if let Some(starts) = day_starts {
            if !matches!(
                window,
                UsageWindow::Week | UsageWindow::Month | UsageWindow::Quarter
            ) || Some(starts.len() as i64) != days
                || !starts
                    .last()
                    .is_some_and(|t| (end_at - 27 * 3600..=end_at).contains(t))
                || starts
                    .windows(2)
                    .any(|pair| !(21 * 3600..=27 * 3600).contains(&pair[1].saturating_sub(pair[0])))
            {
                return Err(crate::StoreError::Invalid("invalid usage calendar"));
            }
            starts.first().copied()
        } else {
            days.map(|n| end_at - n * 86_400)
        };
        let bucket_seconds = if matches!(window, UsageWindow::Day) {
            3600
        } else {
            86_400
        };
        let bucket_at = |time: i64| match day_starts {
            Some(starts) => {
                starts[starts
                    .partition_point(|&start| start <= time)
                    .saturating_sub(1)]
            }
            None => time.div_euclid(bucket_seconds) * bucket_seconds,
        };
        let mut choices = BTreeMap::new();
        // Shared Nightly sources have their own identity. A local provider
        // profile can be active without a matching coordinator connection.
        for &cli in providers {
            let provider = name(cli)?;
            let label = match cli {
                AgentCli::Claude => "Claude Code",
                AgentCli::Codex => "Codex",
                AgentCli::Antigravity => "Antigravity",
            };
            choices.entry((cli, None)).or_insert_with(|| UsageAccount {
                account_id: format!("{provider}:t3"),
                provider: provider.clone(),
                name: Some(format!("T3 Code · {label}")),
                accent_color: None,
            });
        }
        for p in self
            .list_provider_instances()?
            .into_iter()
            .filter(|p| providers.contains(&p.provider))
        {
            let provider = name(p.provider)?;
            choices.insert(
                (p.provider, Some(p.id.clone())),
                UsageAccount {
                    account_id: format!("{provider}:coord:{}", p.id),
                    provider,
                    name: Some(p.display_name.unwrap_or(p.label)),
                    accent_color: p.accent_color,
                },
            );
        }
        let mut g = Groups::default();
        let matches = |id: &str| environments.is_none_or(|ids| ids.iter().any(|w| w == id));
        let snapshots =
            self.usage_snapshots(start_at, end_at, matches("@t3") && !choices.is_empty())?;
        let mut seen = HashSet::new();
        let t3_synced_at = snapshots.last;
        for snapshot in snapshots.days {
            for e in snapshot.events()? {
                let at = e.timestamp_ms / 1000;
                if at > end_at || start_at.is_some_and(|t| at < t) {
                    continue;
                }
                let instance = snapshots.profiles.account(&snapshot.source, &e);
                if let Some(choice) = choices.get(&(e.provider, instance))
                    && seen.insert(e.event_id)
                {
                    g.record(
                        Observation {
                            session: &e.session_id,
                            usage: &e.usage,
                            native: None,
                            account: choice,
                        },
                        bucket_at(at),
                        account,
                        pricing,
                    );
                }
            }
        }
        for n in self.native_usage(start_at.unwrap_or(i64::MIN), end_at, None, -1)? {
            if matches(&n.worker)
                && let Some(choice) = choices.get(&(n.provider, Some(n.instance.clone())))
            {
                g.record(
                    Observation {
                        session: &n.run,
                        usage: &n.usage,
                        native: Some(&n),
                        account: choice,
                    },
                    bucket_at(n.at),
                    account,
                    pricing,
                );
            }
        }
        if let Some(starts) = day_starts {
            for &start in starts {
                g.buckets.entry(start).or_default();
            }
        } else if let Some(start) = start_at {
            for i in start.div_euclid(bucket_seconds)..=end_at.div_euclid(bucket_seconds) {
                g.buckets.entry(i * bucket_seconds).or_default();
            }
        }
        let mut accounts = Vec::new();
        let mut selected = Vec::new();
        for a in choices.into_values() {
            if let Some(group) = g.accounts.remove(&a.account_id) {
                if group.total.totals.turn_count > 0 {
                    let mut out = group.finish(a.name.clone(), Some(a.provider.clone()));
                    out.accent_color = a.accent_color.clone();
                    out.account_id = Some(a.account_id.clone());
                    selected.push(out);
                }
                accounts.push(a);
            }
        }
        accounts.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        selected.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        Ok(UsageReport {
            managed_only: true,
            t3_synced_at,
            unlisted_models: g.unlisted,
            window,
            start_at,
            end_at,
            bucket_seconds,
            accounts,
            totals: g.totals.finish(),
            buckets: g
                .buckets
                .into_iter()
                .map(|(start_at, b)| UsageBucket {
                    start_at,
                    totals: b.sum.finish(),
                    cost_by_provider: b.costs,
                    tokens_by_provider: b.tokens,
                })
                .collect(),
            breakdowns: UsageBreakdown {
                account: selected,
                model: g
                    .model
                    .into_iter()
                    .map(|((name, provider), v)| v.finish(name, Some(provider)))
                    .collect(),
                provider: g
                    .provider
                    .into_iter()
                    .map(|(k, v)| v.finish(Some(k), None))
                    .collect(),
                repo: g.repo.into_iter().map(|(k, v)| v.finish(k, None)).collect(),
                worker: g
                    .worker
                    .into_iter()
                    .map(|(k, v)| v.finish(k, None))
                    .collect(),
            },
        })
    }
}
