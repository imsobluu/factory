use crate::{
    Result, WorkerError,
    builder::base_env,
    coordinator_auth::{LeaseCredentialProvider, join_coordinator_relay},
    token_broker::{ManagedTokenBrokerGuard, codex_managed_cli_args},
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
    ambient: Option<(String, i64)>,
    managed_plans: BTreeMap<String, ProviderPlanLimits>,
}

pub(crate) const DEFAULT_ACCOUNT_ID: &str = "default";
const MAX_MANAGED_PLANS_PER_PROVIDER: usize = 32;

// Do not keep attributing usage or reporting quotas for a login after two
// missed five-minute polling intervals.
fn recent_plan(checked_at: i64, now: i64) -> bool {
    (0..=600).contains(&now.saturating_sub(checked_at))
}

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

    /// Replace the ambient identities from the worker's complete plan cache. A
    /// pooled login must never identify an unrelated default CLI invocation.
    #[cfg(test)]
    pub(crate) fn update_ambient_plans(&self, plans: &[ProviderPlanLimits]) {
        let mut state = self.selections();
        for selection in state.values_mut() {
            selection.ambient = None;
        }
        for plan in plans {
            if plan.pool_account_id.is_none()
                && plan.instance_id.is_none()
                && plan.error.is_none()
                && let Some(id) = plan.account_id.as_deref()
                && valid_ambient_account_id(id)
            {
                state.entry(plan.provider).or_default().ambient =
                    Some((format!("ambient:{id}"), plan.checked_at));
            }
        }
    }

    /// Associate an observed quota with the credential that launched the RPC,
    /// never with an identity returned in the event payload.
    pub(crate) fn record_managed_plan(&self, instance_id: &str, mut plan: ProviderPlanLimits) {
        plan.instance_id = Some(instance_id.into());
        plan.account_id = None;
        plan.pool_account_id = None;
        if !plan.is_valid()
            || plan.error.is_some()
            || plan.windows.is_empty()
            || !recent_plan(plan.checked_at, chrono::Utc::now().timestamp())
        {
            return;
        }
        let mut state = self.selections();
        let plans = &mut state.entry(plan.provider).or_default().managed_plans;
        if plans
            .get(instance_id)
            .is_some_and(|prev| prev.checked_at > plan.checked_at)
        {
            return;
        }
        plans.insert(instance_id.into(), plan);
        if plans.len() > MAX_MANAGED_PLANS_PER_PROVIDER
            && let Some((oldest, _)) = plans.iter().min_by_key(|(_, plan)| plan.checked_at)
        {
            plans.remove(&oldest.clone());
        }
    }

    pub(crate) fn managed_plans(&self) -> Vec<ProviderPlanLimits> {
        let now = chrono::Utc::now().timestamp();
        let mut plans = Vec::new();
        for selection in self.selections().values_mut() {
            selection
                .managed_plans
                .retain(|_, plan| recent_plan(plan.checked_at, now));
            plans.extend(selection.managed_plans.values().cloned());
        }
        plans
    }

    pub(crate) fn activate_default(
        &self,
        cli: AgentCli,
        proxy: bool,
    ) -> (String, ActiveAccount<'_>) {
        let kind = default_kind(cli, proxy);
        let active = self.activate(cli, kind, DEFAULT_ACCOUNT_ID);
        // Only a direct CLI login can use a plan's identity.
        if kind == AccountKind::OAuth
            && let Some((id, checked_at)) =
                self.selections().get(&cli).and_then(|s| s.ambient.clone())
            && recent_plan(checked_at, chrono::Utc::now().timestamp())
        {
            return (id, active);
        }
        (DEFAULT_ACCOUNT_ID.into(), active)
    }

    /// Capture identity at launch, before another probe or quota retry can
    /// change the active account. Explicit auth already owns its activity guard.
    pub(crate) fn begin_turn(
        &self,
        config: &FactoryConfig,
        cli: AgentCli,
        proxy: bool,
        auth: Option<&TurnAuth<'_>>,
    ) -> (String, Option<ActiveAccount<'_>>) {
        let Some(auth) = auth else {
            let (id, active) = self.activate_default(cli, proxy);
            return (id, Some(active));
        };
        let id = if auth.id.starts_with("coord:") {
            auth.id.clone()
        } else if config.accounts.contains_key(&cli) {
            format!("pool:{}", auth.id)
        } else {
            // AccountPolicy synthesizes a default API key for an unconfigured CLI.
            DEFAULT_ACCOUNT_ID.into()
        };
        (id, None)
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

    #[cfg(test)]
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
                // Installing a CLI does not imply a host API key exists. In
                // particular, managed relay credentials are separate accounts.
                if kind == AccountKind::ApiKey
                    && !used
                    && cli
                        .api_key_env()
                        .and_then(std::env::var_os)
                        .is_none_or(|value| value.is_empty())
                {
                    continue;
                }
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
    pub(crate) extra_cli_args: Vec<String>,
    pub(crate) _broker: Option<ManagedTokenBrokerGuard>,
    pub(crate) managed_oauth: bool,
    pub(crate) redactions: Vec<String>,
}

