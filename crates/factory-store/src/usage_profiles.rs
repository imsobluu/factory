//! Profile ownership belongs to the usage report. A mapping never affects
//! authentication, scheduling or spend. User choices outlive scanner updates.
use crate::{
    Result, SqliteStore, StoreError,
    db::{list, name, named},
    providers::instances,
    usage_sync::{Event, digest},
};
use factory_core::{AccountKind, AgentCli, ProviderInstanceRecord, sha256};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize)]
pub struct IdentityKey {
    pub id: String,
    pub display_hash: Option<String>,
    pub fingerprint: Option<String>,
    pub version: String,
}

/// The matching client compares locally. No addresses or upstream account
/// identifiers are uploaded, and a reconnected instance invalidates stale hits.
pub fn identity_key(p: &ProviderInstanceRecord) -> Option<IdentityKey> {
    if p.auth_kind != AccountKind::OAuth {
        return None;
    }
    let display_hash = p.display_identity.as_deref().map(|id| {
        let id = id.trim();
        if id.contains('@') {
            sha256(id.to_lowercase().as_bytes())
        } else {
            sha256(id.as_bytes())
        }
    });
    let fingerprint = p.account_fingerprint.clone();
    let version = sha256(
        format!(
            "{}\0{}\0{}",
            p.id,
            display_hash.as_deref().unwrap_or_default(),
            fingerprint.as_deref().unwrap_or_default()
        )
        .as_bytes(),
    );
    Some(IdentityKey {
        id: p.id.clone(),
        display_hash,
        fingerprint,
        version,
    })
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Detection {
    #[default]
    None,
    Unmatched,
    Ambiguous,
    Identity {
        instance_id: String,
        version: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub profile_id: String,
    pub provider: AgentCli,
    pub name: String,
    pub configured: bool,
    pub shared: bool,
    pub session_matching: bool,
    #[serde(default)]
    pub detection: Detection,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scan {
    pub source: String,
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub bindings: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Auto,
    Manual,
    Unmapped,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Override {
    pub source: String,
    pub profile_id: String,
    pub mode: Mode,
    pub instance_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Mapping {
    pub source: String,
    pub profile_id: String,
    pub provider: AgentCli,
    pub name: String,
    pub configured: bool,
    pub shared: bool,
    pub session_matching: bool,
    pub mode: Mode,
    pub instance_id: Option<String>,
    pub suggested_instance_id: Option<String>,
    pub reason: &'static str,
    pub active: bool,
    pub last_seen_at: i64,
}

struct Stored {
    source: String,
    profile: Profile,
    mode: Mode,
    manual_id: Option<String>,
    last_identity: Option<String>,
    active: bool,
    last_seen_at: i64,
}

fn read(db: &Connection, source: Option<&str>) -> Result<Vec<Stored>> {
    list(
        db,
        "SELECT source,details,mode,manual_id,active,last_seen_at,last_identity FROM usage_profiles
        WHERE ?1 IS NULL OR source=?1 ORDER BY source,profile_id",
        [source],
        |r| {
            Ok(Stored {
                source: r.get(0)?,
                profile: crate::db::json(r, 1)?,
                mode: named(r, 2)?,
                manual_id: r.get(3)?,
                active: r.get(4)?,
                last_seen_at: r.get(5)?,
                last_identity: r.get(6)?,
            })
        },
    )
}

fn same_version(p: &ProviderInstanceRecord, version: &str) -> bool {
    identity_key(p).is_some_and(|key| key.version == version)
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.trim() == label
        && label.chars().count() <= 80
        && label
            .chars()
            .all(|c| c.is_alphanumeric() || " ._()+-".contains(c))
        && !["sk-", "gho_", "ghp_", "ya29.", "bearer ", "aiza"]
            .iter()
            .any(|prefix| label.to_lowercase().starts_with(prefix))
}

fn validate_profile(profile: &Profile, accounts: &[ProviderInstanceRecord]) -> bool {
    digest(&profile.profile_id)
        && valid_label(&profile.name)
        && (!profile.session_matching || profile.provider == AgentCli::Codex && profile.configured)
        && match &profile.detection {
            Detection::Identity {
                instance_id,
                version,
            } => {
                profile.configured
                    && !profile.shared
                    && accounts.iter().any(|p| {
                        p.provider == profile.provider
                            && p.id == *instance_id
                            && same_version(p, version)
                    })
            }
            _ => true,
        }
}

fn resolve(rows: Vec<Stored>, accounts: &[ProviderInstanceRecord]) -> Vec<Mapping> {
    let mut manual = BTreeSet::new();
    let mut detected = BTreeMap::<_, usize>::new();
    for row in &rows {
        if let Some(id) = &row.manual_id {
            manual.insert((row.source.clone(), id.clone()));
        } else if row.active
            && row.mode == Mode::Auto
            && !row.profile.shared
            && let Detection::Identity { instance_id, .. } = &row.profile.detection
        {
            *detected
                .entry((row.source.clone(), instance_id.clone()))
                .or_default() += 1;
        }
    }
    rows.into_iter()
        .map(|r| {
            let profile = r.profile;
            let find = |id: &str| {
                accounts
                    .iter()
                    .find(|p| p.id == id && p.provider == profile.provider)
            };
            let mut selected = None;
            let mut suggestion = None;
            let reason = match r.mode {
                Mode::Manual => match r.manual_id.as_deref().and_then(find) {
                    Some(p) => {
                        selected = Some(p.id.clone());
                        "manual"
                    }
                    None => "unavailable",
                },
                Mode::Unmapped => "unmapped",
                Mode::Auto if profile.shared => "shared",
                Mode::Auto => match &profile.detection {
                    Detection::Identity {
                        instance_id,
                        version,
                    } => {
                        let key = (r.source.clone(), instance_id.clone());
                        if !find(instance_id).is_some_and(|p| same_version(p, version)) {
                            "unavailable"
                        } else if manual.contains(&key)
                            || detected.get(&key).is_some_and(|n| *n > 1)
                        {
                            "conflict"
                        } else {
                            selected = Some(instance_id.clone());
                            "identity"
                        }
                    }
                    Detection::Ambiguous => "ambiguous",
                    Detection::Unmatched => "unmatched",
                    Detection::None if profile.configured => {
                        let label = profile.name.to_lowercase();
                        let mut names = accounts.iter().filter(|p| {
                            p.provider == profile.provider
                                && p.display_name
                                    .as_deref()
                                    .unwrap_or(&p.label)
                                    .trim()
                                    .to_lowercase()
                                    == label
                        });
                        match (names.next(), names.next()) {
                            (Some(p), None)
                                if !manual.contains(&(r.source.clone(), p.id.clone())) =>
                            {
                                suggestion = Some(p.id.clone());
                                "name"
                            }
                            (Some(_), Some(_)) => "ambiguous",
                            _ => "unmatched",
                        }
                    }
                    Detection::None => "unmatched",
                },
            };
            Mapping {
                source: r.source,
                profile_id: profile.profile_id,
                provider: profile.provider,
                name: profile.name,
                configured: profile.configured,
                shared: profile.shared,
                session_matching: profile.session_matching,
                mode: r.mode,
                instance_id: selected,
                suggested_instance_id: suggestion,
                reason,
                active: r.active,
                last_seen_at: r.last_seen_at,
            }
        })
        .collect()
}

pub(crate) fn mappings(db: &Connection, source: Option<&str>) -> Result<Vec<Mapping>> {
    Ok(resolve(read(db, source)?, &instances(db)?))
}

fn update(db: &Connection, patch: &Override) -> Result<()> {
    if !digest(&patch.source)
        || !digest(&patch.profile_id)
        || (patch.mode == Mode::Manual) != patch.instance_id.is_some()
    {
        return Err(StoreError::Invalid("invalid usage profile override"));
    }
    let profiles = read(db, Some(&patch.source))?;
    let row = profiles
        .iter()
        .find(|r| r.profile.profile_id == patch.profile_id)
        .ok_or(StoreError::Invalid("unknown usage profile"))?;
    if let Some(id) = &patch.instance_id {
        if !row.active
            || !instances(db)?
                .iter()
                .any(|p| p.id == *id && p.provider == row.profile.provider)
        {
            return Err(StoreError::Invalid(
                "choose an active profile and a connection for the same provider",
            ));
        }
        if profiles
            .iter()
            .any(|r| r.manual_id.as_ref() == Some(id) && r.profile.profile_id != patch.profile_id)
        {
            return Err(StoreError::Invalid(
                "that connection is already mapped on this device",
            ));
        }
    }
    db.execute(
        "UPDATE usage_profiles SET mode=?,manual_id=? WHERE source=? AND profile_id=?",
        params![
            name(patch.mode)?,
            patch.instance_id,
            patch.source,
            patch.profile_id
        ],
    )?;
    Ok(())
}

impl SqliteStore {
    pub fn usage_profiles(&self, source: Option<&str>) -> Result<Vec<Mapping>> {
        mappings(&*self.connection()?, source)
    }

    pub fn set_usage_profile(&self, patch: &Override) -> Result<Vec<Mapping>> {
        self.write(|db| {
            update(db, patch)?;
            mappings(db, None)
        })
    }

    /// The scanner owns the inventory only. A missing folder becomes inactive
    /// without deleting history or its override. A moved login makes the old
    /// folder shared so its entire history cannot silently change accounts.
    pub fn register_usage_profiles(&self, scan: Scan) -> Result<(Vec<Mapping>, bool)> {
        if !digest(&scan.source) || scan.profiles.is_empty() || scan.profiles.len() > 256 {
            return Err(StoreError::Invalid("invalid usage profile inventory"));
        }
        self.write(|db| register(db, scan))
    }
}

fn register(db: &Connection, scan: Scan) -> Result<(Vec<Mapping>, bool)> {
    let accounts = instances(db)?;
    let previous = read(db, Some(&scan.source))?;
    let mut ids = BTreeSet::new();
    let mut changed = false;
    db.execute(
        "UPDATE usage_profiles SET active=0 WHERE source=?",
        [&scan.source],
    )?;
    for mut p in scan.profiles {
        if !validate_profile(&p, &accounts) || !ids.insert(p.profile_id.clone()) {
            return Err(StoreError::Invalid("invalid or duplicate usage profile"));
        }
        let identity = match &p.detection {
            Detection::Identity { version, .. } => Some(version.clone()),
            _ => None,
        };
        if let Some(prior) = previous
            .iter()
            .find(|old| old.profile.profile_id == p.profile_id)
        {
            if prior.profile.provider != p.provider {
                return Err(StoreError::Invalid("profile provider changed"));
            }
            // Preserve the last positive detection through a sign-out or a failed status lookup.
            let switched = matches!((&prior.last_identity, &identity), (Some(a),Some(b)) if a!=b);
            if prior.profile.shared || switched {
                p.shared = true;
                p.detection = Detection::None;
            }
            changed |= !prior.active || prior.profile != p;
        } else {
            changed = true;
        }
        db.execute(
            "INSERT INTO usage_profiles (source,profile_id,details,last_identity) VALUES (?,?,?,?)
             ON CONFLICT(source,profile_id) DO UPDATE SET details=excluded.details,
                last_identity=coalesce(excluded.last_identity, usage_profiles.last_identity),
                active=1,last_seen_at=unixepoch()",
            params![
                scan.source,
                p.profile_id,
                serde_json::to_string(&p)?,
                identity
            ],
        )?;
    }
    changed |= previous
        .iter()
        .any(|r| r.active && !ids.contains(&r.profile.profile_id));
    // An existing --bind on the command line is an explicit manual selection.
    for (profile_id, id) in scan.bindings {
        if !ids.contains(&profile_id) {
            return Err(StoreError::Invalid("unknown usage binding"));
        }
        changed |= !previous
            .iter()
            .any(|r| r.profile.profile_id == profile_id && r.manual_id.as_ref() == Some(&id));
        update(
            db,
            &Override {
                source: scan.source.clone(),
                profile_id,
                mode: Mode::Manual,
                instance_id: Some(id),
            },
        )?;
    }
    Ok((mappings(db, Some(&scan.source))?, changed))
}

/// Index resolved choices once per report. One mixed Codex folder may contain
/// independently attributable sessions even when it has no profile-wide match.
#[derive(Default)]
pub(crate) struct ProfileIndex {
    rows: BTreeMap<String, BTreeMap<String, Mapping>>,
    versions: BTreeMap<String, String>,
}

impl ProfileIndex {
    pub(crate) fn load(db: &Connection, source: Option<&str>) -> Result<Self> {
        let mut index = Self::default();
        let accounts = instances(db)?;
        for p in resolve(read(db, source)?, &accounts) {
            index
                .rows
                .entry(p.source.clone())
                .or_default()
                .insert(p.profile_id.clone(), p);
        }
        for p in accounts {
            if let Some(key) = identity_key(&p) {
                index.versions.insert(key.id, key.version);
            }
        }
        Ok(index)
    }

    fn lookup(&self, source: &str, event: &Event) -> Option<&Mapping> {
        self.rows
            .get(source)?
            .get(event.profile_id.as_ref()?)
            .filter(|m| m.provider == event.provider)
    }

    pub(crate) fn valid(&self, source: &str, event: &Event) -> bool {
        if event.profile_id.is_none() {
            return event.session_version.is_none();
        }
        let Some(m) = self.lookup(source, event).filter(|p| p.active) else {
            return false;
        };
        match (&event.instance_id, &event.session_version) {
            (None, None) => true,
            (Some(id), Some(version)) => {
                m.session_matching && self.versions.get(id) == Some(version)
            }
            _ => false,
        }
    }

    pub(crate) fn account(&self, source: &str, event: &Event) -> Option<String> {
        if event.profile_id.is_none() {
            return event.instance_id.clone();
        }
        let mapping = self.lookup(source, event)?;
        if mapping.mode == Mode::Auto
            && let Some(id) = &event.instance_id
        {
            return self
                .versions
                .get(id)
                .filter(|version| Some(*version) == event.session_version.as_ref())
                .map(|_| id.clone());
        }
        if mapping.mode == Mode::Auto && mapping.session_matching {
            return None;
        }
        mapping.instance_id.clone()
    }
}
