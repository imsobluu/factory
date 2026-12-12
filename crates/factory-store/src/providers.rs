//! Metadata storage for Coordinator-managed provider instances (zero secrets in SQLite).
use crate::{Result, SqliteStore, StoreError, db::*};
use factory_core::{
    AccountKind, AgentCli, ProviderInstancePatch, ProviderInstanceRecord, ProviderModelCatalog,
    ProviderModelInfo, valid_provider_instance_id,
};
use rusqlite::{OptionalExtension, Row, params};
use std::collections::{BTreeMap, HashMap};

const PROVIDER_INSTANCE_COLUMNS: &str = "id, provider, label, auth_kind, account_fingerprint,
    display_identity, priority, enabled, expires_at, cooldown_until, last_error,
    last_refreshed_at, created_at, updated_at, display_name, accent_color";

fn read_provider_instance(r: &Row) -> rusqlite::Result<ProviderInstanceRecord> {
    Ok(ProviderInstanceRecord {
        id: r.get(0)?,
        provider: named(r, 1)?,
        label: r.get(2)?,
        auth_kind: named(r, 3)?,
        account_fingerprint: r.get(4)?,
        display_identity: r.get(5)?,
        priority: r.get(6)?,
        enabled: r.get(7)?,
        expires_at: r.get(8)?,
        cooldown_until: r.get(9)?,
        last_error: r.get(10)?,
        last_refreshed_at: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        display_name: r.get(14)?,
        accent_color: r.get(15)?,
    })
}

pub(crate) fn instances(db: &rusqlite::Connection) -> Result<Vec<ProviderInstanceRecord>> {
    list(
        db,
        &format!(
            "SELECT {PROVIDER_INSTANCE_COLUMNS} FROM provider_instances
                  ORDER BY provider ASC, priority ASC, created_at ASC, id ASC"
        ),
        [],
        read_provider_instance,
    )
}

impl SqliteStore {
    pub fn list_provider_instances(&self) -> Result<Vec<ProviderInstanceRecord>> {
        instances(&*self.connection()?)
    }

    pub fn get_provider_instance(&self, id: &str) -> Result<Option<ProviderInstanceRecord>> {
        Ok(self
            .connection()?
            .query_row(
                &format!(
                    "SELECT {PROVIDER_INSTANCE_COLUMNS}
                    FROM provider_instances
                    WHERE id = ?1"
                ),
                [id],
                read_provider_instance,
            )
            .optional()?)
    }

