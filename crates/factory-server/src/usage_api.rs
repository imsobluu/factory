//! Historical usage is informational. Neither imported observations nor editable
//! model prices participate in execution metering or quota enforcement.
use crate::{ApiError, AppState};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, header},
};
use factory_core::{
    AgentCli, Uuid,
    usage_pricing::{RateTable, UsagePricingSettings},
};
use factory_store::{
    UsageReport, UsageWindow,
    usage_profiles::{self, Override, Scan},
    usage_sync::NativePage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell, RwLock};

const SOURCE: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const BACKUP: &str = "https://api.github.com/repos/BerriAI/litellm/contents/model_prices_and_context_window.json?ref=main";
const TTL: i64 = 86_400;
const RETRY: i64 = 60;
const MAX_CATALOG: usize = 32 * 1024 * 1024;

#[derive(Default, Clone)]
struct Catalog {
    rates: Arc<RateTable>,
    fetched_at: Option<i64>,
}

impl Catalog {
    fn recent(&self, age: i64) -> bool {
        self.fetched_at
            .is_some_and(|t| (0..age).contains(&(chrono::Utc::now().timestamp() - t)))
    }
    fn info(&self, settings: UsagePricingSettings) -> Pricing {
        Pricing {
            settings,
            fetched_at: self.fetched_at,
            known_models: self.rates.len(),
            source: SOURCE,
            status: if self.rates.is_empty() {
                "unavailable"
            } else if self.recent(TTL) {
                "fresh"
            } else {
                "stale"
            },
        }
    }
}

#[derive(Default)]
pub(crate) struct Cache {
    current: OnceCell<RwLock<Catalog>>,
    last_attempt: Mutex<Option<Instant>>,
    checked: Mutex<BTreeSet<String>>,
}

#[derive(Serialize)]
pub(crate) struct Pricing {
    source: &'static str,
    status: &'static str,
    fetched_at: Option<i64>,
    known_models: usize,
    settings: UsagePricingSettings,
}

#[derive(Serialize)]
pub(crate) struct Report {
    #[serde(flatten)]
    report: UsageReport,
    pricing: Pricing,
}

fn parse_catalog(data: &[u8]) -> Option<RateTable> {
    if data.len() > MAX_CATALOG {
        return None;
    }
    RateTable::from_document(&serde_json::from_slice(data).ok()?)
}

async fn download(
    client: &reqwest::Client,
    url: &str,
    accept: &str,
) -> Option<(Vec<u8>, RateTable)> {
    let mut resp = client
        .get(url)
        .header(header::ACCEPT, accept)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success()
        || resp
            .content_length()
            .is_some_and(|n| n > MAX_CATALOG as u64)
    {
        return None;
    }
    let mut data = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if data.len() + chunk.len() > MAX_CATALOG {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || parse_catalog(&data).map(|rates| (data, rates)))
        .await
        .ok()?
}