impl TurnAuth<'_> {
    pub(crate) fn redact_review(
        &self,
        summary: &mut ReviewerSummary,
        telemetry: &mut CliTelemetry,
    ) {
        for secret in self.redactions.iter().filter(|s| !s.is_empty()) {
            if let Some(err) = &mut summary.error {
                *err = err.replace(secret, "[redacted]");
            }
            if let Some(model) = &mut telemetry.model {
                *model = model.replace(secret, "[redacted]");
            }
            if let Some(effort) = &mut telemetry.effort {
                *effort = effort.replace(secret, "[redacted]");
            }
            if let Some((_, raw)) = &mut telemetry.transcript {
                *raw = raw.replace(secret, "[redacted]");
            }
        }
    }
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

    /// Grant just one validated OAuth profile to a turn or subscription probe.
    pub(crate) fn configure_oauth(
        &self,
        cli: AgentCli,
        id: &str,
        spec: &mut SandboxSpec,
        env: &mut BTreeMap<String, String>,
    ) -> Result<()> {
        if spec.policy.mode != SandboxMode::Strict {
            return Err(WorkerError::Invalid(
                "provider account pools require strict sandboxing".into(),
            ));
        }
        let Some(ProviderAccount::OAuth { profile, .. }) = self
            .0
            .get(&cli)
            .and_then(|pool| pool.entries.iter().find(|account| account.id() == id))
        else {
            return Err(WorkerError::Invalid("unknown OAuth profile".into()));
        };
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
        Ok(())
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
                ProviderAccount::OAuth { .. } => {
                    self.configure_oauth(cli, &id, &mut spec, &mut env)?;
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
                extra_cli_args: Vec::new(),
                _broker: None,
                managed_oauth: false,
                redactions: Vec::new(),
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
        extra_cli_args: Vec::new(),
        _broker: None,
        managed_oauth: false,
        redactions: Vec::new(),
    })
}

pub(crate) struct ManagedAccessTokenGrant {
    pub(crate) instance_id: String,
    pub(crate) access_token: String,
    pub(crate) id_token: Option<String>,
    pub(crate) account_id: Option<String>,
    pub(crate) email: Option<String>,
    pub(crate) token_mode: Option<String>,
    pub(crate) expires_at: i64,
}

fn expires_at_ms(expires_at: i64) -> i64 {
    if expires_at > 1_000_000_000_000 {
        expires_at
    } else {
        expires_at.saturating_mul(1000)
    }
}

fn set_private_dir_perms(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn create_private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path)?;
    }
    set_private_dir_perms(path)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

