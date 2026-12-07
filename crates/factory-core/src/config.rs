use crate::{
    AgentCli, BlueprintKind, BuildClass, GitHost, ReviewRole, RiskTier, SandboxMode, expand_home,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};

pub const MAX_CATALOG_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactoryConfig {
    pub version: u32,
    pub factory: FactoryDefaults,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub builder: BTreeMap<AgentCli, BuilderDefaults>,
    pub proxy: ProxyConfig,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<AgentCli, AccountPoolConfig>,
    #[serde(default, skip_serializing_if = "PricingConfig::is_empty")]
    pub pricing: PricingConfig,
    pub server: ServerConfig,
    pub review: ReviewConfig,
    pub fleet: FleetConfig,
    pub repos: BTreeMap<String, RepoConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuilderDefaults {
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PricingConfig {
    pub models: BTreeMap<String, ModelPrice>,
}

impl PricingConfig {
    fn is_empty(&self) -> bool {
        self.models.is_empty()
    }
}

/// USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPrice {
    pub input_per_mtok: f64,
    pub cached_input_per_mtok: f64,
    pub output_per_mtok: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactoryDefaults {
    pub default_builder: AgentCli,
    pub default_blueprint: BlueprintKind,
    pub max_repairs: u32,
    pub max_review_fixes: u32,
    pub default_concurrency: u32,
    pub heavy_build_slots: u32,
    pub light_build_slots: u32,
    pub cargo_build_jobs: u32,
    pub holdouts_dir: PathBuf,
    pub hydrate_worktrees: bool,
    pub sandbox_mode: SandboxMode,
    pub lease_ttl_sec: u32,
    pub heartbeat_interval_sec: u32,
    #[serde(default = "worktree_gc_enabled", skip_serializing_if = "enabled")]
    pub worktree_gc_enabled: bool,
    #[serde(
        default = "worktree_retention_hours",
        skip_serializing_if = "default_worktree_retention"
    )]
    pub worktree_retention_hours: u32,
    #[serde(
        default = "failed_worktree_retention_hours",
        skip_serializing_if = "default_failed_worktree_retention"
    )]
    pub failed_worktree_retention_hours: u32,
    #[serde(default, skip_serializing_if = "SchedulingConfig::is_default")]
    pub scheduling: SchedulingConfig,
}

const fn worktree_gc_enabled() -> bool {
    true
}

fn enabled(value: &bool) -> bool {
    *value
}

const fn worktree_retention_hours() -> u32 {
    24
}

fn default_worktree_retention(hours: &u32) -> bool {
    *hours == worktree_retention_hours()
}

const fn failed_worktree_retention_hours() -> u32 {
    72
}