    pub fn upsert_provider_instance(&self, rec: &ProviderInstanceRecord) -> Result<()> {
        if !valid_provider_instance_id(&rec.id) || rec.label.trim().is_empty() {
            return Err(StoreError::Invalid("invalid provider instance metadata"));
        }
        let provider = name(rec.provider)?;
        let auth_kind = name(rec.auth_kind)?;
        self.write(|db| {
            db.execute(
                "INSERT INTO provider_instances(
                    id, provider, label, auth_kind, account_fingerprint, display_identity,
                    priority, enabled, expires_at, cooldown_until, last_error, last_refreshed_at,
                    created_at, updated_at, display_name, accent_color
                )
                VALUES(
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11, ?12,
                    CASE WHEN ?13 > 0 THEN ?13 ELSE unixepoch() END,
                    CASE WHEN ?14 > 0 THEN ?14 ELSE unixepoch() END,
                    ?15, ?16
                )
                ON CONFLICT(id) DO UPDATE SET
                    provider = excluded.provider,
                    label = excluded.label,
                    display_name = excluded.display_name,
                    accent_color = excluded.accent_color,
                    auth_kind = excluded.auth_kind,
                    account_fingerprint = excluded.account_fingerprint,
                    display_identity = excluded.display_identity,
                    priority = excluded.priority,
                    enabled = excluded.enabled,
                    expires_at = excluded.expires_at,
                    cooldown_until = excluded.cooldown_until,
                    last_error = excluded.last_error,
                    last_refreshed_at = excluded.last_refreshed_at,
                    updated_at = excluded.updated_at",
                params![
                    rec.id,
                    provider,
                    rec.label,
                    auth_kind,
                    rec.account_fingerprint,
                    rec.display_identity,
                    rec.priority,
                    rec.enabled,
                    rec.expires_at,
                    rec.cooldown_until,
                    rec.last_error,
                    rec.last_refreshed_at,
                    rec.created_at,
                    rec.updated_at,
                    rec.display_name,
                    rec.accent_color,
                ],
            )?;
            Ok(())
        })
    }

    pub fn update_provider_instance(
        &self,
        id: &str,
        patch: &ProviderInstancePatch,
    ) -> Result<Option<ProviderInstanceRecord>> {
        if let Some(label) = &patch.label
            && label.trim().is_empty()
        {
            return Err(StoreError::Invalid(
                "provider instance label cannot be empty",
            ));
        }
        self.write(|db| {
            Ok(db
                .query_row(
                    &format!(
                        "UPDATE provider_instances
                        SET label = coalesce(?1, label),
                            priority = coalesce(?2, priority),
                            enabled = coalesce(?3, enabled),
                            display_name = nullif(coalesce(?4, display_name), ''),
                            accent_color = nullif(coalesce(?5, accent_color), ''),
                            updated_at = unixepoch()
                        WHERE id = ?6
                        RETURNING {PROVIDER_INSTANCE_COLUMNS}"
                    ),
                    params![
                        patch.label,
                        patch.priority,
                        patch.enabled,
                        patch.display_name,
                        patch.accent_color,
                        id
                    ],
                    read_provider_instance,
                )
                .optional()?)
        })
    }

    pub fn delete_provider_instance(&self, id: &str) -> Result<bool> {
        self.write(|db| {
            let changed = db.execute("DELETE FROM provider_instances WHERE id = ?1", [id])?;
            Ok(changed > 0)
        })
    }

    /// A credential rotation must not replace account settings, recreate a deleted
    /// instance, or unblock a worker that is waiting for a quota reset.
    pub fn record_oauth_renewal(
        &self,
        id: &str,
        expires_at: Option<i64>,
        refreshed_at: i64,
        fingerprint: Option<&str>,
        display_identity: Option<&str>,
    ) -> Result<bool> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE provider_instances SET
                    expires_at = ?2, last_refreshed_at = ?3, updated_at = ?3,
                    account_fingerprint = coalesce(account_fingerprint, ?4),
                    display_identity = coalesce(?5, display_identity),
                    last_error = CASE WHEN cooldown_until > ?3 THEN last_error END,
                    cooldown_until = CASE WHEN cooldown_until > ?3 THEN cooldown_until END
                 WHERE id = ?1 AND auth_kind = ?6",
                params![
                    id,
                    expires_at,
                    refreshed_at,
                    fingerprint,
                    display_identity,
                    name(AccountKind::OAuth)?
                ],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn record_provider_cooldown(
        &self,
        id: &str,
        until_epoch: i64,
        last_error: Option<&str>,
    ) -> Result<bool> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE provider_instances
                SET cooldown_until = ?1,
                    last_error = ?2,
                    updated_at = unixepoch()
                WHERE id = ?3",
                params![until_epoch, last_error, id],
            )?;
            Ok(changed > 0)
        })
    }

    /// A quota hit or health change while the provider processed a debit must win.
    pub fn clear_provider_cooldown(&self, before: &ProviderInstanceRecord) -> Result<bool> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE provider_instances
                 SET cooldown_until = NULL, last_error = NULL, updated_at = unixepoch()
                 WHERE id = ?1 AND cooldown_until = ?2 AND last_error IS ?3",
                params![before.id, before.cooldown_until, before.last_error],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn record_provider_health(
        &self,
        id: &str,
        last_error: Option<&str>,
        refreshed_at: i64,
        clear_cooldown: bool,
    ) -> Result<bool> {
        self.write(|db| {
            let changed = db.execute(
                "UPDATE provider_instances
                SET last_error = ?1,
                    last_refreshed_at = ?2,
                    cooldown_until = CASE WHEN ?3 != 0 THEN NULL ELSE cooldown_until END,
                    updated_at = unixepoch()
                WHERE id = ?4",
                params![last_error, refreshed_at, clear_cooldown, id],
            )?;
            Ok(changed > 0)
        })
    }

    pub fn select_provider_instance(
        &self,
        provider: AgentCli,
        tried_ids: &[String],
        now_epoch: i64,
    ) -> Result<Option<ProviderInstanceRecord>> {
        let provider_name = name(provider)?;
        let oauth_name = name(AccountKind::OAuth)?;
        let candidates = list(
            &*self.connection()?,
            &format!(
                "SELECT {PROVIDER_INSTANCE_COLUMNS}
                FROM provider_instances
                WHERE provider = ?1
                  AND enabled = 1
                  AND (cooldown_until IS NULL OR cooldown_until <= ?2)
                  AND (auth_kind <> ?3 OR expires_at IS NULL OR expires_at > ?2)
                ORDER BY priority ASC, created_at ASC, id ASC"
            ),
            params![provider_name, now_epoch, oauth_name],
            read_provider_instance,
        )?;
        Ok(candidates
            .into_iter()
            .find(|rec| !tried_ids.iter().any(|tried| tried == &rec.id)))
    }

    pub fn has_active_lease_for_run(&self, run_id: &str, worker_id: &str) -> Result<bool> {
        Ok(self.connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM leases
                WHERE run_id = ?1 AND worker_id = ?2 AND expires_at > unixepoch())",
            params![run_id, worker_id],
            |r| r.get(0),
        )?)
    }

    pub fn record_worker_model_catalog(
        &self,
        worker_id: &str,
        catalogs: &[ProviderModelCatalog],
    ) -> Result<()> {
        if catalogs.is_empty()
            || catalogs.len() > 8
            || !catalogs.iter().all(ProviderModelCatalog::is_valid)
        {
            return Ok(());
        }
        let encoded = serde_json::to_string(catalogs)?;
        if self.connection()?.execute(
            "UPDATE workers
            SET model_catalog_json=?1, model_catalog_sampled_at=unixepoch()
            WHERE worker_id=?2",
            params![encoded, worker_id],
        )? == 0
        {
            return Err(StoreError::UnknownWorker);
        }
        Ok(())
    }

    pub fn aggregated_provider_models(
        &self,
        stale_after_sec: i64,
    ) -> Result<Vec<ProviderModelCatalog>> {
        if stale_after_sec <= 0 {
            return Ok(Vec::new());
        }
        let rows: Vec<Vec<ProviderModelCatalog>> = list(
            &*self.connection()?,
            "SELECT model_catalog_json
            FROM workers
            WHERE model_catalog_json IS NOT NULL
              AND model_catalog_sampled_at IS NOT NULL
              AND unixepoch() - model_catalog_sampled_at < ?1
            ORDER BY model_catalog_sampled_at DESC, worker_id ASC",
            [stale_after_sec],
            |r| json(r, 0),
        )?;
        let mut by_provider: BTreeMap<AgentCli, ProviderAggregate> = BTreeMap::new();
        for catalogs in rows {
            for catalog in catalogs {
                if !catalog.is_valid() {
                    continue;
                }
                let agg =
                    by_provider
                        .entry(catalog.provider)
                        .or_insert_with(|| ProviderAggregate {
                            updated_at: catalog.updated_at,
                            models: Vec::new(),
                            index_by_id: HashMap::new(),
                        });
                agg.updated_at = agg.updated_at.max(catalog.updated_at);
                for model in catalog.models {
                    agg.merge_model(model, catalog.updated_at);
                }
            }
        }
        Ok(by_provider
            .into_iter()
            .map(|(provider, agg)| ProviderModelCatalog {
                provider,
                models: agg.models.into_iter().map(|m| m.info).collect(),
                updated_at: agg.updated_at,
            })
            .collect())
    }
}

