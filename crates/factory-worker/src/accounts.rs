use crate::{
    Result, WorkerError,
    builder::base_env,
    coordinator_auth::{LeaseCredentialProvider, join_coordinator_relay},
};
use factory_core::*;
use factory_proxy::{Provider, ProxyServer, ProxySession};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

pub fn mask_provider_profiles(config: &FactoryConfig, spec: &mut SandboxSpec) -> Result<()> {
    AccountPolicy::new(config, spec).map(|_| ())
}

#[derive(Default)]
pub(crate) struct AccountState(Mutex<BTreeMap<AgentCli, Selection>>);

#[derive(Default)]
struct Selection {
    cursor: usize,
    cooling: BTreeMap<String, Instant>,
    telemetry: BTreeMap<(AccountKind, String), Activity>,
}

pub(crate) const DEFAULT_ACCOUNT_ID: &str = "default";

#[derive(Default)]
struct Activity {
    active: usize,
    last_quota_limit_at: Option<i64>,
    rate_limits: Option<RateLimitSnapshot>,
}

pub(crate) struct ActiveAccount<'a> {
    state: &'a AccountState,
    cli: AgentCli,
    kind: AccountKind,
    id: String,
}

impl Drop for ActiveAccount<'_> {
    fn drop(&mut self) {
        self.state
            .activity(self.cli, self.kind, &self.id, |sample| sample.active -= 1);
    }
}

impl AccountState {
    fn selections(&self) -> std::sync::MutexGuard<'_, BTreeMap<AgentCli, Selection>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn activity(&self, cli: AgentCli, kind: AccountKind, id: &str, f: impl FnOnce(&mut Activity)) {
        f(self
            .selections()
            .entry(cli)
            .or_default()
            .telemetry
            .entry((kind, id.into()))
            .or_default());
    }

    fn activate(&self, cli: AgentCli, kind: AccountKind, id: &str) -> ActiveAccount<'_> {
        self.activity(cli, kind, id, |sample| sample.active += 1);
        ActiveAccount {
            state: self,
            cli,
            kind,
            id: id.into(),
        }
    }

    pub(crate) fn activate_default(&self, cli: AgentCli, proxy: bool) -> ActiveAccount<'_> {
        self.activate(cli, default_kind(cli, proxy), DEFAULT_ACCOUNT_ID)
    }

    pub(crate) fn note_default_quota(&self, cli: AgentCli, proxy: bool) {
        self.activity(
            cli,
            default_kind(cli, proxy),
            DEFAULT_ACCOUNT_ID,
            |sample| {
                sample.last_quota_limit_at = Some(chrono::Utc::now().timestamp());
            },
        );
    }

    pub(crate) fn record_proxy_limits(
        &self,
        provider: Provider,
        id: Option<&str>,
        limits: Option<RateLimitSnapshot>,
        quota: bool,
    ) {
        let cli = match provider {
            Provider::OpenAi => AgentCli::Codex,
            Provider::Anthropic => AgentCli::Claude,
        };
        self.activity(
            cli,
            AccountKind::ApiKey,
            id.unwrap_or(DEFAULT_ACCOUNT_ID),
            |sample| {
                if let Some(limits) = limits {
                    sample.rate_limits = Some(limits);
                }
                if quota {
                    sample.last_quota_limit_at = Some(chrono::Utc::now().timestamp());
                }
            },
        );
    }

    pub(crate) fn snapshot(
        &self,
        config: &FactoryConfig,
        installed: &[AgentCli],
    ) -> Vec<AccountTelemetry> {
        let state = self.selections();
        let now = Instant::now();
        let mut rows = Vec::new();
        for cli in AgentCli::ALL {
            let selection = state.get(&cli);
            let mut report = |id: &str, kind, priority, strategy, pooled| {
                let activity = selection.and_then(|s| s.telemetry.get(&(kind, id.into())));
                let remaining = selection
                    .filter(|_| pooled)
                    .and_then(|s| s.cooling.get(id))
                    .map_or(0, |until| {
                        let duration = until.saturating_duration_since(now);
                        duration
                            .as_secs()
                            .saturating_add(u64::from(duration.subsec_nanos() != 0))
                            as u32
                    });
                rows.push(AccountTelemetry {
                    provider: cli,
                    account_id: id.into(),
                    kind,
                    priority,
                    strategy,
                    status: if remaining > 0 {
                        AccountStatus::Cooldown
                    } else if activity.is_some_and(|sample| sample.active > 0) {
                        AccountStatus::Active
                    } else {
                        AccountStatus::Standby
                    },
                    cooldown_remaining_sec: remaining,
                    last_quota_limit_at: activity.and_then(|sample| sample.last_quota_limit_at),
                    rate_limits: activity.and_then(|sample| sample.rate_limits),
                });
            };
            if let Some(pool) = config.accounts.get(&cli) {
                for (index, account) in pool.entries.iter().enumerate() {
                    report(
                        account.id(),
                        account_kind(account),
                        (index + 1) as u8,
                        pool.strategy,
                        true,
                    );
                }
            } else {
                let proxy = config.proxy.enabled;
                let pooled = !config.accounts.is_empty() && proxy && cli != AgentCli::Antigravity;
                let kind = default_kind(cli, proxy);
                let used = selection
                    .is_some_and(|s| s.telemetry.contains_key(&(kind, DEFAULT_ACCOUNT_ID.into())));
                if pooled
                    || ((config.accounts.is_empty() || cli == AgentCli::Antigravity)
                        && (used || installed.contains(&cli)))
                {
                    report(
                        DEFAULT_ACCOUNT_ID,
                        kind,
                        1,
                        AccountStrategy::Priority,
                        pooled,
                    );
                }
            }
        }
        rows
    }
}

