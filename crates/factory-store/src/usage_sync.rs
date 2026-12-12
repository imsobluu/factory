//! The synchronization boundary only exchanges metering fields. Never serialize
//! a turn, provider record, transcript or credentials to a usage client.
use crate::{
    Result, SqliteStore, StoreError,
    db::{list, named},
    usage_profiles::ProfileIndex,
};
use factory_core::{
    AgentCli, sha256,
    usage_pricing::{UsageEvent, antigravity_rate_model},
    valid_provider_instance_id,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

const DAY: i64 = 86_400;
const HISTORY: i64 = 92;
const PAGE: usize = 1000;

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub event_id: String,
    pub timestamp_ms: i64,
    pub session_id: String,
    pub provider: AgentCli,
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_version: Option<String>,
    #[serde(flatten)]
    pub usage: UsageEvent,
}

pub(crate) fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn model_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.trim() == s
        && !s.chars().any(char::is_control)
        && !s.starts_with(['/', '.', '~'])
        && !s.contains('\\')
        && !s.contains("/../")
}

impl Event {
    fn valid(&self, day: i64) -> bool {
        let u = &self.usage;
        digest(&self.event_id)
            && digest(&self.session_id)
            && self.timestamp_ms.div_euclid(DAY * 1000) == day
            && self
                .instance_id
                .as_deref()
                .is_none_or(valid_provider_instance_id)
            && model_id(&u.model)
            && u.rate_model.as_deref().is_none_or(model_id)
            && matches!(u.speed.as_str(), "standard" | "fast" | "ultrafast")
            && u.cache_creation_1h_tokens <= u.cache_creation_tokens
            && u.reasoning_tokens <= u.output_tokens
            && (1..=1_000_000).contains(&u.model_calls)
            && [
                u.uncached_input_tokens,
                u.cached_input_tokens,
                u.cache_creation_tokens,
                u.output_tokens,
            ]
            .iter()
            .all(|&n| n <= 1_000_000_000_000)
            && u.reported_cost_usd
                .is_none_or(|v| v.is_finite() && (0.0..=1e9).contains(&v))
    }
}

