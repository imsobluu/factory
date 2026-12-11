use crate::{
    AgentCli, BlueprintKind, BuildClass, GitHost, NewRun, ReviewRole, RiskTier, RunPhase,
    SandboxMode, expand_home,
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
    #[serde(default, skip_serializing_if = "BuilderConfig::is_empty")]
    pub builder: BuilderConfig,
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
pub struct BuilderConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<BuilderRoute>,
    #[serde(flatten)]
    pub defaults: BTreeMap<AgentCli, BuilderDefaults>,
}

impl BuilderConfig {
    fn is_empty(&self) -> bool {
        self.routes.is_empty() && self.defaults.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuilderRoute {
    pub name: Option<String>,
    pub repo: Option<String>,
    pub blueprint: Option<BlueprintKind>,
    pub risk_tier: Option<RiskTier>,
    pub ui: Option<bool>,
    pub cli: Option<AgentCli>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub repair_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuilderRouting {
    pub rule: Option<String>,
    pub cli: AgentCli,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub repair_effort: Option<String>,
    pub fallback_from: Option<AgentCli>,
}

pub const BUILDER_ROUTING_EVENT_PREFIX: &str = "Builder routing ";

impl BuilderRouting {
    pub fn effort_for(&self, phase: RunPhase) -> Option<&str> {
        match phase {
            RunPhase::Repairing | RunPhase::ReviewFixing => {
                self.repair_effort.as_deref().or(self.effort.as_deref())
            }
            _ => self.effort.as_deref(),
        }
    }

    pub fn summary(&self) -> String {
        let mut text = format!("{BUILDER_ROUTING_EVENT_PREFIX}{:?}", self.cli);
        if let Some(rule) = &self.rule {
            text.push_str(&format!(" via {rule:?}"));
        }
        if let Some(cli) = self.fallback_from {
            text.push_str(&format!(" (routed CLI {cli:?} unavailable on worker)"));
        }
        for (label, value) in [
            ("model", &self.model),
            ("effort", &self.effort),
            ("repair effort", &self.repair_effort),
        ] {
            if let Some(value) = value {
                text.push_str(&format!(" · {label} {value:?}"));
            }
        }
        text
    }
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

/// Execution transport mode for agent builder turns.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderTransportMode {
    /// One-shot headless CLI execution (`codex exec`, `claude -p`, `agy -p`).
    #[default]
    Cli,
    /// Prefer native structured RPC drivers (`codex app-server`, `claude stream-json`, `agy acp`),
    /// falling back to one-shot CLI if RPC startup fails before turn execution.
    RpcWithFallback,
    /// Require native structured RPC drivers (fail closed if RPC startup fails).
    Rpc,
}

impl ProviderTransportMode {
    pub fn is_default(&self) -> bool {
        *self == Self::Cli
    }

    pub fn parse_override(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cli" => Some(Self::Cli),
            "rpc_with_fallback" | "rpc-with-fallback" | "auto" => Some(Self::RpcWithFallback),
            "rpc" => Some(Self::Rpc),
            _ => None,
        }
    }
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
    #[serde(default, skip_serializing_if = "ProviderTransportMode::is_default")]
    pub provider_transport: ProviderTransportMode,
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
    #[serde(default)]
    pub path: PathBuf,
    pub host: GitHost,
    pub remote: Option<String>,
    pub remote_pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    pub public: bool,
    pub default_branch: String,
    pub build_class: BuildClass,
    pub required_tags: Vec<String>,
    pub risk_tier: RiskTier,
    pub ui_globs: Vec<String>,
    pub security_globs: Vec<String>,
    pub notes: Option<String>,
}

impl RepoConfig {
    pub fn clone_url(&self) -> Option<String> {
        if let Some(url) = &self.remote_url {
            return Some(url.clone());
        }
        let pattern = self.remote_pattern.as_deref()?;
        let (owner, repo) = pattern.split_once('/')?;
        let valid_part = |part: &str| {
            !part.is_empty()
                && !part.starts_with('-')
                && !matches!(part, "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        };
        (self.host == GitHost::Github && valid_part(owner) && valid_part(repo))
            .then(|| format!("https://github.com/{pattern}.git"))
    }
}

fn valid_remote_url(value: &str) -> bool {
    // Catalog URLs are shared with the fleet. Authentication belongs to the host Git client.
    if value.contains(['?', '#', '\\'])
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    if let Some(scp) = value.strip_prefix("git@") {
        return scp.split_once(':').is_some_and(|(host, path)| {
            !host.is_empty()
                && !host.starts_with('-')
                && host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
                && !path.is_empty()
        });
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https" | "ssh")
        && !rest.starts_with('/')
        && url::Url::parse(value).is_ok_and(|url| {
            url.host_str().is_some_and(|host| !host.starts_with('-'))
                && url.password().is_none()
                && (scheme == "ssh" || url.username().is_empty())
        })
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
    #[error("invalid configuration at {field}: {message}")]
    Field {
        field: String,
        message: &'static str,
    },
}

fn invalid_field(field: impl Into<String>, message: &'static str) -> ConfigError {
    ConfigError::Field {
        field: field.into(),
        message,
    }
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
            .filter(|path| !path.as_os_str().is_empty())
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

    /// Resolve the winning rule once, before persisting the run request.
    pub fn route_builder(&self, run: &mut NewRun, explicit_cli: Option<AgentCli>) {
        let exec = &run.options.execution;
        let matched = self.builder.routes.iter().enumerate().find(|(_, rule)| {
            rule.repo.as_ref().is_none_or(|repo| repo == &run.repo)
                && rule.blueprint.is_none_or(|kind| kind == run.blueprint)
                && rule.risk_tier.is_none_or(|tier| tier == run.risk_tier)
                && rule.ui.is_none_or(|ui| ui == (exec.ui && !exec.no_ui))
        });
        run.options.builder_route = matched.map(|(index, rule)| {
            let mut rule = rule.clone();
            rule.name.get_or_insert_with(|| format!("#{}", index + 1));
            if let Some(cli) = explicit_cli {
                if rule.cli.is_some_and(|routed_cli| routed_cli != cli) {
                    rule.model = None;
                    rule.effort = None;
                    rule.repair_effort = None;
                }
                rule.cli = None;
            }
            Box::new(rule)
        });
        run.builder = explicit_cli
            .or_else(|| run.options.builder_route.as_ref().and_then(|rule| rule.cli))
            .unwrap_or(self.factory.default_builder);
    }

    pub fn resolve_builder(&self, run: &NewRun, cli: AgentCli) -> BuilderRouting {
        let exec = &run.options.execution;
        let matched = run.options.builder_route.as_ref();
        let fallback_from = (cli != run.builder).then_some(run.builder);
        let rule = matched.filter(|_| fallback_from.is_none());
        let defaults = self.builder.defaults.get(&cli);
        BuilderRouting {
            rule: matched.and_then(|rule| rule.name.clone()),
            cli,
            model: exec
                .model
                .clone()
                .or_else(|| rule.and_then(|rule| rule.model.clone()))
                .or_else(|| defaults.and_then(|defaults| defaults.model.clone())),
            effort: exec
                .effort
                .clone()
                .or_else(|| rule.and_then(|rule| rule.effort.clone()))
                .or_else(|| defaults.and_then(|defaults| defaults.effort.clone())),
            repair_effort: rule
                .filter(|_| exec.effort.is_none())
                .and_then(|rule| rule.repair_effort.clone()),
            fallback_from,
        }
    }

    pub fn parse(base: &str, local: Option<&str>) -> Result<Self, ConfigError> {
        let mut value = parse_config_layer(base)?;
        if let Some(local) = local {
            let mut overlay = parse_config_layer(local)?;
            if let Some(repos) = overlay.get_mut("repos").and_then(toml::Value::as_table_mut) {
                // Path-only overrides may refer to repos advertised later by the coordinator.
                repos.retain(|name, fields| {
                    value
                        .get("repos")
                        .and_then(|repos| repos.get(name))
                        .is_some()
                        || !fields.as_table().is_some_and(|t| {
                            t.len() == 1 && t.get("path").is_some_and(toml::Value::is_str)
                        })
                });
            }
            merge(&mut value, overlay);
        }
        let cfg: Self = value.try_into()?;
        let mut names = BTreeSet::new();
        for (index, rule) in cfg.builder.routes.iter().enumerate() {
            let invalid =
                |field, message| invalid_field(format!("builder.routes[{index}].{field}"), message);
            if let Some(name) = &rule.name
                && (!valid_host_group(name) || !names.insert(name))
            {
                return Err(invalid(
                    "name",
                    "Use a unique route name with letters, digits, periods, underscores or hyphens.",
                ));
            }
            for (field, value) in [
                ("repo", &rule.repo),
                ("model", &rule.model),
                ("effort", &rule.effort),
                ("repair_effort", &rule.repair_effort),
            ] {
                if value.as_deref().is_some_and(invalid_cli_value) {
                    return Err(invalid(
                        field,
                        "Use a nonempty value without leading hyphens, surrounding whitespace or control characters.",
                    ));
                }
            }
        }
        if cfg.builder.defaults.values().any(|settings| {
            [&settings.model, &settings.effort]
                .into_iter()
                .any(|value| value.as_deref().is_some_and(invalid_cli_value))
        }) {
            return Err(invalid_field("builder", "Invalid builder model or effort."));
        }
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
            return Err(invalid_field(
                "factory",
                "Worktree retention hours must be positive.",
            ));
        }
        if f.heartbeat_interval_sec == 0 || f.heartbeat_interval_sec >= f.lease_ttl_sec {
            return Err(invalid_field(
                "factory.heartbeat_interval_sec",
                "Heartbeat must be positive and shorter than the lease.",
            ));
        }
        if cfg.review.default_timeout_sec == 0 {
            return Err(invalid_field(
                "review.default_timeout_sec",
                "Reviewer timeout must be positive.",
            ));
        }
        if !(1..=100).contains(&f.scheduling.max_mem_usage_pct)
            || f.scheduling.min_free_disk_pct > 100
        {
            return Err(invalid_field(
                "factory.scheduling",
                "Memory limit must be 1–100% and free disk minimum must be 0–100%.",
            ));
        }
        if f.default_concurrency == 0 || f.cargo_build_jobs == 0 {
            return Err(invalid_field(
                "factory",
                "Worker concurrency and build jobs must be positive.",
            ));
        }
        for group in f.scheduling.host_groups.keys() {
            if !valid_host_group(group) {
                return Err(invalid_field(
                    "factory.scheduling.host_groups",
                    "Invalid host group name.",
                ));
            }
        }
        for (name, device) in &cfg.fleet.devices {
            if !valid_worker_id(name) {
                return Err(invalid_field("fleet.devices", "Invalid fleet device ID."));
            }
            if device.max_concurrency == 0 {
                return Err(invalid_field(
                    "fleet.devices.*.max_concurrency",
                    "Worker concurrency must be positive.",
                ));
            }
            if device
                .host_group
                .as_deref()
                .is_some_and(|group| !valid_host_group(group))
            {
                return Err(invalid_field(
                    "fleet.devices.*.host_group",
                    "Invalid host group name.",
                ));
            }
            if !valid_capability_tags(&device.tags) {
                return Err(invalid_field(
                    "fleet.devices.*.tags",
                    "Invalid capability tags.",
                ));
            }
        }
        let mut names = BTreeSet::new();
        for (name, repo) in &cfg.repos {
            if !names.insert(name.to_ascii_lowercase()) {
                return Err(ConfigError::Invalid(format!("ambiguous repo name {name}")));
            }
            if repo
                .remote_url
                .as_deref()
                .is_some_and(|url| !valid_remote_url(url))
            {
                return Err(invalid_field(
                    "repos.*.remote_url",
                    "Expected an HTTP(S), SSH or git@ clone URL without embedded credentials.",
                ));
            }
            if !valid_capability_tags(&repo.required_tags) {
                return Err(invalid_field(
                    "repos.*.required_tags",
                    "Invalid capability tags.",
                ));
            }
            crate::compile_globs(repo.ui_globs.iter().chain(&repo.security_globs)).map_err(
                |_| {
                    invalid_field(
                        "repos.*.ui_globs / security_globs",
                        "Invalid repository glob.",
                    )
                },
            )?;
        }
        Ok(cfg)
    }
}

fn invalid_cli_value(value: &str) -> bool {
    value.is_empty()
        || value.len() > 256
        || value.trim() != value
        || value.starts_with('-')
        || value.chars().any(char::is_control)
}

pub fn valid_worker_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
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
    fn repo_clone_sources_and_optional_path() {
        let base = include_str!("../../../factory.toml").replace("path = \".\"", "");
        let cfg = FactoryConfig::parse_at(
            Path::new("fixture-root"),
            &base,
            Some("[repos.future]\npath = 'checkout'"),
        )
        .unwrap();
        assert!(!cfg.repos.contains_key("future"));
        let mut repo = cfg.repos["factory"].clone();
        assert!(repo.path.as_os_str().is_empty());
        assert_eq!(
            repo.clone_url().as_deref(),
            Some("https://github.com/imsobluu/factory.git")
        );
        for pattern in [
            "owner",
            "-owner/repo",
            "owner/re po",
            "../repo",
            "owner/",
            "/repo",
            "owner/repo/sub",
        ] {
            repo.remote_pattern = Some(pattern.into());
            assert!(repo.clone_url().is_none(), "{pattern}");
        }
        repo.remote_pattern = Some("group/repo".into());
        repo.host = GitHost::Gitlab;
        assert!(repo.clone_url().is_none());
        for url in [
            "https://git.example/group/repo.git",
            "http://git.example/repo",
            "ssh://git@git.example:2222/repo",
            "git@git.example:group/repo",
        ] {
            let overlay = format!("[repos.factory]\nhost = 'gitlab'\nremote_url = '{url}'");
            let cfg = FactoryConfig::parse(&base, Some(&overlay)).unwrap();
            assert_eq!(cfg.repos["factory"].clone_url().as_deref(), Some(url));
        }
        for url in [
            "",
            " ",
            "-option",
            "file:///fixture",
            "ftp://git.example/repo",
            "https://",
            "git@host",
            "https://user:fixture@git.example/repo",
        ] {
            let overlay = format!("[repos.factory]\nremote_url = '{url}'");
            assert!(
                FactoryConfig::parse(&base, Some(&overlay)).is_err(),
                "{url}"
            );
        }
    }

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
        let codex = &cfg.builder.defaults[&AgentCli::Codex];
        assert_eq!(codex.model.as_deref(), Some("gpt-fixture"));
        assert_eq!(codex.effort.as_deref(), Some("high"));
        let claude = &cfg.builder.defaults[&AgentCli::Claude];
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
        let builder = &config.builder.defaults[&cli];
        assert_eq!(builder.model.as_deref(), Some("gemini-fixture"));
        assert_eq!(builder.effort.as_deref(), Some("high"));
        let shared = config.catalog_toml().unwrap();
        let config = FactoryConfig::parse(&shared, Some("[builder.agy]\neffort = 'low'")).unwrap();
        assert_eq!(
            config.builder.defaults[&cli].model.as_deref(),
            Some("gemini-fixture")
        );
        assert_eq!(config.builder.defaults[&cli].effort.as_deref(), Some("low"));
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
        let codex = &round_trip.builder.defaults[&AgentCli::Codex];
        assert_eq!(codex.model.as_deref(), Some("gpt-fixture"));
        assert_eq!(codex.effort.as_deref(), Some("medium"));
        assert_eq!(
            effective.builder.defaults[&AgentCli::Codex]
                .model
                .as_deref(),
            Some("local-fixture")
        );
    }

    #[test]
    fn builder_routes_match_all_fields_and_resolve_each_setting_in_order() {
        let config = FactoryConfig::parse(
            include_str!("../../../factory.toml"),
            Some(
                r#"
                [builder.claude]
                model = 'claude-default'
                effort = 'medium'
                [builder.antigravity]
                model = 'gemini-default'
                effort = 'medium'
                [[builder.routes]]
                name = 'design'
                repo = 'fixture'
                blueprint = 'feature'
                risk_tier = 't1'
                ui = true
                cli = 'claude'
                model = 'claude-design'
                effort = 'low'
                repair_effort = 'high'
                [[builder.routes]]
                cli = 'codex'
                effort = 'low'
            "#,
            ),
        )
        .unwrap();
        let mut run = NewRun::new(
            "fixture",
            "task",
            BlueprintKind::Feature,
            RiskTier::T1,
            AgentCli::Codex,
        );
        run.options.execution.ui = true;
        config.route_builder(&mut run, None);
        let routing = config.resolve_builder(&run, run.builder);
        assert_eq!(routing.rule.as_deref(), Some("design"));
        assert_eq!(routing.cli, AgentCli::Claude);
        assert_eq!(routing.model.as_deref(), Some("claude-design"));
        assert_eq!(routing.effort.as_deref(), Some("low"));
        assert_eq!(routing.repair_effort.as_deref(), Some("high"));

        config.route_builder(&mut run, Some(AgentCli::Claude));
        assert_eq!(config.resolve_builder(&run, run.builder), routing);

        config.route_builder(&mut run, Some(AgentCli::Antigravity));
        let routing = config.resolve_builder(&run, run.builder);
        assert_eq!(routing.rule.as_deref(), Some("design"));
        assert_eq!(routing.cli, AgentCli::Antigravity);
        assert_eq!(routing.model.as_deref(), Some("gemini-default"));
        assert_eq!(routing.effort.as_deref(), Some("medium"));
        assert_eq!(routing.repair_effort, None);

        run.options.execution.model = Some("explicit-model".into());
        run.options.execution.effort = Some("low".into());
        config.route_builder(&mut run, Some(AgentCli::Antigravity));
        let routing = config.resolve_builder(&run, run.builder);
        assert_eq!(routing.cli, AgentCli::Antigravity);
        assert_eq!(routing.model.as_deref(), Some("explicit-model"));
        assert_eq!(routing.effort_for(RunPhase::Repairing), Some("low"));
        assert_eq!(routing.repair_effort, None);

        run.options.execution.model = None;
        run.options.execution.effort = None;
        for mismatch in [
            NewRun {
                repo: "other".into(),
                ..run.clone()
            },
            NewRun {
                blueprint: BlueprintKind::Compact,
                ..run.clone()
            },
            NewRun {
                risk_tier: RiskTier::T2,
                ..run.clone()
            },
            {
                let mut no_ui = run.clone();
                no_ui.options.execution.ui = false;
                no_ui
            },
        ] {
            let mut run = mismatch;
            config.route_builder(&mut run, None);
            let routing = config.resolve_builder(&run, run.builder);
            assert_eq!(routing.rule.as_deref(), Some("#2"));
            assert_eq!(routing.cli, AgentCli::Codex);
            assert_eq!(routing.model, None);
            assert_eq!(routing.effort.as_deref(), Some("low"));
        }
    }

    #[test]
    fn builder_routes_round_trip_as_an_ordered_array_with_local_replacement() {
        let base = concat!(
            include_str!("../../../factory.toml"),
            r#"
            [builder.codex]
            model = 'codex-default'
            [[builder.routes]]
            name = 'specific'
            blueprint = 'compact'
            cli = 'agy'
            [[builder.routes]]
            name = 'general'
            effort = 'medium'
        "#
        );
        let shared = FactoryConfig::parse(base, None).unwrap();
        let catalog = shared.catalog_toml().unwrap();
        let round_trip = FactoryConfig::parse(&catalog, None).unwrap();
        assert_eq!(round_trip.builder.routes, shared.builder.routes);
        assert_eq!(
            round_trip.builder.routes[0].cli,
            Some(AgentCli::Antigravity)
        );
        assert_eq!(
            round_trip.builder.routes[1].name.as_deref(),
            Some("general")
        );
        let local = FactoryConfig::parse(&catalog, Some("[builder]\nroutes = []")).unwrap();
        assert!(local.builder.routes.is_empty());
        assert_eq!(
            local.builder.defaults[&AgentCli::Codex].model.as_deref(),
            Some("codex-default")
        );
    }

    #[test]
    fn builder_routes_reject_invalid_fields_and_duplicate_names() {
        let base = include_str!("../../../factory.toml");
        for local in [
            "[[builder.routes]]\ncli = 'unknown'",
            "[[builder.routes]]\nblueprint = 'unknown'",
            "[[builder.routes]]\nrisk_tier = 't3'",
            "[[builder.routes]]\nui = 'true'",
            "[[builder.routes]]\nrpeo = 'fixture'",
            "[[builder.routes]]\nmodel = ' '",
            "[[builder.routes]]\neffort = '--invalid'",
            "[[builder.routes]]\nrepair_effort = \"high\\nlow\"",
            "[[builder.routes]]\nname = ''",
            "[[builder.routes]]\nname = 'fixture'\n[[builder.routes]]\nname = 'fixture'",
            "[builder.unknown]\nmodel = 'fixture'",
        ] {
            assert!(FactoryConfig::parse(base, Some(local)).is_err(), "{local}");
        }
    }
}