fn account_kind(account: &ProviderAccount) -> AccountKind {
    match account {
        ProviderAccount::OAuth { .. } => AccountKind::OAuth,
        ProviderAccount::ApiKey { .. } => AccountKind::ApiKey,
    }
}

fn default_kind(cli: AgentCli, proxy: bool) -> AccountKind {
    if proxy && cli != AgentCli::Antigravity {
        AccountKind::ApiKey
    } else {
        AccountKind::OAuth
    }
}

impl Selection {
    fn next<'a>(
        &mut self,
        pool: &'a AccountPoolConfig,
        tried: &BTreeSet<String>,
        now: Instant,
    ) -> Option<&'a ProviderAccount> {
        self.cooling.retain(|_, until| *until > now);
        let len = pool.entries.len();
        let start = match pool.strategy {
            AccountStrategy::Priority => 0,
            AccountStrategy::RoundRobin => self.cursor,
        };
        let index = (0..len).map(|i| (start + i) % len).find(|&i| {
            let id = pool.entries[i].id();
            !tried.contains(id) && !self.cooling.contains_key(id)
        })?;
        self.cursor = (index + 1) % len;
        Some(&pool.entries[index])
    }
}

pub(crate) struct AccountPolicy(BTreeMap<AgentCli, AccountPoolConfig>);

pub(crate) struct AccountAccess {
    pub(crate) capped: bool,
    pub(crate) allow_mcp: bool,
}

pub(crate) struct TurnAuth<'a> {
    active: ActiveAccount<'a>,
    pub(crate) id: String,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) spec: SandboxSpec,
    pub(crate) session: Option<ProxySession>,
    pub(crate) scratch: tempfile::TempDir,
}