struct ProviderAggregate {
    updated_at: i64,
    models: Vec<MergedModel>,
    index_by_id: HashMap<String, usize>,
}

struct MergedModel {
    info: ProviderModelInfo,
    display_name_updated_at: Option<i64>,
    default_effort_updated_at: Option<i64>,
}

impl ProviderAggregate {
    fn merge_model(&mut self, incoming: ProviderModelInfo, sample_updated_at: i64) {
        if let Some(&idx) = self.index_by_id.get(&incoming.id) {
            if let Some(entry) = self.models.get_mut(idx) {
                if has_non_empty(&incoming.display_name)
                    && entry
                        .display_name_updated_at
                        .is_none_or(|prev| sample_updated_at > prev)
                {
                    entry.info.display_name = incoming.display_name;
                    entry.display_name_updated_at = Some(sample_updated_at);
                }
                merge_efforts(
                    &mut entry.info.supported_efforts,
                    incoming.supported_efforts,
                );
                entry.info.is_default |= incoming.is_default;
                if has_non_empty(&incoming.default_effort)
                    && entry
                        .default_effort_updated_at
                        .is_none_or(|prev| sample_updated_at > prev)
                {
                    entry.info.default_effort = incoming.default_effort;
                    entry.default_effort_updated_at = Some(sample_updated_at);
                }
            }
        } else {
            let mut supported_efforts = Vec::new();
            merge_efforts(&mut supported_efforts, incoming.supported_efforts);
            let display_name_updated_at =
                has_non_empty(&incoming.display_name).then_some(sample_updated_at);
            let default_effort_updated_at =
                has_non_empty(&incoming.default_effort).then_some(sample_updated_at);
            let id = incoming.id.clone();
            let idx = self.models.len();
            self.models.push(MergedModel {
                info: ProviderModelInfo {
                    id: incoming.id,
                    display_name: incoming.display_name,
                    is_default: incoming.is_default,
                    supported_efforts,
                    default_effort: incoming.default_effort,
                },
                display_name_updated_at,
                default_effort_updated_at,
            });
            self.index_by_id.insert(id, idx);
        }
    }
}

fn has_non_empty(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|s| !s.trim().is_empty())
}

fn merge_efforts(target: &mut Vec<String>, incoming: Vec<String>) {
    for effort in incoming {
        if !target.iter().any(|existing| existing == &effort) {
            target.push(effort);
        }
    }
}