#[derive(Serialize)]
pub struct NativeEvent {
    pub origin: &'static str,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Serialize)]
pub struct NativePage {
    pub events: Vec<NativeEvent>,
    pub next: Option<String>,
}

pub(crate) struct Snapshots {
    pub last: Option<i64>,
    pub days: Vec<Snapshot>,
    pub profiles: ProfileIndex,
}

#[derive(Serialize, Deserialize)]
struct Assignment(String, Option<String>, Option<String>);

pub(crate) struct Snapshot {
    pub source: String,
    data: Vec<u8>,
    assignments: Option<Vec<u8>>,
}

impl Snapshot {
    pub fn events(&self) -> Result<Vec<Event>> {
        let mut events: Vec<Event> = serde_json::from_slice(&self.data)?;
        if let Some(data) = &self.assignments {
            let assignments: Vec<Option<Assignment>> = serde_json::from_slice(data)?;
            if assignments.len() != events.len() {
                return Err(StoreError::Invalid("inconsistent usage assignments"));
            }
            for (event, assignment) in events.iter_mut().zip(assignments) {
                if let Some(Assignment(profile_id, instance_id, version)) = assignment {
                    event.profile_id = Some(profile_id);
                    event.instance_id = instance_id;
                    event.session_version = version;
                }
            }
        }
        Ok(events)
    }
}

pub(crate) struct Native {
    pub turn: String,
    pub run: String,
    pub provider: AgentCli,
    pub instance: String,
    pub at: i64,
    pub usage: UsageEvent,
    pub worker: String,
    pub repo: String,
    pub cost: f64,
    pub savings: f64,
    pub fast: f64,
    pub ultrafast: f64,
}

impl SqliteStore {
    pub fn usage_price_data(&self, key: &str) -> Result<Option<(i64, Vec<u8>)>> {
        Ok(self
            .connection()?
            .query_row(
                "SELECT updated_at,data FROM usage_pricing WHERE key=?",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn set_usage_price_data(&self, key: &str, data: &[u8]) -> Result<i64> {
        Ok(self.connection()?.query_row(
            "INSERT INTO usage_pricing(key,data) VALUES(?,?) ON CONFLICT(key)
             DO UPDATE SET data=excluded.data,updated_at=unixepoch() RETURNING updated_at",
            params![key, data],
            |r| r.get(0),
        )?)
    }

    pub fn usage_days(&self, source: &str) -> Result<BTreeMap<i64, String>> {
        if !digest(source) {
            return Err(StoreError::Invalid("invalid usage source"));
        }
        Ok(list(
            &*self.connection()?,
            "SELECT day,digest FROM usage_imports WHERE source=? AND day>=unixepoch()/86400-?",
            params![source, HISTORY],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .into_iter()
        .collect())
    }

    /// A single UTC day is the replacement unit. Validate the entire batch
    /// before taking a write lock, then persist only the typed, allowlisted fields.
    pub fn import_usage_day(&self, source: &str, day: i64, body: &[u8]) -> Result<usize> {
        let today: i64 = self
            .connection()?
            .query_row("SELECT unixepoch()/86400", [], |r| r.get(0))?;
        if !digest(source)
            || !(today - HISTORY..=today).contains(&day)
            || body.len() > 32 * 1024 * 1024
        {
            return Err(StoreError::Invalid("invalid usage source or day"));
        }
        let mut events: Vec<Event> =
            serde_json::from_slice(body).map_err(|_| StoreError::Invalid("invalid usage data"))?;
        let mut ids = HashSet::new();
        let instances = self.list_provider_instances()?;
        let profiles = ProfileIndex::load(&*self.connection()?, Some(source))?;
        if events.is_empty()
            || events.len() > 50_000
            || events.iter().any(|e| {
                !e.valid(day)
                    || !profiles.valid(source, e)
                    || !ids.insert(&e.event_id)
                    || e.instance_id.as_ref().is_some_and(|id| {
                        !instances
                            .iter()
                            .any(|p| &p.id == id && p.provider == e.provider)
                    })
            })
        {
            return Err(StoreError::Invalid("invalid or duplicate usage event"));
        }
        let assignments: Vec<_> = events
            .iter_mut()
            .map(|e| {
                e.profile_id
                    .take()
                    .map(|id| Assignment(id, e.instance_id.take(), e.session_version.take()))
            })
            .collect();
        let metadata = assignments
            .iter()
            .any(Option::is_some)
            .then(|| serde_json::to_vec(&assignments))
            .transpose()?;
        let data = serde_json::to_vec(&events)?;
        let digest = sha256(body);
        self.write(|tx| {
            tx.execute("DELETE FROM usage_imports WHERE day<?", [today - HISTORY])?;
            tx.execute("INSERT INTO usage_imports(source,day,digest,events) VALUES(?,?,?,?)
                ON CONFLICT(source,day) DO UPDATE SET digest=excluded.digest, events=excluded.events,
                updated_at=unixepoch() WHERE digest<>excluded.digest",
                params![source, day, digest, data])?;
            if let Some(metadata) = metadata {
                tx.execute("INSERT INTO usage_attribution(source,day,digest,assignments) VALUES(?,?,?,?)
                     ON CONFLICT(source,day) DO UPDATE SET digest=excluded.digest,
                     assignments=excluded.assignments WHERE digest<>excluded.digest",
                     params![source, day, digest, metadata])?;
            } else {
                tx.execute("DELETE FROM usage_attribution WHERE source=? AND day=?", params![source, day])?;
            }
            Ok(events.len())
        })
    }

    pub(crate) fn usage_snapshots(
        &self,
        start: Option<i64>,
        end: i64,
        include: bool,
    ) -> Result<Snapshots> {
        let db = self.connection()?;
        let last = db.query_row("SELECT max(updated_at) FROM usage_imports", [], |r| {
            r.get(0)
        })?;
        let first = start.map_or(0, |s| s / DAY).max(end / DAY - HISTORY);
        let days = if include {
            list(
                &db,
                "SELECT source,events,assignments FROM usage_imports
                LEFT JOIN usage_attribution USING(source,day,digest)
                WHERE day BETWEEN ? AND ? ORDER BY updated_at DESC,day DESC,source",
                params![first, end / DAY],
                |r| {
                    Ok(Snapshot {
                        source: r.get(0)?,
                        data: r.get(1)?,
                        assignments: r.get(2)?,
                    })
                },
            )?
        } else {
            Vec::new()
        };
        Ok(Snapshots {
            last,
            days,
            profiles: if include {
                ProfileIndex::load(&db, None)?
            } else {
                ProfileIndex::default()
            },
        })
    }

    // Reuse the same managed-turn join for local reports and outbound sync.
    pub(crate) fn native_usage(
        &self,
        start: i64,
        end: i64,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Native>> {
        let query = "SELECT u.turn_id,u.run_id,u.cli,p.id,u.created_at,u.model,u.speed,u.input_tokens,
                u.cached_input_tokens,u.cache_write_tokens,u.cache_creation_1h_tokens,u.output_tokens,
                u.reported_cost_usd,coalesce(a.worker_id,u.worker_id),u.repo,u.cost_usd,
                u.cache_savings_usd,u.fast_usd,u.ultrafast_usd
             FROM transcript_usage u
             JOIN turns a ON a.turn_id=u.turn_id AND a.run_id=u.run_id AND a.cli=u.cli
             JOIN provider_instances p ON a.account_id GLOB 'coord:*'
                AND p.provider=u.cli AND p.id=substr(a.account_id,7)
             WHERE u.created_at BETWEEN ? AND ? AND u.turn_id>?
             ORDER BY u.turn_id LIMIT ?";
        list(
            &*self.connection()?,
            query,
            params![start, end, after.unwrap_or(""), limit],
            |r| {
                let provider = named(r, 2)?;
                let model: String = r.get(5)?;
                let cached: u64 = r.get(8)?;
                let writes: u64 = r.get(9)?;
                let fast: f64 = r.get(17)?;
                let ultrafast: f64 = r.get(18)?;
                let speed = match r.get::<_, Option<String>>(6)?.as_deref() {
                    Some("fast" | "priority") => "fast",
                    Some("ultrafast") => "ultrafast",
                    None if ultrafast > 0.0 => "ultrafast",
                    None if fast > 0.0 => "fast",
                    _ => "standard",
                };
                let usage = UsageEvent {
                    rate_model: (provider == AgentCli::Antigravity)
                        .then(|| antigravity_rate_model(&model)),
                    model,
                    speed: speed.into(),
                    uncached_input_tokens: r
                        .get::<_, u64>(7)?
                        .saturating_sub(cached)
                        .saturating_sub(writes),
                    cached_input_tokens: cached,
                    cache_creation_tokens: writes,
                    cache_creation_1h_tokens: r.get::<_, u64>(10)?.min(writes),
                    output_tokens: r.get(11)?,
                    reported_cost_usd: r.get(12)?,
                    model_calls: 1,
                    ..Default::default()
                };
                Ok(Native {
                    turn: r.get(0)?,
                    run: r.get(1)?,
                    provider,
                    instance: r.get(3)?,
                    at: r.get(4)?,
                    usage,
                    worker: r.get(13)?,
                    repo: r.get(14)?,
                    cost: r.get(15)?,
                    savings: r.get(16)?,
                    fast,
                    ultrafast,
                })
            },
        )
    }

    pub fn native_usage_page(&self, after: Option<&str>) -> Result<NativePage> {
        let now: i64 = self
            .connection()?
            .query_row("SELECT unixepoch()", [], |r| r.get(0))?;
        let mut rows =
            self.native_usage((now / DAY - HISTORY) * DAY, now, after, (PAGE + 1) as i64)?;
        let next = (rows.len() > PAGE).then(|| rows[PAGE - 1].turn.clone());
        rows.truncate(PAGE);
        let events = rows
            .into_iter()
            .map(|row| NativeEvent {
                origin: "factory",
                event: Event {
                    event_id: sha256(format!("factory:turn:{}", row.turn).as_bytes()),
                    session_id: sha256(format!("factory:run:{}", row.run).as_bytes()),
                    timestamp_ms: row.at * 1000,
                    provider: row.provider,
                    instance_id: Some(row.instance),
                    profile_id: None,
                    session_version: None,
                    usage: row.usage,
                },
            })
            .collect();
        Ok(NativePage { events, next })
    }
}