fn normalized(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    Ok(path.canonicalize().unwrap_or(path))
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn profile_settings(cli: AgentCli, root: &Path) -> Vec<PathBuf> {
    let names: &[&str] = match cli {
        AgentCli::Codex => &["config.toml", "rules", "hooks"],
        AgentCli::Claude => &["settings.json", "settings.local.json", "hooks", "commands"],
        AgentCli::Antigravity => &[],
    };
    names.iter().map(|name| root.join(name)).collect()
}

impl AccountPolicy {
    #[cfg(test)]
    pub(crate) fn empty_for_test() -> Self {
        Self(BTreeMap::new())
    }

    pub(crate) fn new(config: &FactoryConfig, spec: &mut SandboxSpec) -> Result<Option<Self>> {
        if config.accounts.is_empty() {
            return Ok(None);
        }
        if spec.policy.mode != SandboxMode::Strict {
            return Err(WorkerError::Invalid(
                "provider account pools require strict sandboxing".into(),
            ));
        }
        let home = std::env::home_dir().ok_or_else(|| {
            WorkerError::Invalid("provider account pools require a host home directory".into())
        })?;
        let home = normalized(&home)?;
        let mut ambient = Vec::new();
        for (cli, dir) in [(AgentCli::Codex, ".codex"), (AgentCli::Claude, ".claude")] {
            ambient.push((cli, normalized(&home.join(dir))?));
            if let Some(path) = cli
                .profile_env()
                .and_then(std::env::var_os)
                .filter(|p| !p.is_empty())
            {
                ambient.push((cli, normalized(Path::new(&path))?));
            }
        }
        let mut protected = spec.policy.deny_read.clone();
        protected.extend(config.repos.values().map(|repo| repo.path.clone()));
        protected.push(spec.worktree.clone());
        protected.push(home.join(".claude.json"));
        let protected = protected
            .iter()
            .map(|p| normalized(p))
            .collect::<Result<Vec<_>>>()?;
        let deny_write = spec
            .policy
            .deny_write
            .iter()
            .map(|p| normalized(p))
            .collect::<Result<Vec<_>>>()?;
        if ambient
            .iter()
            .any(|(_, path)| home.starts_with(path) || overlaps(path, &spec.worktree))
        {
            return Err(WorkerError::Invalid(
                "ambient OAuth profile overlaps the host home or worktree".into(),
            ));
        }
        let mut pools = config.accounts.clone();
        let mut profiles: Vec<PathBuf> = Vec::new();
        for (&cli, pool) in &mut pools {
            for account in &mut pool.entries {
                let ProviderAccount::OAuth { id, profile } = account else {
                    continue;
                };
                let invalid = || {
                    WorkerError::Invalid(format!(
                        "invalid or overlapping {cli:?} OAuth profile for {id}"
                    ))
                };
                let path = profile.canonicalize().map_err(|_| invalid())?;
                let settings = profile_settings(cli, &path);
                if !path.is_dir()
                    || home.starts_with(&path)
                    || protected.iter().any(|root| overlaps(&path, root))
                    || profiles.iter().any(|root| overlaps(&path, root))
                    || deny_write
                        .iter()
                        .any(|root| overlaps(&path, root) && !settings.contains(root))
                    || ambient.iter().any(|(owner, root)| {
                        overlaps(&path, root) && !(cli == *owner && path == *root)
                    })
                {
                    return Err(invalid());
                }
                profiles.push(path.clone());
                *profile = path;
            }
        }
        profiles.extend(ambient.into_iter().map(|(_, path)| path));
        profiles.push(normalized(&home.join(".claude.json"))?);
        let outside_profiles = |path: &PathBuf| {
            let real = path.canonicalize();
            !profiles.iter().any(|profile| {
                path.starts_with(profile) || real.as_ref().is_ok_and(|p| p.starts_with(profile))
            })
        };
        spec.policy.writable.retain(outside_profiles);
        spec.policy.readable.retain(outside_profiles);
        spec.policy.deny_read.extend(profiles);
        if config.proxy.enabled {
            for cli in [AgentCli::Codex, AgentCli::Claude] {
                pools.entry(cli).or_insert_with(|| AccountPoolConfig {
                    strategy: AccountStrategy::Priority,
                    cooldown_sec: 300,
                    entries: vec![ProviderAccount::ApiKey {
                        id: DEFAULT_ACCOUNT_ID.into(),
                        key_env: None,
                    }],
                });
            }
        }
        Ok(Some(Self(pools)))
    }

    pub(crate) fn prepare<'a>(
        &self,
        state: &'a AccountState,
        cli: AgentCli,
        tried: &mut BTreeSet<String>,
        base: &SandboxSpec,
        proxy: Option<&ProxyServer>,
        access: AccountAccess,
    ) -> Result<Option<TurnAuth<'a>>> {
        let Some(pool) = self.0.get(&cli) else {
            return Ok(None);
        };
        loop {
            let next = state
                .selections()
                .entry(cli)
                .or_default()
                .next(pool, tried, Instant::now());
            let Some(account) = next else { return Ok(None) };
            let id = account.id().to_owned();
            tried.insert(id.clone());
            let mut spec = base.clone();
            let mut env = base_env();
            let scratch = tempfile::tempdir()?;
            let scratch_path = scratch.path().canonicalize()?;
            spec.policy.writable.push(scratch_path.clone());
            for key in AgentCli::ALL.into_iter().filter_map(AgentCli::profile_env) {
                env.insert(key.into(), path_env(&scratch_path)?);
            }
            let session = match account {
                // Direct OAuth traffic cannot reserve budget in the shared proxy ledger.
                ProviderAccount::OAuth { .. } if access.capped => continue,
                ProviderAccount::OAuth { profile, .. } => {
                    if profile.canonicalize().ok().as_ref() != Some(profile) || !profile.is_dir() {
                        return Err(WorkerError::Invalid(format!(
                            "{cli:?} OAuth profile {id} changed on disk"
                        )));
                    }
                    spec.policy.network = SandboxNetwork::AllowOutbound;
                    spec.policy.deny_read.retain(|path| path != profile);
                    spec.policy.readable.push(profile.clone());
                    // Seatbelt needs an explicit deny under a writable ancestor.
                    if cfg!(target_os = "macos") {
                        spec.policy.deny_write.push(profile.clone());
                    }
                    let credential = profile.join(match cli {
                        AgentCli::Codex => "auth.json",
                        AgentCli::Claude => ".credentials.json",
                        AgentCli::Antigravity => {
                            return Err(WorkerError::Invalid(
                                "Antigravity uses its own cached CLI login".into(),
                            ));
                        }
                    });
                    // shortcut: supports in-place updates, use per-turn profiles if a CLI needs atomic replacement.
                    match credential.symlink_metadata() {
                        Ok(meta) => {
                            #[cfg(unix)]
                            let single_link = std::os::unix::fs::MetadataExt::nlink(&meta) == 1;
                            #[cfg(not(unix))]
                            let single_link = true;
                            if !meta.is_file() || !single_link {
                                return Err(WorkerError::Invalid(format!(
                                    "invalid {cli:?} OAuth credential file for {id}"
                                )));
                            }
                            spec.policy.writable.push(credential);
                        }
                        Err(error) if error.kind() == ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                    if let Some(key) = cli.profile_env() {
                        env.insert(key.into(), path_env(profile)?);
                    }
                    None
                }
                ProviderAccount::ApiKey { key_env, .. } => {
                    let Some(proxy) = proxy else { continue };
                    let Some(session) = proxy.open_account_session(
                        cli,
                        key_env.as_deref(),
                        access.allow_mcp,
                        Some(id.clone()),
                    ) else {
                        continue;
                    };
                    spec.policy.network = proxy.sandbox_network();
                    spec.policy.deny_read.extend(
                        ["auth.json", ".credentials.json"].map(|name| scratch_path.join(name)),
                    );
                    env.extend(session.sandbox_env_overrides());
                    Some(session)
                }
            };
            return Ok(Some(TurnAuth {
                active: state.activate(cli, account_kind(account), &id),
                id,
                env,
                spec,
                session,
                scratch,
            }));
        }
    }

    pub(crate) fn cooldown(&self, auth: &TurnAuth<'_>) -> u32 {
        let ActiveAccount {
            state,
            cli,
            kind,
            id,
        } = &auth.active;
        let seconds = self.0[cli].cooldown_sec;
        let mut selections = state.selections();
        let selection = selections.entry(*cli).or_default();
        selection.cooling.insert(
            id.clone(),
            Instant::now() + Duration::from_secs(seconds.into()),
        );
        selection
            .telemetry
            .entry((*kind, id.clone()))
            .or_default()
            .last_quota_limit_at = Some(chrono::Utc::now().timestamp());
        seconds
    }
}

