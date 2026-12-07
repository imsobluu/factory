use crate::{Result, WorkerError, builder::base_env};
use factory_core::*;
use factory_proxy::{ProxyServer, ProxySession};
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

pub(crate) struct TurnAuth {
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
                        id: "default".into(),
                        key_env: None,
                    }],
                });
            }
        }
        Ok(Some(Self(pools)))
    }

    pub(crate) fn prepare(
        &self,
        state: &AccountState,
        cli: AgentCli,
        tried: &mut BTreeSet<String>,
        base: &SandboxSpec,
        proxy: Option<&ProxyServer>,
        access: AccountAccess,
    ) -> Result<Option<TurnAuth>> {
        let Some(pool) = self.0.get(&cli) else {
            return Ok(None);
        };
        loop {
            let next = state
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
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
                    let Some(session) =
                        proxy.open_session(cli, key_env.as_deref(), access.allow_mcp)
                    else {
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
                id,
                env,
                spec,
                session,
                scratch,
            }));
        }
    }

    pub(crate) fn cooldown(&self, state: &AccountState, cli: AgentCli, id: &str) -> u32 {
        let seconds = self.0[&cli].cooldown_sec;
        state
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(cli)
            .or_default()
            .cooling
            .insert(
                id.into(),
                Instant::now() + Duration::from_secs(seconds.into()),
            );
        seconds
    }
}

fn path_env(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| WorkerError::Invalid("non-UTF-8 provider profile path".into()))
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
