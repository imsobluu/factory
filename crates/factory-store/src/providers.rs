//! Metadata storage for Coordinator-managed provider instances (zero secrets in SQLite).
use crate::{Result, SqliteStore, StoreError, db::*};
use factory_core::{AccountKind, AgentCli, ProviderInstanceRecord, valid_provider_instance_id};
use rusqlite::{OptionalExtension, Row, params};

const PROVIDER_INSTANCE_COLUMNS: &str = "id, provider, label, auth_kind, account_fingerprint,
    display_identity, priority, enabled, expires_at, cooldown_until, last_error,
    last_refreshed_at, created_at, updated_at";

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
    })
}

impl SqliteStore {
    pub fn list_provider_instances(&self) -> Result<Vec<ProviderInstanceRecord>> {
        list(
            &*self.connection()?,
            &format!(
                "SELECT {PROVIDER_INSTANCE_COLUMNS}
                FROM provider_instances
                ORDER BY provider ASC, priority ASC, created_at ASC, id ASC"
            ),
            [],
            read_provider_instance,
        )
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
                    created_at, updated_at
                )
                VALUES(
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11, ?12,
                    CASE WHEN ?13 > 0 THEN ?13 ELSE unixepoch() END,
                    CASE WHEN ?14 > 0 THEN ?14 ELSE unixepoch() END
                )
                ON CONFLICT(id) DO UPDATE SET
                    provider = excluded.provider,
                    label = excluded.label,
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
                ],
            )?;
            Ok(())
        })
    }

    pub fn update_provider_instance(
        &self,
        id: &str,
        label: Option<&str>,
        priority: Option<i32>,
        enabled: Option<bool>,
    ) -> Result<Option<ProviderInstanceRecord>> {
        if let Some(label) = label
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
                            updated_at = unixepoch()
                        WHERE id = ?4
                        RETURNING {PROVIDER_INSTANCE_COLUMNS}"
                    ),
                    params![label, priority, enabled, id],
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
}