fn default_failed_worktree_retention(hours: &u32) -> bool {
    *hours == failed_worktree_retention_hours()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SchedulingConfig {
    pub max_mem_usage_pct: u8,
    pub min_free_disk_pct: u8,
    /// Shared lease limits keyed by host group. Defaults to the largest member's configured limit.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub host_groups: BTreeMap<String, std::num::NonZeroU32>,
}

impl Default for SchedulingConfig {
    fn default() -> Self {
        Self {
            max_mem_usage_pct: 85,
            min_free_disk_pct: 10,
            host_groups: BTreeMap::new(),
        }
    }
}

impl SchedulingConfig {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub bind: SocketAddr,
    pub max_mcp_tools: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountPoolConfig {
    #[serde(default)]
    pub strategy: AccountStrategy,
    #[serde(default = "default_account_cooldown")]
    pub cooldown_sec: u32,
    pub entries: Vec<ProviderAccount>,
}

fn default_account_cooldown() -> u32 {
    300
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStrategy {
    #[default]
    Priority,
    RoundRobin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderAccount {
    #[serde(rename = "oauth")]
    OAuth {
        id: String,
        profile: PathBuf,
    },
    ApiKey {
        id: String,
        key_env: Option<String>,
    },
}

impl ProviderAccount {
    pub fn id(&self) -> &str {
        match self {
            Self::OAuth { id, .. } | Self::ApiKey { id, .. } => id,
        }
    }
}

impl AgentCli {
    pub fn api_key_env(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("OPENAI_API_KEY"),
            Self::Claude => Some("ANTHROPIC_API_KEY"),
            Self::Antigravity => None,
        }
    }

    pub fn profile_env(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("CODEX_HOME"),
            Self::Claude => Some("CLAUDE_CONFIG_DIR"),
            Self::Antigravity => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: SocketAddr,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewConfig {
    pub default_cli: AgentCli,
    pub cross_model_diversity: bool,
    pub structured_output: bool,
    pub default_timeout_sec: u32,
    pub roles: BTreeMap<ReviewRole, ReviewerRoleConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerRoleConfig {
    pub label: String,
    pub cli: Option<AgentCli>,
    pub effort: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetConfig {
    pub devices: BTreeMap<String, FleetDeviceConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetDeviceConfig {
    pub label: String,
    pub t3_environment_id: Option<String>,
    pub os: String,
    pub arch: String,
    pub role: String,
    pub tags: Vec<String>,
    pub max_concurrency: u32,
    /// Groups devices by physical host, using the fleet device key as the worker ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_group: Option<String>,
    #[serde(default = "default_weight", skip_serializing_if = "is_default_weight")]
    pub weight: std::num::NonZeroU32,
}

fn default_weight() -> std::num::NonZeroU32 {
    std::num::NonZeroU32::MIN
}

fn is_default_weight(weight: &std::num::NonZeroU32) -> bool {
    *weight == default_weight()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    pub path: PathBuf,
    pub host: GitHost,
    pub remote: Option<String>,
    pub remote_pattern: Option<String>,
    pub public: bool,
    pub default_branch: String,
    pub build_class: BuildClass,
    pub required_tags: Vec<String>,
    pub risk_tier: RiskTier,
    pub ui_globs: Vec<String>,
    pub security_globs: Vec<String>,
    pub notes: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {0}: {1}")]
    Io(PathBuf, #[source] io::Error),
    #[error("invalid TOML: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("serializing configuration: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

impl FactoryConfig {
    /// Load factory.toml and the optional adjacent factory.local.toml.
    pub fn load(root: &Path) -> Result<Self, ConfigError> {
        Self::load_with_base(root, &Self::read_base(root)?)
    }

    /// Return the validated, unexpanded shared catalog and the effective local config.
    pub fn load_catalog(root: &Path) -> Result<(Self, Self), ConfigError> {
        let base = Self::read_base(root)?;
        Ok((
            Self::parse(&base, None)?,
            Self::load_with_base(root, &base)?,
        ))
    }

    fn read_base(root: &Path) -> Result<String, ConfigError> {
        let path = root.join("factory.toml");
        fs::read_to_string(&path).map_err(|e| ConfigError::Io(path, e))
    }

    pub fn load_with_base(root: &Path, base: &str) -> Result<Self, ConfigError> {
        Self::parse_at(root, base, Self::read_local(root)?.as_deref())
    }

    pub fn read_local(root: &Path) -> Result<Option<String>, ConfigError> {
        let path = root.join("factory.local.toml");
        match fs::read_to_string(&path) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(ConfigError::Io(path, e)),
        }
    }

    pub fn parse_at(root: &Path, base: &str, local: Option<&str>) -> Result<Self, ConfigError> {
        let mut cfg = Self::parse(base, local)?;
        for path in cfg
            .repos
            .values_mut()
            .map(|r| &mut r.path)
            .chain(std::iter::once(&mut cfg.factory.holdouts_dir))
        {
            *path = root.join(expand_home(path));
        }
        for account in cfg.accounts.values_mut().flat_map(|pool| &mut pool.entries) {
            if let ProviderAccount::OAuth { profile, .. } = account {
                *profile = root.join(expand_home(profile));
            }
        }
        Ok(cfg)
    }

    pub fn catalog_toml(&self) -> Result<String, ConfigError> {
        let mut catalog = self.clone();
        catalog.accounts.clear();
        Ok(toml::to_string(&catalog)?)
    }

    pub fn parse(base: &str, local: Option<&str>) -> Result<Self, ConfigError> {
        let mut value = parse_config_layer(base)?;
        if let Some(local) = local {
            merge(&mut value, parse_config_layer(local)?);
        }
        let cfg: Self = value.try_into()?;
        for (&cli, pool) in &cfg.accounts {
            let prefix = cli.api_key_env().ok_or_else(|| {
                ConfigError::Invalid("Antigravity uses its own cached CLI login".into())
            })?;
            let mut ids = BTreeSet::new();
            let mut env_keys = BTreeSet::new();
            if pool.cooldown_sec == 0 || !(1..=32).contains(&pool.entries.len()) {
                return Err(ConfigError::Invalid(format!(
                    "invalid {cli:?} account pool size or cooldown"
                )));
            }
            for account in &pool.entries {
                let id = account.id();
                if id.is_empty()
                    || id.len() > 64
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    || !ids.insert(id)
                {
                    return Err(ConfigError::Invalid(format!(
                        "invalid or duplicate {cli:?} account ID"
                    )));
                }
                match account {
                    ProviderAccount::OAuth { profile, .. } if profile.as_os_str().is_empty() => {
                        return Err(ConfigError::Invalid(format!(
                            "empty {cli:?} OAuth profile path"
                        )));
                    }
                    ProviderAccount::ApiKey { key_env, .. } => {
                        let key = key_env.as_deref().unwrap_or(prefix);
                        if !(key == prefix
                            || key
                                .strip_prefix(prefix)
                                .is_some_and(|s| s.starts_with('_') && s.len() > 1))
                            || !key
                                .bytes()
                                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                            || !env_keys.insert(key)
                        {
                            return Err(ConfigError::Invalid(format!(
                                "invalid or duplicate {cli:?} API key environment variable"
                            )));
                        }
                    }
                    _ => {}
                }
            }
        }
        for (model, rate) in &cfg.pricing.models {
            if model.trim().is_empty()
                || [
                    rate.input_per_mtok,
                    rate.cached_input_per_mtok,
                    rate.output_per_mtok,
                ]
                .into_iter()
                .any(|rate| !rate.is_finite() || rate < 0.0)
                || rate.cached_input_per_mtok > rate.input_per_mtok
            {
                return Err(ConfigError::Invalid(format!(
                    "invalid pricing for model {model}"
                )));
            }
        }
        if cfg.version != 2 {
            return Err(ConfigError::Invalid(format!(
                "unsupported version {}",
                cfg.version
            )));
        }
        let f = &cfg.factory;
        if f.worktree_retention_hours == 0 || f.failed_worktree_retention_hours == 0 {
            return Err(ConfigError::Invalid(
                "worktree retention hours must be positive".into(),
            ));
        }
        if f.heartbeat_interval_sec == 0 || f.heartbeat_interval_sec >= f.lease_ttl_sec {
            return Err(ConfigError::Invalid(
                "heartbeat must be positive and shorter than the lease".into(),
            ));
        }
        if !(1..=100).contains(&f.scheduling.max_mem_usage_pct)
            || f.scheduling.min_free_disk_pct > 100
        {
            return Err(ConfigError::Invalid(
                "max_mem_usage_pct must be 1–100 and min_free_disk_pct must be 0–100".into(),
            ));
        }
        if f.default_concurrency == 0
            || f.cargo_build_jobs == 0
            || cfg.fleet.devices.values().any(|d| d.max_concurrency == 0)
        {
            return Err(ConfigError::Invalid(
                "worker concurrency and build jobs must be positive".into(),
            ));
        }
        for group in f.scheduling.host_groups.keys() {
            if !valid_host_group(group) {
                return Err(ConfigError::Invalid(format!(
                    "invalid host group {group:?}"
                )));
            }
        }
        for (name, device) in &cfg.fleet.devices {
            if device
                .host_group
                .as_deref()
                .is_some_and(|group| !valid_host_group(group))
            {
                return Err(ConfigError::Invalid(format!(
                    "invalid host_group for {name}"
                )));
            }
            if !valid_capability_tags(&device.tags) {
                return Err(ConfigError::Invalid(format!(
                    "invalid capability tags for {name}"
                )));
            }
        }
        let mut names = BTreeSet::new();
        for (name, repo) in &cfg.repos {
            if !names.insert(name.to_ascii_lowercase()) {
                return Err(ConfigError::Invalid(format!("ambiguous repo name {name}")));
            }
            if !valid_capability_tags(&repo.required_tags) {
                return Err(ConfigError::Invalid(format!(
                    "invalid required tags for {name}"
                )));
            }
            crate::compile_globs(repo.ui_globs.iter().chain(&repo.security_globs))
                .map_err(|e| ConfigError::Invalid(format!("{name}: {e}")))?;
        }
        Ok(cfg)
    }
}

fn valid_host_group(group: &str) -> bool {
    (1..=64).contains(&group.len())
        && group
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn valid_capability_tags(tags: &[String]) -> bool {
    tags.len() <= 32
        && tags.iter().all(|tag| {
            !tag.is_empty()
                && tag.len() <= 64
                && tag
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":._+-".contains(&b))
        })
}

fn parse_config_layer(raw: &str) -> Result<toml::Value, ConfigError> {
    let mut layer: toml::Value = toml::from_str(raw)?;
    if let Some(builders) = layer.get_mut("builder").and_then(toml::Value::as_table_mut)
        && let Some(settings) = builders.remove("agy")
        && builders.insert("antigravity".into(), settings).is_some()
    {
        return Err(ConfigError::Invalid(
            "duplicate Antigravity builder defaults".into(),
        ));
    }
    Ok(layer)
}

fn merge(base: &mut toml::Value, local: toml::Value) {
    if let (Some(base), toml::Value::Table(local)) = (base.as_table_mut(), &local) {
        for (key, value) in local {
            match base.get_mut(key) {
                Some(previous) => merge(previous, value.clone()),
                None => {
                    base.insert(key.clone(), value.clone());
                }
            }
        }
    } else {
        *base = local;
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TargetError {
    #[error("unknown repository {0}")]
    Unknown(String),
    #[error("ambiguous repository for {0}")]
    Ambiguous(PathBuf),
    #[error("no registered repository for {0}")]
    Missing(PathBuf),
    #[error("resolving working directory: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug)]
pub struct RepoTarget<'a> {
    pub name: &'a str,
    pub config: &'a RepoConfig,
    pub repo_dir: PathBuf,
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).ok())
        .flatten()
        .map(|s| s.trim().to_owned())
}

pub fn resolve_target<'a>(
    cfg: &'a FactoryConfig,
    explicit: Option<&str>,
    cwd: &Path,
    factory_root: &Path,
) -> Result<RepoTarget<'a>, TargetError> {
    let lookup = |key: &str| {
        cfg.repos
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
    };
    if let Some(key) = explicit {
        let (name, config) = lookup(key).ok_or_else(|| TargetError::Unknown(key.into()))?;
        return Ok(RepoTarget {
            name,
            config,
            repo_dir: config.path.clone(),
        });
    }
    let cwd = cwd.canonicalize()?;
    let git_root = git(&cwd, &["rev-parse", "--show-toplevel"])
        .and_then(|s| PathBuf::from(s).canonicalize().ok());
    let probe = git_root.as_ref().unwrap_or(&cwd);
    let wt = factory_root.join("worktrees");
    if let Ok(wt) = wt.canonicalize()
        && let Ok(relative) = cwd.strip_prefix(&wt)
    {
        let mut parts = relative.iter();
        if let (Some(key), Some(run)) = (parts.next().and_then(|v| v.to_str()), parts.next())
            && let Some((name, config)) = lookup(key)
        {
            return Ok(RepoTarget {
                name,
                config,
                repo_dir: wt.join(key).join(run),
            });
        }
    }
    let mut candidates: Vec<_> = cfg
        .repos
        .iter()
        .filter_map(|(name, config)| {
            let path = expand_home(&config.path).canonicalize().ok()?;
            (probe == &path || (git_root.is_none() && probe.starts_with(&path)))
                .then_some((path, name, config))
        })
        .collect();
    candidates.sort_by_key(|(path, _, _)| std::cmp::Reverse(path.components().count()));
    if let Some((path, name, config)) = candidates.first() {
        if candidates.get(1).is_some_and(|other| other.0 == *path) {
            return Err(TargetError::Ambiguous(cwd));
        }
        return Ok(RepoTarget {
            name,
            config,
            repo_dir: path.clone(),
        });
    }
    let remotes = git(probe, &["remote", "-v"]).unwrap_or_default();
    let mut by_remote = cfg.repos.iter().filter(|(_, r)| {
        r.remote_pattern.as_deref().is_some_and(|pattern| {
            let pattern = pattern.trim_end_matches(".git");
            !pattern.is_empty()
                && remotes
                    .lines()
                    .filter_map(|l| l.split_whitespace().nth(1))
                    .any(|url| {
                        let url = url.trim_end_matches('/').trim_end_matches(".git");
                        url.strip_suffix(pattern)
                            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with(['/', ':']))
                    })
        })
    });
    let (name, config) = by_remote
        .next()
        .ok_or_else(|| TargetError::Missing(cwd.clone()))?;
    if by_remote.next().is_some() {
        return Err(TargetError::Ambiguous(cwd));
    }
    Ok(RepoTarget {
        name,
        config,
        repo_dir: probe.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_defaults_are_optional_and_overlay_by_field() {
        let base = include_str!("../../../factory.toml");
        assert!(FactoryConfig::parse(base, None).unwrap().builder.is_empty());
        let empty = format!("{base}\n[builder]\n");
        assert!(
            FactoryConfig::parse(&empty, None)
                .unwrap()
                .builder
                .is_empty()
        );

        let base = format!("{base}\n[builder.codex]\nmodel = 'gpt-fixture'\neffort = 'medium'\n");
        let local = "[builder.codex]\neffort = 'high'\n[builder.claude]\nmodel = 'claude-fixture'";
        let cfg = FactoryConfig::parse(&base, Some(local)).unwrap();
        let codex = &cfg.builder[&AgentCli::Codex];
        assert_eq!(codex.model.as_deref(), Some("gpt-fixture"));
        assert_eq!(codex.effort.as_deref(), Some("high"));
        let claude = &cfg.builder[&AgentCli::Claude];
        assert_eq!(claude.model.as_deref(), Some("claude-fixture"));
        assert_eq!(claude.effort, None);
    }

    #[test]
    fn antigravity_config_accepts_aliases_and_uses_only_the_cli_login() {
        let base = include_str!("../../../factory.toml");
        let local = r#"
            [factory]
            default_builder = 'agy'
            [builder.antigravity]
            model = 'gemini-fixture'
            effort = 'high'
            [review]
            default_cli = 'antigravity'
            [review.roles.change]
            cli = 'agy'
            model = 'gemini-review-fixture'
            effort = 'low'
        "#;
        let config = FactoryConfig::parse(base, Some(local)).unwrap();
        let cli = AgentCli::Antigravity;
        assert_eq!(config.factory.default_builder, cli);
        assert_eq!(config.review.default_cli, cli);
        let role = &config.review.roles[&ReviewRole::Change];
        assert_eq!(role.cli, Some(cli));
        assert_eq!(role.model.as_deref(), Some("gemini-review-fixture"));
        assert_eq!(role.effort.as_deref(), Some("low"));
        let builder = &config.builder[&cli];
        assert_eq!(builder.model.as_deref(), Some("gemini-fixture"));
        assert_eq!(builder.effort.as_deref(), Some("high"));
        let shared = config.catalog_toml().unwrap();
        let config = FactoryConfig::parse(&shared, Some("[builder.agy]\neffort = 'low'")).unwrap();
        assert_eq!(
            config.builder[&cli].model.as_deref(),
            Some("gemini-fixture")
        );
        assert_eq!(config.builder[&cli].effort.as_deref(), Some("low"));
        let ambiguous = format!("{shared}\n[builder.agy]\neffort = 'low'");
        assert!(FactoryConfig::parse(&ambiguous, None).is_err());
        assert_eq!(serde_json::to_string(&cli).unwrap(), r#""antigravity""#);
        assert!(
            FactoryConfig::parse(
                base,
                Some("[accounts.agy]\nentries = [{ id = 'fixture', kind = 'api_key' }]")
            )
            .is_err()
        );
        assert!(FactoryConfig::parse(base, Some("[accounts.antigravity]\nentries = [{ id = 'fixture', kind = 'oauth', profile = 'fixture' }]" )).is_err());
    }

    #[test]
    fn builder_defaults_round_trip_through_shared_catalog() {
        let root = tempfile::tempdir().unwrap();
        let base = include_str!("../../../factory.toml");
        fs::write(
            root.path().join("factory.toml"),
            format!("{base}\n[builder.codex]\nmodel = 'gpt-fixture'\neffort = 'medium'\n"),
        )
        .unwrap();
        fs::write(
            root.path().join("factory.local.toml"),
            "[builder.codex]\nmodel = 'local-fixture'",
        )
        .unwrap();

        let (shared, effective) = FactoryConfig::load_catalog(root.path()).unwrap();
        let round_trip = FactoryConfig::parse(&shared.catalog_toml().unwrap(), None).unwrap();
        let codex = &round_trip.builder[&AgentCli::Codex];
        assert_eq!(codex.model.as_deref(), Some("gpt-fixture"));
        assert_eq!(codex.effort.as_deref(), Some("medium"));
        assert_eq!(
            effective.builder[&AgentCli::Codex].model.as_deref(),
            Some("local-fixture")
        );
    }
}