fn path_env(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| WorkerError::Invalid("non-UTF-8 provider profile path".into()))
}

const MAX_COORDINATOR_GRANT_ATTEMPTS: usize = 16;

pub(crate) fn sanitize_quota_reason(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(200).collect())
    }
}

pub(crate) struct CoordinatorProxyGrant {
    pub(crate) instance_id: String,
    pub(crate) lease_token: String,
    pub(crate) upstream: String,
}

pub(crate) fn prepare_coordinator_proxy_turn_auth<'a>(
    state: &'a AccountState,
    cli: AgentCli,
    grant: CoordinatorProxyGrant,
    base: &SandboxSpec,
    proxy: &ProxyServer,
    allow_mcp: bool,
) -> Result<TurnAuth<'a>> {
    let provider = match cli {
        AgentCli::Codex => Provider::OpenAi,
        AgentCli::Claude => Provider::Anthropic,
        AgentCli::Antigravity => {
            return Err(WorkerError::Invalid(
                "coordinator proxy sessions are only supported for Codex and Claude".into(),
            ));
        }
    };
    let id = format!("coord:{}", grant.instance_id);
    let session = proxy.open_session_with_upstream(
        provider,
        id.clone(),
        grant.lease_token,
        Some(grant.upstream),
        allow_mcp,
    )?;
    let mut spec = base.clone();
    let mut env = base_env();
    let scratch = tempfile::tempdir()?;
    let scratch_path = scratch.path().canonicalize()?;
    spec.policy.writable.push(scratch_path.clone());
    for key in AgentCli::ALL.into_iter().filter_map(AgentCli::profile_env) {
        env.insert(key.into(), path_env(&scratch_path)?);
    }
    spec.policy.network = proxy.sandbox_network();
    spec.policy
        .deny_read
        .extend(["auth.json", ".credentials.json"].map(|name| scratch_path.join(name)));
    env.extend(session.sandbox_env_overrides());
    Ok(TurnAuth {
        active: state.activate(cli, AccountKind::ApiKey, &id),
        id,
        env,
        spec,
        session: Some(session),
        scratch,
    })
}