pub(crate) fn prepare_managed_oauth_turn_auth<'a>(
    state: &'a AccountState,
    cli: AgentCli,
    grant: ManagedAccessTokenGrant,
    base: &SandboxSpec,
) -> Result<TurnAuth<'a>> {
    if base.policy.mode != SandboxMode::Strict {
        return Err(WorkerError::Invalid(
            "managed OAuth turns require strict sandboxing".into(),
        ));
    }
    if grant.access_token.trim().is_empty() || grant.access_token.chars().any(|c| c.is_control()) {
        return Err(WorkerError::Invalid(
            "managed OAuth access token must be non-empty and free of control characters".into(),
        ));
    }
    if grant
        .id_token
        .as_deref()
        .is_some_and(|t| t.chars().any(|c| c.is_control()))
    {
        return Err(WorkerError::Invalid(
            "managed OAuth id token must be free of control characters".into(),
        ));
    }

    let scratch = tempfile::tempdir()?;
    set_private_dir_perms(scratch.path())?;
    let scratch_path = scratch.path().canonicalize()?;
    let mut spec = base.clone();
    let mut env = base_env();
    let mut extra_cli_args = Vec::new();
    let mut broker = None;
    let mut redactions = vec![grant.access_token.clone()];
    if let Some(ref id_token) = grant.id_token {
        let trimmed = id_token.trim();
        if !trimmed.is_empty() {
            redactions.push(trimmed.to_owned());
            if trimmed != id_token {
                redactions.push(id_token.clone());
            }
        }
    }

    match cli {
        AgentCli::Codex => {
            if grant.token_mode.as_deref() == Some("chatgpt_auth_json") {
                let mut tokens = serde_json::Map::new();
                tokens.insert(
                    "access_token".into(),
                    serde_json::Value::String(grant.access_token),
                );
                if let Some(id_token) = grant
                    .id_token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    tokens.insert(
                        "id_token".into(),
                        serde_json::Value::String(id_token.to_owned()),
                    );
                }
                if let Some(account_id) = grant
                    .account_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    tokens.insert(
                        "account_id".into(),
                        serde_json::Value::String(account_id.to_owned()),
                    );
                }
                let payload = serde_json::json!({
                    "auth_mode": "chatgpt",
                    "tokens": serde_json::Value::Object(tokens),
                });
                let bytes = serde_json::to_vec(&payload)?;
                write_private_file(&scratch_path.join("auth.json"), &bytes)?;
                factory_sandbox::configure_managed_codex(&mut spec, &mut env, &scratch_path, None)?;
                extra_cli_args = vec!["-c".into(), "cli_auth_credentials_store=\"file\"".into()];
            } else {
                let guard = ManagedTokenBrokerGuard::start(grant.access_token)?;
                factory_sandbox::configure_managed_codex(
                    &mut spec,
                    &mut env,
                    &scratch_path,
                    Some(guard.socket_dir().to_path_buf()),
                )?;
                let exe = std::env::current_exe()?;
                extra_cli_args = codex_managed_cli_args(&exe, guard.socket_path(), guard.nonce())?;
                redactions.push(guard.nonce().to_owned());
                broker = Some(guard);
            }
        }
        AgentCli::Claude => {
            let payload = serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": grant.access_token,
                    "expiresAt": expires_at_ms(grant.expires_at),
                }
            });
            let bytes = serde_json::to_vec(&payload)?;
            write_private_file(&scratch_path.join(".credentials.json"), &bytes)?;
            factory_sandbox::configure_managed_claude(&mut spec, &mut env, &scratch_path, false)?;
        }
        AgentCli::Antigravity => {
            let acp_dir = scratch_path.join("antigravity-acp");
            create_private_dir(&acp_dir)?;
            let now_secs = chrono::Utc::now().timestamp();
            let remaining_secs = grant.expires_at.saturating_sub(now_secs).max(60);
            let expiry_rfc3339 = chrono::DateTime::from_timestamp(grant.expires_at, 0)
                .unwrap_or_else(|| chrono::Utc::now() + chrono::Duration::seconds(remaining_secs))
                .to_rfc3339();
            let mut token_obj = serde_json::Map::new();
            token_obj.insert(
                "access_token".into(),
                serde_json::Value::String(grant.access_token),
            );
            token_obj.insert(
                "token_type".into(),
                serde_json::Value::String("Bearer".into()),
            );
            token_obj.insert("expiry".into(), serde_json::Value::String(expiry_rfc3339));
            token_obj.insert("expires_in".into(), serde_json::Value::from(remaining_secs));
            let mut obj = serde_json::Map::new();
            obj.insert("token".into(), serde_json::Value::Object(token_obj));
            obj.insert(
                "auth_method".into(),
                serde_json::Value::String("consumer".into()),
            );
            if let Some(email) = grant.email.filter(|e| !e.trim().is_empty()) {
                obj.insert("id_token_email".into(), serde_json::Value::String(email));
            }
            let bytes = serde_json::to_vec(&serde_json::Value::Object(obj))?;
            write_private_file(&acp_dir.join("antigravity-oauth-token"), &bytes)?;
            factory_sandbox::configure_managed_antigravity(&mut spec, &mut env, &scratch_path)?;
        }
    }

    let id = format!("coord:{}", grant.instance_id);
    Ok(TurnAuth {
        active: state.activate(cli, AccountKind::OAuth, &id),
        id,
        env,
        spec,
        session: None,
        scratch,
        extra_cli_args,
        _broker: broker,
        managed_oauth: true,
        redactions,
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
pub(crate) async fn resolve_coordinator_auth<'a>(
    provider: &dyn LeaseCredentialProvider,
    run_id: &str,
    state: &'a AccountState,
    cli: AgentCli,
    tried_ids: &mut Vec<String>,
    base_spec: &SandboxSpec,
    proxy: Option<&ProxyServer>,
    capped: bool,
    allow_mcp: bool,
) -> Option<(String, TurnAuth<'a>)> {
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
                if !valid_provider_instance_id(&instance_id) || tried_ids.contains(&instance_id) {
                    tracing::warn!(
                        run_id,
                        "coordinator returned duplicate or invalid instance id; falling back to local credentials"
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
                if cli == AgentCli::Antigravity {
                    tracing::warn!(
                        run_id,
                        instance_id = %instance_id,
                        "coordinator proxy grant is unsupported for Antigravity; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                }
                let Some(proxy) = proxy else {
                    tracing::warn!(
                        run_id,
                        instance_id = %instance_id,
                        provider = ?cli,
                        "coordinator proxy grant requires local proxy; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                };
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
            LeaseCredentialGrant::ManagedAccessToken {
                instance_id,
                provider: grant_provider,
                access_token,
                id_token,
                account_id,
                email,
                token_mode,
                expires_at,
            } => {
                if !valid_provider_instance_id(&instance_id) || tried_ids.contains(&instance_id) {
                    tracing::warn!(
                        run_id,
                        "coordinator returned duplicate or invalid managed instance id; falling back to local credentials"
                    );
                    return None;
                }
                if grant_provider != cli {
                    tracing::warn!(
                        run_id,
                        expected = ?cli,
                        actual = ?grant_provider,
                        instance_id = %instance_id,
                        "coordinator returned mismatched managed OAuth provider grant; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                }
                if access_token.trim().is_empty()
                    || access_token.chars().any(|c| c.is_control())
                    || id_token
                        .as_deref()
                        .is_some_and(|t| t.chars().any(|c| c.is_control()))
                {
                    tracing::warn!(
                        run_id,
                        instance_id = %instance_id,
                        provider = ?cli,
                        "coordinator returned invalid managed access token; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                }
                if base_spec.policy.mode != SandboxMode::Strict {
                    tracing::warn!(
                        run_id,
                        instance_id = %instance_id,
                        provider = ?cli,
                        "managed OAuth access token requires strict sandboxing; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                }
                if capped {
                    tracing::warn!(
                        run_id,
                        instance_id = %instance_id,
                        provider = ?cli,
                        "managed OAuth access token bypasses proxy USD budget cap; skipping instance"
                    );
                    tried_ids.push(instance_id);
                    continue;
                }
                match prepare_managed_oauth_turn_auth(
                    state,
                    cli,
                    ManagedAccessTokenGrant {
                        instance_id: instance_id.clone(),
                        access_token,
                        id_token,
                        account_id,
                        email,
                        token_mode,
                        expires_at,
                    },
                    base_spec,
                ) {
                    Ok(auth) => return Some((instance_id, auth)),
                    Err(err) => {
                        let detail = sanitized_worker_error(err);
                        tracing::warn!(
                            run_id,
                            instance_id = %instance_id,
                            provider = ?cli,
                            error = %detail,
                            "failed to prepare managed OAuth turn; skipping instance"
                        );
                        tried_ids.push(instance_id);
                    }
                }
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
fn default_turn_uses_only_a_fresh_ambient_login_for_its_own_provider() {
    let state = AccountState::default();
    let cli = AgentCli::Codex;
    let mut plan = ProviderPlanLimits {
        provider: cli,
        account_id: Some("acct_0123456789abcdef".into()),
        pool_account_id: None,
        instance_id: None,
        plan_type: None,
        checked_at: chrono::Utc::now().timestamp(),
        windows: vec![],
        error: None,
    };
    let mut pooled = plan.clone();
    pooled.account_id = Some("acct_fedcba9876543210".into());
    pooled.pool_account_id = Some("personal".into());
    state.update_ambient_plans(&[plan.clone(), pooled.clone()]);
    let (at_launch, _guard) = state.activate_default(cli, false);
    assert_eq!(at_launch, "ambient:acct_0123456789abcdef");
    assert_eq!(state.activate_default(cli, true).0, "default");
    assert_eq!(state.activate_default(AgentCli::Claude, false).0, "default");
    state.update_ambient_plans(&[pooled]);
    assert_eq!(state.activate_default(cli, false).0, "default");
    plan.checked_at -= 601;
    state.update_ambient_plans(&[plan]);
    assert_eq!(state.activate_default(cli, false).0, "default");
}

#[test]
fn managed_plans_are_fresh_bounded_and_isolated_by_instance() {
    let state = AccountState::default();
    let now = chrono::Utc::now().timestamp();
    let plan = |age, used_percent| ProviderPlanLimits {
        provider: AgentCli::Codex,
        instance_id: None,
        account_id: Some("acct_0123456789abcdef".into()),
        pool_account_id: None,
        plan_type: None,
        checked_at: now - age,
        windows: vec![PlanUsageWindow {
            id: "session".into(),
            kind: PlanWindowKind::Session,
            label: "Session".into(),
            used_percent,
            window_duration_mins: Some(300),
            resets_at: None,
        }],
        error: None,
    };
    state.record_managed_plan("a", plan(20, 40.));
    state.record_managed_plan("b", plan(10, 80.));
    state.record_managed_plan("b", plan(11, 77.));
    state.record_managed_plan("old", plan(601, 5.));
    state.record_managed_plan("invalid/id", plan(1, 10.));
    let plans = state.managed_plans();
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0].instance_id.as_deref(), Some("a"));
    assert_eq!(plans[0].windows[0].used_percent, 40.);
    assert_eq!(plans[1].instance_id.as_deref(), Some("b"));
    assert_eq!(plans[1].windows[0].used_percent, 80.);
    assert!(plans.iter().all(|p| p.account_id.is_none()));
    for i in 1..MAX_MANAGED_PLANS_PER_PROVIDER {
        state.record_managed_plan(&format!("id-{i}"), plan(0, 10.));
    }
    let plans = state.managed_plans();
    assert_eq!(plans.len(), MAX_MANAGED_PLANS_PER_PROVIDER);
    assert_eq!(plans[0].instance_id.as_deref(), Some("b"));
    assert!(ProviderPlanLimits::valid_sample(&plans));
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
        extra_cli_args: Vec::new(),
        _broker: None,
        managed_oauth: false,
        redactions: Vec::new(),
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

#[cfg(all(test, unix))]
mod managed_oauth_tests {
    use super::*;
    use std::{future::Future, os::unix::fs::PermissionsExt, pin::Pin};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };

    struct StaticGrantsProvider {
        grants: Vec<LeaseCredentialGrant>,
    }

    impl LeaseCredentialProvider for StaticGrantsProvider {
        fn request_lease_credentials<'a>(
            &'a self,
            _run_id: &'a str,
            _provider: AgentCli,
            tried_instance_ids: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Option<LeaseCredentialGrant>>> + Send + 'a>>
        {
            let next = self
                .grants
                .iter()
                .find(|g| {
                    let id = match g {
                        LeaseCredentialGrant::CoordinatorProxy { instance_id, .. }
                        | LeaseCredentialGrant::ManagedAccessToken { instance_id, .. } => {
                            instance_id
                        }
                    };
                    !tried_instance_ids.contains(id)
                })
                .cloned();
            Box::pin(async move { Ok(next) })
        }

        fn report_quota_hit<'a>(
            &'a self,
            _run_id: &'a str,
            _instance_id: &'a str,
            _cooldown_sec: Option<u64>,
            _resets_at: Option<i64>,
            _reason: Option<&'a str>,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
            Box::pin(async move { Ok(()) })
        }

        fn coordinator_base_url(&self) -> &str {
            "http://127.0.0.1:4100"
        }
    }

    fn strict_spec(worktree: &Path) -> SandboxSpec {
        SandboxSpec {
            worktree: worktree.to_path_buf(),
            policy: factory_sandbox::build_default_policy(
                worktree,
                &[],
                None,
                None,
                &[],
                SandboxMode::Strict,
                SandboxNetwork::Denied,
            ),
        }
    }

    fn host_home_denies_path(spec: &SandboxSpec, rel: &str) -> bool {
        let Some(home) = std::env::home_dir() else {
            return true;
        };
        let raw = home.join(rel);
        let real = home.canonicalize().ok().map(|h| h.join(rel));
        spec.policy.deny_read.contains(&raw)
            || real
                .as_ref()
                .is_some_and(|p| spec.policy.deny_read.contains(p))
    }

    #[tokio::test]
    async fn resolve_coordinator_auth_managed_codex_uses_live_broker_and_no_disk_token() {
        let wt = tempfile::tempdir().unwrap();
        let spec = strict_spec(wt.path());
        let state = AccountState::default();
        let token = "oauth-test-access-0001";
        let provider = StaticGrantsProvider {
            grants: vec![LeaseCredentialGrant::ManagedAccessToken {
                instance_id: "inst-codex-1".into(),
                provider: AgentCli::Codex,
                access_token: token.into(),
                id_token: None,
                account_id: Some("acct-1".into()),
                email: Some("dev@example.com".into()),
                token_mode: None,
                expires_at: 1_800_000_000,
            }],
        };

        let mut tried = Vec::new();
        let (instance_id, auth) = resolve_coordinator_auth(
            &provider,
            "run-1",
            &state,
            AgentCli::Codex,
            &mut tried,
            &spec,
            None,
            false,
            true,
        )
        .await
        .unwrap();

        assert_eq!(instance_id, "inst-codex-1");
        assert_eq!(auth.id, "coord:inst-codex-1");
        assert!(auth.managed_oauth);
        assert!(auth.session.is_none());
        assert!(matches!(
            auth.spec.policy.network,
            SandboxNetwork::AllowOutbound
        ));
        assert!(host_home_denies_path(&auth.spec, ".codex"));

        let scratch_real = auth.scratch.path().canonicalize().unwrap();
        assert_eq!(
            auth.env.get("CODEX_HOME").map(Path::new),
            Some(scratch_real.as_path())
        );
        // Zero token file written to disk inside CODEX_HOME scratch.
        assert!(
            std::fs::read_dir(&scratch_real).unwrap().next().is_none(),
            "managed Codex must not write credential files to disk"
        );

        // Verify extra_cli_args contain openai_token_sharing + __broker-token and valid TOML.
        assert!(
            auth.extra_cli_args
                .iter()
                .any(|a| a.contains("openai_token_sharing"))
        );
        let provider_arg = auth
            .extra_cli_args
            .iter()
            .find(|a| a.starts_with("model_providers.openai_token_sharing="))
            .unwrap();
        assert!(provider_arg.contains("__broker-token"));
        let parsed: toml::Value = toml::from_str(provider_arg).unwrap();
        let auth_args = parsed["model_providers"]["openai_token_sharing"]["auth"]["args"]
            .as_array()
            .unwrap();
        assert_eq!(auth_args[0].as_str(), Some("__broker-token"));
        let socket_path = PathBuf::from(auth_args[1].as_str().unwrap());
        let nonce = auth_args[2].as_str().unwrap();

        // Live broker responds with the access token for the nonce from extra_cli_args.
        let mut stream = UnixStream::connect(&socket_path).await.unwrap();
        let req = format!("{}\n", serde_json::json!({ "nonce": nonce }));
        stream.write_all(req.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        let json: serde_json::Value = serde_json::from_str(response.trim_end()).unwrap();
        assert_eq!(json["token"].as_str(), Some(token));

        drop(auth);
        assert!(!socket_path.exists());
    }

    #[tokio::test]
    async fn resolve_coordinator_auth_managed_codex_chatgpt_auth_json_writes_private_ephemeral_file()
     {
        let wt = tempfile::tempdir().unwrap();
        let spec = strict_spec(wt.path());
        let state = AccountState::default();
        let access_token = "oauth-test-chatgpt-access-0001";
        let id_token = "oauth-test-chatgpt-id-0001";
        let provider = StaticGrantsProvider {
            grants: vec![LeaseCredentialGrant::ManagedAccessToken {
                instance_id: "inst-codex-device-1".into(),
                provider: AgentCli::Codex,
                access_token: access_token.into(),
                id_token: Some(id_token.into()),
                account_id: Some("acct-chatgpt-42".into()),
                email: Some("dev@example.com".into()),
                token_mode: Some("chatgpt_auth_json".into()),
                expires_at: 1_800_000_000,
            }],
        };

        let mut tried = Vec::new();
        let (instance_id, auth) = resolve_coordinator_auth(
            &provider,
            "run-codex-chatgpt",
            &state,
            AgentCli::Codex,
            &mut tried,
            &spec,
            None,
            false,
            true,
        )
        .await
        .unwrap();

        assert_eq!(instance_id, "inst-codex-device-1");
        assert_eq!(auth.id, "coord:inst-codex-device-1");
        assert!(auth.managed_oauth);
        assert!(auth._broker.is_none());
        assert!(auth.session.is_none());
        assert!(matches!(
            auth.spec.policy.network,
            SandboxNetwork::AllowOutbound
        ));
        assert!(host_home_denies_path(&auth.spec, ".codex"));
        assert_eq!(
            auth.extra_cli_args,
            vec![
                "-c".to_owned(),
                "cli_auth_credentials_store=\"file\"".to_owned()
            ]
        );
        assert!(auth.redactions.iter().any(|s| s == access_token));
        assert!(auth.redactions.iter().any(|s| s == id_token));

        let scratch_real = auth.scratch.path().canonicalize().unwrap();
        assert_eq!(
            std::fs::metadata(&scratch_real)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            auth.env.get("CODEX_HOME").map(Path::new),
            Some(scratch_real.as_path())
        );

        let auth_json_path = scratch_real.join("auth.json");
        assert_eq!(
            std::fs::metadata(&auth_json_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let raw = std::fs::read_to_string(&auth_json_path).unwrap();
        assert!(!raw.contains("refresh_token") && !raw.contains("refreshToken"));
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["auth_mode"].as_str(), Some("chatgpt"));
        assert_eq!(
            parsed["tokens"]["access_token"].as_str(),
            Some(access_token)
        );
        assert_eq!(parsed["tokens"]["id_token"].as_str(), Some(id_token));
        assert_eq!(
            parsed["tokens"]["account_id"].as_str(),
            Some("acct-chatgpt-42")
        );

        drop(auth);
        assert!(
            !auth_json_path.exists(),
            "ephemeral auth.json must be wiped on drop"
        );
    }

    #[tokio::test]
    async fn resolve_coordinator_auth_managed_claude_writes_private_credentials_without_refresh() {
        let wt = tempfile::tempdir().unwrap();
        let spec = strict_spec(wt.path());
        let state = AccountState::default();
        let token = "oauth-test-access-0002";
        let provider = StaticGrantsProvider {
            grants: vec![LeaseCredentialGrant::ManagedAccessToken {
                instance_id: "inst-claude-1".into(),
                provider: AgentCli::Claude,
                access_token: token.into(),
                id_token: None,
                account_id: Some("acct-2".into()),
                email: Some("dev@example.com".into()),
                token_mode: None,
                expires_at: 1_800_000_000,
            }],
        };

        let mut tried = Vec::new();
        let (instance_id, auth) = resolve_coordinator_auth(
            &provider,
            "run-2",
            &state,
            AgentCli::Claude,
            &mut tried,
            &spec,
            None,
            false,
            false,
        )
        .await
        .unwrap();

        assert_eq!(instance_id, "inst-claude-1");
        assert!(auth.managed_oauth);
        assert!(auth.extra_cli_args.is_empty());
        assert!(host_home_denies_path(&auth.spec, ".claude"));

        let scratch_real = auth.scratch.path().canonicalize().unwrap();
        assert_eq!(
            auth.env.get("CLAUDE_CONFIG_DIR").map(Path::new),
            Some(scratch_real.as_path())
        );
        let cred_path = scratch_real.join(".credentials.json");
        assert_eq!(
            std::fs::metadata(&cred_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let raw = std::fs::read_to_string(&cred_path).unwrap();
        assert!(!raw.contains("refreshToken") && !raw.contains("refresh_token"));
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["claudeAiOauth"]["accessToken"].as_str(), Some(token));
        assert_eq!(
            json["claudeAiOauth"]["expiresAt"].as_i64(),
            Some(1_800_000_000_000)
        );
    }

    #[tokio::test]
    async fn resolve_coordinator_auth_managed_antigravity_writes_private_token_and_env() {
        let wt = tempfile::tempdir().unwrap();
        let spec = strict_spec(wt.path());
        let state = AccountState::default();
        let token = "oauth-test-access-0003";
        let provider = StaticGrantsProvider {
            grants: vec![LeaseCredentialGrant::ManagedAccessToken {
                instance_id: "inst-agy-1".into(),
                provider: AgentCli::Antigravity,
                access_token: token.into(),
                id_token: None,
                account_id: None,
                email: Some("dev@example.com".into()),
                token_mode: None,
                expires_at: 1_800_000_000,
            }],
        };

        let mut tried = Vec::new();
        let (instance_id, auth) = resolve_coordinator_auth(
            &provider,
            "run-3",
            &state,
            AgentCli::Antigravity,
            &mut tried,
            &spec,
            None,
            false,
            false,
        )
        .await
        .unwrap();

        assert_eq!(instance_id, "inst-agy-1");
        assert!(auth.managed_oauth);
        assert!(host_home_denies_path(&auth.spec, ".gemini"));

        let scratch_real = auth.scratch.path().canonicalize().unwrap();
        assert_eq!(
            auth.env.get("GEMINI_HOME").map(Path::new),
            Some(scratch_real.as_path())
        );
        assert_eq!(
            auth.env
                .get("AGY_ACP_FORCE_FILE_STORAGE")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            auth.env.get("SSH_CONNECTION").map(String::as_str),
            Some(factory_sandbox::ANTIGRAVITY_SYNTHETIC_SSH_CONNECTION)
        );

        let acp_dir = scratch_real.join("antigravity-acp");
        assert_eq!(
            std::fs::metadata(&acp_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let token_path = acp_dir.join("antigravity-oauth-token");
        assert_eq!(
            std::fs::metadata(&token_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let raw = std::fs::read_to_string(&token_path).unwrap();
        assert!(!raw.contains("refresh_token") && !raw.contains("refreshToken"));
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["token"]["access_token"].as_str(), Some(token));
        assert_eq!(json["token"]["token_type"].as_str(), Some("Bearer"));
        assert_eq!(
            chrono::DateTime::parse_from_rfc3339(json["token"]["expiry"].as_str().unwrap())
                .unwrap()
                .timestamp(),
            1_800_000_000
        );
        assert_eq!(json["auth_method"].as_str(), Some("consumer"));
        assert_eq!(json["id_token_email"].as_str(), Some("dev@example.com"));
    }

    #[tokio::test]
    async fn resolve_coordinator_auth_managed_skips_non_strict_and_budget_capped() {
        let wt = tempfile::tempdir().unwrap();
        let strict = strict_spec(wt.path());
        let non_strict = SandboxSpec {
            policy: SandboxPolicy {
                mode: SandboxMode::Disabled,
                ..strict.policy.clone()
            },
            worktree: strict.worktree.clone(),
        };
        let state = AccountState::default();
        let provider = StaticGrantsProvider {
            grants: vec![LeaseCredentialGrant::ManagedAccessToken {
                instance_id: "inst-codex-non-strict".into(),
                provider: AgentCli::Codex,
                access_token: "oauth-test-access-0004".into(),
                id_token: None,
                account_id: None,
                email: None,
                token_mode: None,
                expires_at: 1_800_000_000,
            }],
        };

        let mut tried = Vec::new();
        assert!(
            resolve_coordinator_auth(
                &provider,
                "run-4",
                &state,
                AgentCli::Codex,
                &mut tried,
                &non_strict,
                None,
                false,
                true,
            )
            .await
            .is_none()
        );
        assert_eq!(tried, vec!["inst-codex-non-strict"]);

        let mut tried_capped = Vec::new();
        assert!(
            resolve_coordinator_auth(
                &provider,
                "run-5",
                &state,
                AgentCli::Codex,
                &mut tried_capped,
                &strict,
                None,
                true,
                true,
            )
            .await
            .is_none()
        );
        assert_eq!(tried_capped, vec!["inst-codex-non-strict"]);
    }
}