async fn fetch() -> Option<(Vec<u8>, RateTable)> {
    if cfg!(test) {
        return None;
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("factory-usage")
        .build()
        .ok()?;
    if let Some(data) = download(&client, SOURCE, "application/json").await {
        return Some(data);
    }
    download(&client, BACKUP, "application/vnd.github.raw+json").await
}

async fn current(s: &AppState) -> Result<&RwLock<Catalog>, ApiError> {
    s.usage_rates
        .current
        .get_or_try_init(|| async {
            let cached = s
                .db(|db| {
                    Ok(db
                        .usage_price_data("catalog")?
                        .and_then(|(ts, data)| {
                            parse_catalog(&data).map(|rates| Catalog {
                                rates: Arc::new(rates),
                                fetched_at: Some(ts),
                            })
                        })
                        .unwrap_or_default())
                })
                .await?;
            Ok(RwLock::new(cached))
        })
        .await
}

async fn reload(s: &AppState, force: bool) -> Result<Catalog, ApiError> {
    let lock = current(s).await?;
    let mut last = s.usage_rates.last_attempt.lock().await;
    let cached = lock.read().await.clone();
    if cached.recent(if force { RETRY } else { TTL })
        || last.is_some_and(|t| t.elapsed().as_secs() < RETRY as u64)
    {
        return Ok(cached);
    }
    let result = fetch().await;
    *last = Some(Instant::now());
    let Some((data, rates)) = result else {
        tracing::warn!("Usage price catalog unavailable; retaining last valid rates");
        return Ok(cached);
    };
    let ts = s
        .db(move |db| db.set_usage_price_data("catalog", &data))
        .await?;
    let new = Catalog {
        rates: Arc::new(rates),
        fetched_at: Some(ts),
    };
    *lock.write().await = new.clone();
    s.emit("usage_rates", json!({"fetched_at":ts}));
    Ok(new)
}

async fn catalog(s: &AppState) -> Result<Catalog, ApiError> {
    let cached = current(s).await?.read().await.clone();
    if cached.rates.is_empty() {
        return reload(s, false).await;
    }
    if !cached.recent(TTL) && s.usage_rates.last_attempt.try_lock().is_ok() {
        let s = s.clone();
        tokio::spawn(async move {
            let _ = reload(&s, false).await;
        });
    }
    Ok(cached)
}

async fn settings(s: &AppState) -> Result<UsagePricingSettings, ApiError> {
    s.db(|db| {
        Ok(db
            .usage_price_data("settings")?
            .map(|(_, b)| serde_json::from_slice(&b))
            .transpose()?
            .unwrap_or_default())
    })
    .await
}

pub(crate) async fn report(
    s: AppState,
    window: UsageWindow,
    providers: Vec<AgentCli>,
    account: Option<String>,
    environments: Option<Vec<String>>,
    day_starts: Option<Vec<i64>>,
) -> Result<Json<Report>, ApiError> {
    let mut cat = catalog(&s).await?;
    let settings = settings(&s).await?;
    let build = |rates: Arc<RateTable>| {
        let providers = providers.clone();
        let account = account.clone();
        let environments = environments.clone();
        let day_starts = day_starts.clone();
        let settings = settings.clone();
        s.db(move |db| {
            db.usage_report(
                window,
                &providers,
                account.as_deref(),
                environments.as_deref(),
                day_starts.as_deref(),
                Some((&rates, &settings)),
            )
        })
    };
    let mut report = build(cat.rates.clone()).await?;
    // Like Nightly, check each missing model once per process after a successful
    // refresh. An offline attempt never permanently suppresses another try.
    if !report.unlisted_models.is_empty() && cat.recent(TTL) && {
        let checked = s.usage_rates.checked.lock().await;
        !report.unlisted_models.is_subset(&checked)
    } {
        let new = reload(&s, true).await?;
        if new.recent(RETRY) {
            s.usage_rates
                .checked
                .lock()
                .await
                .extend(std::mem::take(&mut report.unlisted_models));
        }
        if !Arc::ptr_eq(&cat.rates, &new.rates) {
            report = build(new.rates.clone()).await?;
            cat = new;
        }
    }
    Ok(Json(Report {
        report,
        pricing: cat.info(settings),
    }))
}

pub(crate) async fn refresh(State(s): State<AppState>) -> Result<Json<Pricing>, ApiError> {
    Ok(Json(reload(&s, true).await?.info(settings(&s).await?)))
}

pub(crate) async fn save_settings(
    State(s): State<AppState>,
    Json(settings): Json<UsagePricingSettings>,
) -> Result<Json<Pricing>, ApiError> {
    if !settings.is_valid()
        || settings.usage_price_overrides.len() > 512
        || settings.usage_model_aliases.len() > 512
    {
        return Err(ApiError::bad_request("invalid model prices or aliases"));
    }
    let data =
        serde_json::to_vec(&settings).map_err(|_| ApiError::bad_request("invalid model prices"))?;
    s.db(move |db| db.set_usage_price_data("settings", &data))
        .await?;
    s.emit("usage_rates", json!({}));
    Ok(Json(catalog(&s).await?.info(settings)))
}

#[derive(Deserialize)]
pub(crate) struct SyncQuery {
    source: String,
    day: Option<i64>,
}

pub(crate) async fn manifest(
    State(s): State<AppState>,
    Query(q): Query<SyncQuery>,
) -> Result<Json<Value>, ApiError> {
    s.db(move |db| {
        let days = db.usage_days(&q.source)?;
        let records = db.list_provider_instances()?;
        let instances: Vec<_> = records
            .iter()
            .map(|p| json!({"id":p.id,"provider":p.provider})).collect();
        let keys: Vec<_> = records.iter().filter_map(usage_profiles::identity_key).collect();
        Ok(Json(json!({"version":1,"days":days,"instances":instances,
            "profile_mapping":1,"identity_keys":keys,"profiles":db.usage_profiles(Some(&q.source))?})))
    })
    .await
}

pub(crate) async fn profiles(State(s): State<AppState>) -> Result<Json<Value>, ApiError> {
    let profiles = s.db(|db| db.usage_profiles(None)).await?;
    Ok(Json(json!({"profiles":profiles})))
}

pub(crate) async fn register_profiles(
    State(s): State<AppState>,
    Json(scan): Json<Scan>,
) -> Result<Json<Value>, ApiError> {
    let (profiles, changed) = s.db(move |db| db.register_usage_profiles(scan)).await?;
    if changed {
        s.emit("usage_synced", json!({}));
    }
    Ok(Json(json!({"profiles":profiles})))
}

pub(crate) async fn set_profile(
    State(s): State<AppState>,
    Json(patch): Json<Override>,
) -> Result<Json<Value>, ApiError> {
    let profiles = s.db(move |db| db.set_usage_profile(&patch)).await?;
    s.emit("usage_synced", json!({}));
    Ok(Json(json!({"profiles":profiles})))
}

pub(crate) async fn import_day(
    State(s): State<AppState>,
    Query(q): Query<SyncQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(ApiError::bad_request("expected JSON usage events"));
    }
    let day = q
        .day
        .ok_or_else(|| ApiError::bad_request("usage day required"))?;
    let count = s
        .db(move |db| db.import_usage_day(&q.source, day, &body))
        .await?;
    s.emit("usage_synced", json!({}));
    Ok(Json(json!({"count":count})))
}

#[derive(Deserialize)]
pub(crate) struct Cursor {
    after: Option<Uuid>,
}

pub(crate) async fn native_page(
    State(s): State<AppState>,
    Query(q): Query<Cursor>,
) -> Result<Json<NativePage>, ApiError> {
    Ok(Json(
        s.db(move |db| db.native_usage_page(q.after.map(|v| v.to_string()).as_deref()))
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_downloads_cannot_replace_the_last_good_catalog() {
        for body in [
            b"{}".as_slice(),
            b"not JSON",
            br#"{"broken":{"input_cost_per_token":-1}}"#,
        ] {
            assert!(parse_catalog(body).is_none());
        }
        let catalog = Catalog {
            rates: Arc::new(
                parse_catalog(
                    br#"{"valid":{"input_cost_per_token":0.01,"output_cost_per_token":0.02}}"#,
                )
                .unwrap(),
            ),
            fetched_at: Some(chrono::Utc::now().timestamp() - TTL - 1),
        };
        let info = catalog.info(UsagePricingSettings::default());
        assert_eq!(info.status, "stale");
        assert_eq!(info.known_models, 1);
    }
}
