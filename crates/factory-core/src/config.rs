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
    pub proxy: ProxyConfig,
    #[serde(default, skip_serializing_if = "PricingConfig::is_empty")]
    pub pricing: PricingConfig,
    pub server: ServerConfig,
    pub review: ReviewConfig,
    pub fleet: FleetConfig,
    pub repos: BTreeMap<String, RepoConfig>,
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
    #[serde(default, skip_serializing_if = "SchedulingConfig::is_default")]
    pub scheduling: SchedulingConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SchedulingConfig {
    pub max_mem_usage_pct: u8,
    pub min_free_disk_pct: u8,
}

impl Default for SchedulingConfig {
    fn default() -> Self {
        Self {
            max_mem_usage_pct: 85,
            min_free_disk_pct: 10,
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
        Ok(cfg)
    }

    pub fn catalog_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string(self)?)
    }

    pub fn parse(base: &str, local: Option<&str>) -> Result<Self, ConfigError> {
        let mut value: toml::Value = toml::from_str(base)?;
        if let Some(local) = local {
            merge(&mut value, toml::from_str(local)?);
        }
        let cfg: Self = value.try_into()?;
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
        for (name, device) in &cfg.fleet.devices {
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