fn sanitized_worker_error(err: WorkerError) -> String {
    match err {
        WorkerError::Http(e) | WorkerError::Proxy(factory_proxy::ProxyError::Client(e)) => {
            e.without_url().to_string()
        }
        other => other.to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_coordinator_proxy_auth<'a>(
    provider: &dyn LeaseCredentialProvider,
    run_id: &str,
    state: &'a AccountState,
    cli: AgentCli,
    tried_ids: &mut Vec<String>,
    base_spec: &SandboxSpec,
    proxy: &ProxyServer,
    allow_mcp: bool,
) -> Option<(String, TurnAuth<'a>)> {
    if cli == AgentCli::Antigravity {
        return None;
    }
    for _ in 0..MAX_COORDINATOR_GRANT_ATTEMPTS {
        let grant = match provider
            .request_lease_credentials(run_id, cli, tried_ids)
            .await
        {
            Ok(Some(grant)) => grant,
            Ok(None) => return None,
            Err(err) => {
                let detail = sanitized_worker_error(err);
                tracing::warn!(
                    run_id,
                    provider = ?cli,
                    error = %detail,
                    "coordinator lease credential fetch failed; falling back to local credentials"
                );
                return None;
            }
        };
        match grant {
            LeaseCredentialGrant::CoordinatorProxy {
                instance_id,
                provider: grant_provider,
                relay_path,
                lease_token,
                ..
            } => {
                if instance_id.is_empty() || tried_ids.contains(&instance_id) {
                    tracing::warn!(
                        run_id,
                        instance_id = %instance_id,
                        "coordinator returned duplicate or empty instance id; falling back to local credentials"
                    );
                    return None;
                }
                if grant_provider != cli {
                    tracing::warn!(
                        run_id,
                        expected = ?cli,
                        actual = ?grant_provider,
                        instance_id = %instance_id,
                        "coordinator returned mismatched provider grant; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                }
                if lease_token.trim().is_empty() {
                    tracing::warn!(
                        run_id,
                        instance_id = %instance_id,
                        "coordinator returned empty lease token; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                }
                let upstream = match join_coordinator_relay(
                    provider.coordinator_base_url(),
                    &relay_path,
                ) {
                    Ok(url) => url,
                    Err(err) => {
                        let detail = sanitized_worker_error(err);
                        tracing::warn!(
                            run_id,
                            instance_id = %instance_id,
                            error = %detail,
                            "coordinator returned invalid relay path; falling back to local credentials"
                        );
                        return None;
                    }
                };
                match prepare_coordinator_proxy_turn_auth(
                    state,
                    cli,
                    CoordinatorProxyGrant {
                        instance_id: instance_id.clone(),
                        lease_token,
                        upstream,
                    },
                    base_spec,
                    proxy,
                    allow_mcp,
                ) {
                    Ok(auth) => return Some((instance_id, auth)),
                    Err(err) => {
                        let detail = sanitized_worker_error(err);
                        tracing::warn!(
                            run_id,
                            instance_id = %instance_id,
                            error = %detail,
                            "failed to open coordinator proxy session; falling back to local credentials"
                        );
                        return None;
                    }
                }
            }
            LeaseCredentialGrant::ManagedAccessToken { instance_id, .. } => {
                if instance_id.is_empty() || tried_ids.contains(&instance_id) {
                    return None;
                }
                tracing::warn!(
                    run_id,
                    instance_id = %instance_id,
                    provider = ?cli,
                    "managed OAuth access token grant not yet supported; skipping instance"
                );
                tried_ids.push(instance_id);
            }
        }
    }
    None
}

#[test]
fn selection_rotates_and_cooldown_expires() {
    let mut pool = AccountPoolConfig {
        strategy: AccountStrategy::Priority,
        cooldown_sec: 30,
        entries: ["first", "second"]
            .map(|id| ProviderAccount::ApiKey {
                id: id.into(),
                key_env: None,
            })
            .into(),
    };
    let now = Instant::now();
    let mut state = Selection::default();
    let mut tried = BTreeSet::new();
    assert_eq!(state.next(&pool, &tried, now).unwrap().id(), "first");
    state
        .cooling
        .insert("first".into(), now + Duration::from_secs(30));
    assert_eq!(state.next(&pool, &tried, now).unwrap().id(), "second");
    tried.insert("second".into());
    assert!(state.next(&pool, &tried, now).is_none());
    let after = now + Duration::from_secs(30);
    assert_eq!(
        state.next(&pool, &BTreeSet::new(), after).unwrap().id(),
        "first"
    );
    pool.strategy = AccountStrategy::RoundRobin;
    assert_eq!(
        state.next(&pool, &BTreeSet::new(), after).unwrap().id(),
        "second"
    );
    assert_eq!(
        state.next(&pool, &BTreeSet::new(), after).unwrap().id(),
        "first"
    );
}

#[test]
fn heartbeat_snapshot_tracks_concurrent_turns_quota_and_cooldown() {
    let mut config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
    let pool = AccountPoolConfig {
        strategy: AccountStrategy::RoundRobin,
        cooldown_sec: 30,
        entries: vec![
            ProviderAccount::OAuth {
                id: "first".into(),
                profile: "fixture-profile".into(),
            },
            ProviderAccount::ApiKey {
                id: "second".into(),
                key_env: Some("OPENAI_API_KEY_FIXTURE".into()),
            },
        ],
    };
    config.accounts = BTreeMap::from([(AgentCli::Codex, pool.clone())]);
    let state = AccountState::default();
    let cli = AgentCli::Codex;
    let read = || state.snapshot(&config, &[AgentCli::Antigravity]);
    assert_eq!(read()[0].status, AccountStatus::Standby);
    let first = state.activate(cli, AccountKind::OAuth, "first");
    let auth = TurnAuth {
        active: state.activate(cli, AccountKind::OAuth, "first"),
        id: "first".into(),
        env: BTreeMap::new(),
        spec: SandboxSpec {
            worktree: "fixture".into(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![],
                deny_read: vec![],
                deny_write: vec![],
                network: SandboxNetwork::Denied,
            },
        },
        session: None,
        scratch: tempfile::tempdir().unwrap(),
    };
    drop(first);
    assert_eq!(read()[0].status, AccountStatus::Active);
    let policy = AccountPolicy(BTreeMap::from([(cli, pool)]));
    assert_eq!(policy.cooldown(&auth), 30);
    drop(auth);
    let rates = RateLimitSnapshot {
        observed_at: 1,
        requests: Some(RateLimit {
            remaining: 2,
            limit: Some(5),
            reset_at: None,
        }),
        tokens: None,
    };
    state.record_proxy_limits(Provider::OpenAi, Some("second"), Some(rates), false);
    let rows = read();
    assert_eq!(rows[0].status, AccountStatus::Cooldown);
    assert!(rows[0].cooldown_remaining_sec > 0);
    assert!(rows[0].last_quota_limit_at.is_some());
    assert_eq!(rows[1].rate_limits, Some(rates));
    assert_eq!(rows[1].priority, 2);
    assert_eq!(rows[1].strategy, AccountStrategy::RoundRobin);
    assert_eq!(rows.last().unwrap().provider, AgentCli::Antigravity);
    let json = serde_json::to_string(&rows).unwrap();
    assert!(!json.contains("fixture-profile") && !json.contains("OPENAI_API_KEY_FIXTURE"));
}
