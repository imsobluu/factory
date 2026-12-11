//! Host credential scrubbing and the default fail-closed filesystem policy.
use factory_core::{
    AgentCli, SandboxError, SandboxMode, SandboxNetwork, SandboxPolicy, SandboxSpec,
};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

const SENSITIVE_EXACT: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GITLAB_TOKEN",
    "GL_TOKEN",
    "NPM_TOKEN",
    "PYPI_API_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "DATABASE_URL",
    "POSTGRES_URL",
    "REDIS_URL",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "SLACK_TOKEN",
    "SLACK_BOT_TOKEN",
    "SSH_AUTH_SOCK",
];

/// True when an environment variable name looks like a host credential.
pub fn is_sensitive_env_key(key: &str) -> bool {
    let k = key.to_ascii_uppercase();
    SENSITIVE_EXACT.contains(&k.as_str())
        || k.starts_with("OPENAI_API_KEY_")
        || k.starts_with("ANTHROPIC_API_KEY_")
        || k.contains("_SECRET")
        || k.starts_with("AWS_SECRET")
        || ["_PRIVATE_KEY", "_PASSWORD", "_API_KEY", "_TOKEN", "_COOKIE"]
            .iter()
            .any(|s| k.ends_with(s))
}

/// Drop host credentials from `base_env`, keep `preserve_keys` verbatim, then overlay `extra_env`
/// (which is trusted, e.g. the proxy nonce and base URLs).
pub fn sanitize_env<K, V>(
    base_env: impl IntoIterator<Item = (K, V)>,
    preserve_keys: &[&str],
    extra_env: &BTreeMap<String, String>,
) -> BTreeMap<String, String>
where
    K: Into<String>,
    V: Into<String>,
{
    let mut out: BTreeMap<String, String> = base_env
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .filter(|(k, _)| preserve_keys.contains(&k.as_str()) || !is_sensitive_env_key(k))
        .collect();
    out.extend(extra_env.iter().map(|(k, v)| (k.clone(), v.clone())));
    out
}

/// Sanitized copy of the current process environment (non-UTF-8 entries are dropped).
pub fn sanitized_host_env() -> BTreeMap<String, String> {
    let vars = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    #[cfg(windows)]
    let vars = vars.map(|(key, value)| (key.to_uppercase(), value));
    sanitize_env(vars, &[], &BTreeMap::new())
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Scope the official CLI's cached login to its own strict, direct turn.
pub fn configure_antigravity(
    spec: &mut SandboxSpec,
    env: &mut BTreeMap<String, String>,
) -> Result<(), SandboxError> {
    if spec.policy.mode != SandboxMode::Strict {
        return Err(SandboxError::Policy(
            "Antigravity requires a strict sandbox".into(),
        ));
    }
    let profile_overrides = ["CODEX_HOME", "CLAUDE_CONFIG_DIR"]
        .into_iter()
        .flat_map(|key| {
            env_path(key)
                .into_iter()
                .chain(env.get(key).map(PathBuf::from))
        })
        .collect::<Vec<_>>();
    env.retain(|key, _| {
        matches!(
            key.as_str(),
            "PATH"
                | "HOME"
                | "USERPROFILE"
                | "SystemRoot"
                | "PATHEXT"
                | "TMPDIR"
                | "TMP"
                | "TEMP"
                | "LANG"
                | "LC_ALL"
                | "USER"
                | "CARGO_TERM_COLOR"
                | "CARGO_BUILD_JOBS"
                | "FACTORY_PORT_BASE"
        )
    });
    if let Some(path) = env.get_mut("PATH") {
        let outside_worktree = std::env::split_paths(path.as_str()).filter(|dir| {
            dir.is_absolute()
                && !dir.starts_with(&spec.worktree)
                && !dir
                    .canonicalize()
                    .is_ok_and(|real| real.starts_with(&spec.worktree))
        });
        *path = std::env::join_paths(outside_worktree)
            .ok()
            .and_then(|path| path.into_string().ok())
            .filter(|path| !path.is_empty())
            .ok_or_else(|| SandboxError::Policy("Antigravity requires a host PATH".into()))?;
    }
    spec.policy.network = SandboxNetwork::AllowOutbound;
    let Some(home) = env.get(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) else {
        return Ok(());
    };
    let home = Path::new(home).canonicalize().map_err(SandboxError::Io)?;
    let google = home.join(".gemini");
    let profile = google.join("antigravity-cli");
    let gemini_config = google.join("config");
    let settings = profile.join("settings.json");
    let mut foreign_profiles = [".codex", ".claude", ".claude.json"]
        .map(|dir| home.join(dir))
        .to_vec();
    foreign_profiles.extend(
        profile_overrides
            .into_iter()
            .filter(|path| path.is_absolute()),
    );
    let resolved: Vec<_> = foreign_profiles
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    foreign_profiles.extend(resolved);
    let foreign = |path: &PathBuf| {
        let real = path.canonicalize();
        foreign_profiles.iter().any(|profile| {
            path.starts_with(profile) || real.as_ref().is_ok_and(|p| p.starts_with(profile))
        })
    };
    if foreign(&spec.worktree) {
        return Err(SandboxError::Policy(
            "Antigravity worktree overlaps another provider profile".into(),
        ));
    }
    spec.policy.writable.retain(|path| !foreign(path));
    spec.policy.readable.retain(|path| !foreign(path));
    // bwrap could otherwise rebind a protected config file under a masked profile.
    spec.policy.deny_read.extend(
        spec.policy
            .deny_write
            .iter()
            .filter(|path| foreign(path))
            .cloned(),
    );
    let profile_real = profile.canonicalize().ok();
    let profile_is_local = profile.symlink_metadata().map_or(true, |meta| {
        meta.is_dir()
            && profile_real
                .as_ref()
                .is_some_and(|real| real.starts_with(&home))
    });
    let allow_profile = profile_is_local && !foreign(&profile);
    let gemini_config_real = gemini_config.canonicalize().ok();
    let gemini_config_is_local = gemini_config.symlink_metadata().map_or(true, |meta| {
        meta.is_dir()
            && gemini_config_real
                .as_ref()
                .is_some_and(|real| real.starts_with(&home))
    });
    let allow_gemini_config = gemini_config_is_local && !foreign(&gemini_config);
    let config_dir = home.join(".config/antigravity");
    let config_dir_is_local = config_dir.symlink_metadata().map_or(true, |meta| {
        meta.is_dir()
            && config_dir
                .canonicalize()
                .ok()
                .is_some_and(|real| real.starts_with(&home))
    });
    let allow_config_dir = config_dir_is_local && !foreign(&config_dir);
    spec.policy.deny_read.extend(foreign_profiles);
    // agy needs read/write access to its own CLI state directory (logs, cache, DB,
    // and Linux file-based token storage) and read-only access to ~/.gemini/config
    // (auth/user settings in agy >= 1.5), while keeping settings.json read-only and
    // sibling ~/.gemini directories denied.
    spec.policy.deny_read.retain(|path| {
        path != &profile
            && profile_real.as_ref().is_none_or(|real| path != real)
            && path != &gemini_config
            && gemini_config_real.as_ref().is_none_or(|real| path != real)
    });
    if allow_profile {
        spec.policy.readable.push(profile.clone());
        spec.policy.writable.push(profile.clone());
    }
    if allow_gemini_config {
        spec.policy.readable.push(gemini_config.clone());
        spec.policy.deny_write.push(gemini_config);
    }
    if allow_config_dir {
        spec.policy.readable.push(config_dir.clone());
        spec.policy.writable.push(config_dir);
    }
    let settings_are_local = settings.symlink_metadata().is_ok_and(|meta| {
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
            return false;
        }
        meta.is_file() && settings.canonicalize().ok().as_ref() == Some(&settings)
    });
    if settings_are_local
        && !spec.policy.deny_read.iter().any(|path| {
            let path = path.canonicalize().unwrap_or_else(|_| path.clone());
            path != profile && settings.starts_with(&path)
        })
    {
        spec.policy.readable.push(settings.clone());
        spec.policy.deny_write.push(settings);
    }
    spec.policy.deny_read.push(google);
    Ok(())
}

/// Synthetic `SSH_CONNECTION` value matching T3 Code Nightly `antigravityAuthSupport.ts` so `agy`
/// uses file-based token storage inside `GEMINI_HOME` instead of macOS Keychain or ambient `~/.gemini`.
pub const ANTIGRAVITY_SYNTHETIC_SSH_CONNECTION: &str = "127.0.0.1 1 127.0.0.1 22";

const AMBIENT_DENY_READ_REL: &[&str] = &[
    ".codex",
    ".claude",
    ".claude.json",
    ".gemini",
    ".config/antigravity",
    ".ssh",
    ".aws",
    ".gnupg",
    ".config/gh",
    ".config/glab-cli",
    ".config/gcloud",
    ".kube",
    ".netrc",
    ".npmrc",
    ".git-credentials",
    ".docker/config.json",
    ".cargo/credentials",
    ".cargo/credentials.toml",
];

/// Configuration for a Coordinator-managed ephemeral OAuth sandbox turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedOAuthSandboxConfig {
    /// Target CLI provider (`Codex`, `Claude`, or `Antigravity`).
    pub provider: AgentCli,
    /// Per-turn ephemeral profile directory (must be an existing, real, non-symlink directory).
    pub ephemeral_dir: PathBuf,
    /// Optional worker-owned private (`0o700`) Unix socket directory for the Codex token broker.
    /// Mounted read-only + write-denied so `factory __broker-token <sock>` can connect to the
    /// `0o600` socket without modifying the directory. Only valid for `AgentCli::Codex`.
    pub broker_socket_dir: Option<PathBuf>,
    /// When `true`, `ephemeral_dir` is mounted read-only + write-denied instead of writable scratch.
    pub read_only_profile: bool,
}

impl ManagedOAuthSandboxConfig {
    /// Codex managed OAuth turn with writable ephemeral `CODEX_HOME` (and `deny_write` on
    /// `config.toml`, `rules`, `hooks`) plus an optional read-only broker Unix socket directory.
    pub fn codex(ephemeral_dir: impl Into<PathBuf>, broker_socket_dir: Option<PathBuf>) -> Self {
        Self {
            provider: AgentCli::Codex,
            ephemeral_dir: ephemeral_dir.into(),
            broker_socket_dir,
            read_only_profile: false,
        }
    }

    /// Claude managed OAuth turn with writable ephemeral `CLAUDE_CONFIG_DIR` and `deny_write`
    /// on `settings.json`, `settings.local.json`, `hooks`, and `commands`.
    pub fn claude(ephemeral_dir: impl Into<PathBuf>) -> Self {
        Self {
            provider: AgentCli::Claude,
            ephemeral_dir: ephemeral_dir.into(),
            broker_socket_dir: None,
            read_only_profile: false,
        }
    }

    /// Claude managed OAuth turn with a strictly read-only ephemeral `CLAUDE_CONFIG_DIR`.
    pub fn claude_read_only(ephemeral_dir: impl Into<PathBuf>) -> Self {
        Self {
            provider: AgentCli::Claude,
            ephemeral_dir: ephemeral_dir.into(),
            broker_socket_dir: None,
            read_only_profile: true,
        }
    }

    /// Antigravity managed OAuth turn with writable ephemeral `GEMINI_HOME`,
    /// `AGY_ACP_FORCE_FILE_STORAGE=1`, synthetic `SSH_CONNECTION`, and `deny_write` on `settings.json`.
    pub fn antigravity(ephemeral_dir: impl Into<PathBuf>) -> Self {
        Self {
            provider: AgentCli::Antigravity,
            ephemeral_dir: ephemeral_dir.into(),
            broker_socket_dir: None,
            read_only_profile: false,
        }
    }

    /// Override whether `ephemeral_dir` is mounted read-only instead of writable scratch.
    pub fn with_read_only_profile(mut self, read_only: bool) -> Self {
        self.read_only_profile = read_only;
        self
    }
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || a.canonicalize().ok().is_some_and(|real| real == b)
}

/// Fail-closed check that `path` is an existing, absolute, real (non-symlink) directory.
fn validate_real_dir(path: &Path, label: &str) -> Result<PathBuf, SandboxError> {
    if !path.is_absolute() {
        return Err(SandboxError::Policy(format!(
            "{label} must be an absolute path: {}",
            path.display()
        )));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(SandboxError::Policy(format!(
            "{label} must not contain '..': {}",
            path.display()
        )));
    }
    // Strip trailing slashes without following symlinks so POSIX `lstat` inspects the link itself.
    let normalized: PathBuf = path.components().collect();
    let meta = std::fs::symlink_metadata(&normalized).map_err(|err| {
        SandboxError::Policy(format!(
            "{label} is not accessible ({}): {err}",
            normalized.display()
        ))
    })?;
    if meta.file_type().is_symlink() {
        return Err(SandboxError::Policy(format!(
            "{label} must not be a symlink: {}",
            normalized.display()
        )));
    }
    if !meta.is_dir() {
        return Err(SandboxError::Policy(format!(
            "{label} must be a directory: {}",
            normalized.display()
        )));
    }
    let canonical = normalized.canonicalize().map_err(SandboxError::Io)?;
    if !canonical.is_dir() {
        return Err(SandboxError::Policy(format!(
            "{label} must resolve to a directory: {}",
            canonical.display()
        )));
    }
    Ok(canonical)
}

/// If `path` already exists inside an ephemeral profile dir, require it to be a regular,
/// non-symlink, single-link file so symlinks/hardlinks cannot escape into ambient host state.
fn validate_optional_regular_file(path: &Path, label: &str) -> Result<(), SandboxError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(SandboxError::Policy(format!(
                    "{label} must be a regular non-symlink file: {}",
                    path.display()
                )));
            }
            #[cfg(unix)]
            if std::os::unix::fs::MetadataExt::nlink(&meta) != 1 {
                return Err(SandboxError::Policy(format!(
                    "{label} must not be hard-linked: {}",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(SandboxError::Io(err)),
    }
}

/// Fail-closed sandbox + environment isolation for Coordinator-managed ephemeral OAuth turns
/// across Codex, Claude, and Antigravity.
pub fn configure_managed_oauth(
    spec: &mut SandboxSpec,
    env: &mut BTreeMap<String, String>,
    cfg: ManagedOAuthSandboxConfig,
) -> Result<(), SandboxError> {
    if spec.policy.mode != SandboxMode::Strict {
        return Err(SandboxError::Policy(
            "managed OAuth turns require a strict sandbox".into(),
        ));
    }
    if cfg.broker_socket_dir.is_some() && cfg.provider != AgentCli::Codex {
        return Err(SandboxError::Policy(
            "broker_socket_dir is only supported for Codex managed OAuth".into(),
        ));
    }

    let ephemeral_real = validate_real_dir(&cfg.ephemeral_dir, "ephemeral OAuth profile dir")?;
    let ephemeral_str = ephemeral_real
        .to_str()
        .ok_or_else(|| {
            SandboxError::Policy(format!(
                "non-UTF-8 ephemeral OAuth profile dir: {}",
                ephemeral_real.display()
            ))
        })?
        .to_owned();
    let broker_socket_real = match &cfg.broker_socket_dir {
        Some(dir) => {
            let real = validate_real_dir(dir, "Codex broker socket dir")?;
            if paths_overlap(&ephemeral_real, &real) {
                return Err(SandboxError::Policy(
                    "Codex broker socket dir must not overlap ephemeral_dir".into(),
                ));
            }
            Some(real)
        }
        None => None,
    };

    let worktree_real = spec
        .worktree
        .canonicalize()
        .unwrap_or_else(|_| spec.worktree.clone());
    if paths_overlap(&ephemeral_real, &spec.worktree)
        || paths_overlap(&ephemeral_real, &worktree_real)
    {
        return Err(SandboxError::Policy(
            "ephemeral OAuth profile dir must not overlap the worktree".into(),
        ));
    }
    if let Some(sock_real) = &broker_socket_real
        && (paths_overlap(sock_real, &spec.worktree) || paths_overlap(sock_real, &worktree_real))
    {
        return Err(SandboxError::Policy(
            "Codex broker socket dir must not overlap the worktree".into(),
        ));
    }

    // Collect candidate home roots from both the turn env and the host process so ambient host
    // credentials cannot leak even if `HOME` was overridden for the turn.
    let home_key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let mut home_roots = Vec::new();
    if let Some(env_home) = env.get(home_key) {
        let home_path = PathBuf::from(env_home);
        if !home_path.is_absolute() {
            return Err(SandboxError::Policy(format!(
                "{home_key} must be an absolute path: {env_home}"
            )));
        }
        if let Ok(real) = home_path.canonicalize() {
            push_unique(&mut home_roots, real);
        }
        push_unique(&mut home_roots, home_path);
    }
    if let Some(host_home) = std::env::home_dir().filter(|p| p.is_absolute()) {
        if let Ok(real) = host_home.canonicalize() {
            push_unique(&mut home_roots, real);
        }
        push_unique(&mut home_roots, host_home);
    }

    for home in &home_roots {
        if home.starts_with(&ephemeral_real) {
            return Err(SandboxError::Policy(
                "ephemeral OAuth profile dir must not contain the home directory".into(),
            ));
        }
        if let Some(sock_real) = &broker_socket_real
            && home.starts_with(sock_real)
        {
            return Err(SandboxError::Policy(
                "Codex broker socket dir must not contain the home directory".into(),
            ));
        }
    }

    // Collect ambient host credential/profile paths BEFORE scrubbing `env`.
    let mut ambient_denied = Vec::new();
    for home in &home_roots {
        for rel in AMBIENT_DENY_READ_REL {
            push_unique(&mut ambient_denied, home.join(rel));
        }
    }
    for xdg in env_path("XDG_CONFIG_HOME")
        .into_iter()
        .chain(env.get("XDG_CONFIG_HOME").map(PathBuf::from))
        .filter(|p| p.is_absolute())
    {
        for rel in ["antigravity", "gh", "glab-cli", "gcloud"] {
            push_unique(&mut ambient_denied, xdg.join(rel));
        }
    }
    let own_profile_key = match cfg.provider {
        AgentCli::Codex => "CODEX_HOME",
        AgentCli::Claude => "CLAUDE_CONFIG_DIR",
        AgentCli::Antigravity => "GEMINI_HOME",
    };
    for key in ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "GEMINI_HOME"] {
        if let Some(host_override) = env_path(key).filter(|p| p.is_absolute()) {
            push_unique(&mut ambient_denied, host_override);
        }
        if let Some(turn_override) = env
            .get(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            let is_own_ephemeral =
                key == own_profile_key && same_path(&turn_override, &ephemeral_real);
            if !is_own_ephemeral {
                push_unique(&mut ambient_denied, turn_override);
            }
        }
    }
    let canonical_ambient: Vec<PathBuf> = ambient_denied
        .iter()
        .filter_map(|p| p.canonicalize().ok())
        .collect();
    for path in canonical_ambient {
        push_unique(&mut ambient_denied, path);
    }

    let overlaps_ambient = |target: &Path| {
        let target_real = target.canonicalize().ok();
        ambient_denied.iter().any(|denied| {
            paths_overlap(target, denied)
                || target_real
                    .as_ref()
                    .is_some_and(|real| paths_overlap(real, denied))
        })
    };
    if overlaps_ambient(&spec.worktree) {
        return Err(SandboxError::Policy(
            "worktree overlaps an ambient provider profile or credential path".into(),
        ));
    }
    if overlaps_ambient(&ephemeral_real) {
        return Err(SandboxError::Policy(
            "ephemeral OAuth profile dir overlaps an ambient credential or profile path".into(),
        ));
    }
    if let Some(sock_real) = &broker_socket_real
        && overlaps_ambient(sock_real)
    {
        return Err(SandboxError::Policy(
            "Codex broker socket dir overlaps an ambient credential or profile path".into(),
        ));
    }

    // Refuse to place ephemeral profile or broker socket dirs inside existing `deny_read` roots
    // (such as holdouts, `state/`, or `runs/`).
    let overlaps_existing_deny = |target: &Path| {
        spec.policy.deny_read.iter().any(|denied| {
            paths_overlap(target, denied)
                || denied
                    .canonicalize()
                    .ok()
                    .is_some_and(|real| paths_overlap(target, &real))
        })
    };
    if overlaps_existing_deny(&ephemeral_real) {
        return Err(SandboxError::Policy(
            "ephemeral OAuth profile dir overlaps a denied read path".into(),
        ));
    }
    if let Some(sock_real) = &broker_socket_real
        && overlaps_existing_deny(sock_real)
    {
        return Err(SandboxError::Policy(
            "Codex broker socket dir overlaps a denied read path".into(),
        ));
    }

    // Validate pre-materialized credential/config files inside `ephemeral_real`.
    match cfg.provider {
        AgentCli::Codex => {
            validate_optional_regular_file(
                &ephemeral_real.join("config.toml"),
                "Codex config.toml",
            )?;
            validate_optional_regular_file(&ephemeral_real.join("auth.json"), "Codex auth.json")?;
        }
        AgentCli::Claude => {
            validate_optional_regular_file(
                &ephemeral_real.join(".credentials.json"),
                "Claude .credentials.json",
            )?;
            validate_optional_regular_file(
                &ephemeral_real.join("settings.json"),
                "Claude settings.json",
            )?;
            validate_optional_regular_file(
                &ephemeral_real.join("settings.local.json"),
                "Claude settings.local.json",
            )?;
        }
        AgentCli::Antigravity => {
            validate_optional_regular_file(
                &ephemeral_real.join("settings.json"),
                "Antigravity settings.json",
            )?;
            validate_optional_regular_file(
                &ephemeral_real
                    .join("antigravity-acp")
                    .join("antigravity-oauth-token"),
                "Antigravity OAuth token file",
            )?;
        }
    }

    // Strict env allowlist: drops all ambient API keys, proxy nonces, MCP URLs, OAuth tokens,
    // competing provider base URLs/profile overrides, SSH_AUTH_SOCK, and XDG_* overrides.
    env.retain(|key, _| {
        matches!(
            key.as_str(),
            "PATH"
                | "HOME"
                | "USERPROFILE"
                | "SystemRoot"
                | "SYSTEMROOT"
                | "PATHEXT"
                | "TMPDIR"
                | "TMP"
                | "TEMP"
                | "LANG"
                | "LC_ALL"
                | "USER"
                | "CARGO_TERM_COLOR"
                | "CARGO_BUILD_JOBS"
                | "RUSTC_WRAPPER"
                | "FACTORY_PORT_BASE"
        )
    });
    if let Some(path) = env.get_mut("PATH") {
        let outside_worktree = std::env::split_paths(path.as_str()).filter(|dir| {
            dir.is_absolute()
                && !dir.starts_with(&spec.worktree)
                && !dir.starts_with(&worktree_real)
                && !dir.canonicalize().is_ok_and(|real| {
                    real.starts_with(&spec.worktree) || real.starts_with(&worktree_real)
                })
        });
        *path = std::env::join_paths(outside_worktree)
            .ok()
            .and_then(|joined| joined.into_string().ok())
            .filter(|joined| !joined.is_empty())
            .ok_or_else(|| {
                SandboxError::Policy(
                    "managed OAuth turn requires a non-empty host PATH outside the worktree".into(),
                )
            })?;
    }

    // Scrub ambient profiles from writable/readable/deny_write and deny reads to every ambient root.
    let inside_ambient = |path: &PathBuf| {
        let real = path.canonicalize().ok();
        ambient_denied.iter().any(|denied| {
            path.starts_with(denied)
                || real
                    .as_ref()
                    .is_some_and(|resolved| resolved.starts_with(denied))
        })
    };
    spec.policy.writable.retain(|path| !inside_ambient(path));
    spec.policy.readable.retain(|path| !inside_ambient(path));
    let mut moved_deny_write = Vec::new();
    spec.policy.deny_write.retain(|path| {
        if inside_ambient(path) {
            moved_deny_write.push(path.clone());
            false
        } else {
            true
        }
    });
    for path in moved_deny_write {
        push_unique(&mut spec.policy.deny_read, path);
    }
    for path in ambient_denied {
        push_unique(&mut spec.policy.deny_read, path);
    }

    // Configure provider-specific ephemeral profile isolation and outbound HTTPS network access.
    spec.policy.network = SandboxNetwork::AllowOutbound;
    push_unique(&mut spec.policy.readable, ephemeral_real.clone());
    if cfg.read_only_profile {
        spec.policy
            .writable
            .retain(|path| !same_path(path, &ephemeral_real));
        push_unique(&mut spec.policy.deny_write, ephemeral_real.clone());
    } else {
        push_unique(&mut spec.policy.writable, ephemeral_real.clone());
    }

    match cfg.provider {
        AgentCli::Codex => {
            env.insert("CODEX_HOME".into(), ephemeral_str);
            if !cfg.read_only_profile {
                for protected in ["config.toml", "rules", "hooks"] {
                    push_unique(&mut spec.policy.deny_write, ephemeral_real.join(protected));
                }
            }
            if let Some(sock_real) = broker_socket_real {
                spec.policy
                    .writable
                    .retain(|path| !same_path(path, &sock_real));
                push_unique(&mut spec.policy.readable, sock_real.clone());
                push_unique(&mut spec.policy.deny_write, sock_real);
            }
        }
        AgentCli::Claude => {
            env.insert("CLAUDE_CONFIG_DIR".into(), ephemeral_str);
            if !cfg.read_only_profile {
                for protected in ["settings.json", "settings.local.json", "hooks", "commands"] {
                    push_unique(&mut spec.policy.deny_write, ephemeral_real.join(protected));
                }
            }
        }
        AgentCli::Antigravity => {
            env.insert("GEMINI_HOME".into(), ephemeral_str);
            env.insert("AGY_ACP_FORCE_FILE_STORAGE".into(), "1".into());
            env.insert(
                "SSH_CONNECTION".into(),
                ANTIGRAVITY_SYNTHETIC_SSH_CONNECTION.into(),
            );
            if !cfg.read_only_profile {
                for protected in [
                    "settings.json",
                    "antigravity-cli/settings.json",
                    "antigravity-acp/settings.json",
                ] {
                    push_unique(&mut spec.policy.deny_write, ephemeral_real.join(protected));
                }
            }
        }
    }

    Ok(())
}

/// Configure a strict sandbox turn for Coordinator-managed Codex OAuth (with optional Unix-socket
/// token broker directory mounted read-only / unix-connectable).
pub fn configure_managed_codex(
    spec: &mut SandboxSpec,
    env: &mut BTreeMap<String, String>,
    ephemeral_dir: impl Into<PathBuf>,
    broker_socket_dir: Option<PathBuf>,
) -> Result<(), SandboxError> {
    configure_managed_oauth(
        spec,
        env,
        ManagedOAuthSandboxConfig::codex(ephemeral_dir, broker_socket_dir),
    )
}

/// Configure a strict sandbox turn for Coordinator-managed Claude OAuth.
pub fn configure_managed_claude(
    spec: &mut SandboxSpec,
    env: &mut BTreeMap<String, String>,
    ephemeral_dir: impl Into<PathBuf>,
    read_only_profile: bool,
) -> Result<(), SandboxError> {
    configure_managed_oauth(
        spec,
        env,
        ManagedOAuthSandboxConfig::claude(ephemeral_dir).with_read_only_profile(read_only_profile),
    )
}

/// Configure a strict sandbox turn for Coordinator-managed Antigravity OAuth (forcing file-based
/// token storage inside `ephemeral_dir` via `GEMINI_HOME`, `AGY_ACP_FORCE_FILE_STORAGE=1`, and
/// synthetic `SSH_CONNECTION`).
pub fn configure_managed_antigravity(
    spec: &mut SandboxSpec,
    env: &mut BTreeMap<String, String>,
    ephemeral_dir: impl Into<PathBuf>,
) -> Result<(), SandboxError> {
    configure_managed_oauth(
        spec,
        env,
        ManagedOAuthSandboxConfig::antigravity(ephemeral_dir),
    )
}

/// Build the SPEC §4 Rule 3 policy. Backends order rules by path depth (most specific wins), so a
/// deny under an allowed cache (e.g. `~/.cargo/bin`) and an allowed worktree under a denied root
/// (e.g. `factory/worktrees/<repo>/<run>`) both resolve correctly.
pub fn build_default_policy(
    worktree: &Path,
    holdouts_roots: &[PathBuf],
    factory_root: Option<&Path>,
    git_common_dir: Option<&Path>,
    sibling_repos: &[PathBuf],
    mode: SandboxMode,
    network: SandboxNetwork,
) -> SandboxPolicy {
    let home = std::env::home_dir();
    let h = |rel: &str| home.as_ref().map(|h| h.join(rel));
    let codex_roots: Vec<PathBuf> = h(".codex")
        .into_iter()
        .chain(env_path("CODEX_HOME"))
        .collect();
    let claude_roots: Vec<PathBuf> = h(".claude")
        .into_iter()
        .chain(env_path("CLAUDE_CONFIG_DIR"))
        .collect();

    let mut writable = vec![worktree.to_path_buf()];
    #[cfg(unix)]
    writable.extend(
        [
            "/tmp",
            "/private/tmp",
            "/var/folders",
            "/private/var/folders",
            "/dev",
        ]
        .map(PathBuf::from),
    );

    #[cfg(windows)]
    writable.extend(
        ["TEMP", "TMP"]
            .into_iter()
            .filter_map(env_path)
            .filter(|path| path.is_absolute()),
    );
    // Only cargo's download/global caches are writable: `~/.cargo` config/credentials/bin and all
    // of `~/.rustup` stay read-only so a builder cannot plant registry tokens or toolchain overrides.
    writable.extend(
        [
            ".cargo/registry",
            ".cargo/git",
            ".cargo/.package-cache",
            ".cargo/.package-cache-mutate",
            ".cargo/.global-cache",
            ".cargo/.global-cache-wal",
            ".cargo/.global-cache-shm",
            ".cargo/.global-cache-journal",
            ".npm",
            ".pnpm-store",
            "Library/pnpm/store",
            ".cache",
            "Library/Caches",
        ]
        .into_iter()
        .filter_map(h),
    );
    writable.extend(codex_roots.iter().chain(&claude_roots).cloned());

    let mut deny_read: Vec<PathBuf> = holdouts_roots.to_vec();
    deny_read.extend(
        [
            ".ssh",
            ".aws",
            ".gnupg",
            ".config/gh",
            ".config/glab-cli",
            ".config/gcloud",
            ".gemini/antigravity-cli",
            ".kube",
            ".netrc",
            ".npmrc",
            ".git-credentials",
            ".docker/config.json",
            ".cargo/credentials",
            ".cargo/credentials.toml",
        ]
        .into_iter()
        .filter_map(h),
    );
    if let Some(root) = factory_root {
        deny_read.extend([root.join("state"), root.join("runs")]);
    }

    let mut deny_write: Vec<PathBuf> = sibling_repos
        .iter()
        .filter(|s| s.as_path() != worktree)
        .cloned()
        .collect();
    deny_write.push(worktree.join(".git"));
    deny_write.extend(git_common_dir.map(Path::to_path_buf));
    if let Some(root) = factory_root {
        let same_checkout = root == worktree
            || root
                .canonicalize()
                .ok()
                .zip(worktree.canonicalize().ok())
                .is_some_and(|(a, b)| a == b);
        if !same_checkout {
            deny_write.push(root.to_path_buf());
        } else {
            // Standalone verify/holdout targeting the factory checkout itself still protects
            // live runtime state, worktrees, and local overrides while letting `target/` build.
            deny_write
                .extend(["state", "runs", "worktrees", "factory.local.toml"].map(|s| root.join(s)));
        }
    }
    deny_write.extend(
        [
            ".cargo/bin",
            ".cargo/config",
            ".cargo/config.toml",
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".rustup/settings.toml",
        ]
        .into_iter()
        .filter_map(h),
    );
    for root in &codex_roots {
        deny_write.extend(["config.toml", "rules", "hooks"].map(|s| root.join(s)));
    }
    for root in &claude_roots {
        deny_write.extend(
            ["settings.json", "settings.local.json", "hooks", "commands"].map(|s| root.join(s)),
        );
    }

    SandboxPolicy {
        mode,
        readable: vec![],
        writable,
        deny_read,
        deny_write,
        network,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_exact_and_pattern_keys() {
        let base = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/x"),
            ("GH_TOKEN", "x"),
            ("SSH_AUTH_SOCK", "x"),
            ("DATABASE_URL", "x"),
            ("MY_SECRET_THING", "x"),
            ("CLIENT_SECRET", "x"),
            ("DEPLOY_PRIVATE_KEY", "x"),
            ("db_password", "x"),
            ("OPENAI_API_KEY", "x"),
            ("OPENAI_API_KEY_BACKUP", "x"),
            ("ANTHROPIC_API_KEY_BACKUP", "x"),
            ("ANYTHING_TOKEN", "x"),
            ("AWS_SECRETKEY", "x"),
            ("APP_SESSION_COOKIE", "x"),
            ("APP_REGION", "sg"),
            ("TOKENIZERS_PARALLELISM", "false"),
            ("KEEP_ME_TOKEN", "kept"),
        ];
        let extra = BTreeMap::from([("OPENAI_API_KEY".to_string(), "nonce".to_string())]);
        let env = sanitize_env(base, &["KEEP_ME_TOKEN"], &extra);
        let keys: Vec<_> = env.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "APP_REGION",
                "HOME",
                "KEEP_ME_TOKEN",
                "OPENAI_API_KEY",
                "PATH",
                "TOKENIZERS_PARALLELISM"
            ]
        );
        assert_eq!(env["OPENAI_API_KEY"], "nonce");
    }

    #[test]
    fn default_policy_covers_spec_rule_three() {
        let home = std::env::home_dir().expect("home");
        let p = build_default_policy(
            Path::new("/f/worktrees/r/1"),
            &[PathBuf::from("/holdouts")],
            Some(Path::new("/f")),
            Some(Path::new("/repo/.git")),
            &[PathBuf::from("/sib")],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        );
        for d in [".ssh", ".aws", ".gnupg", ".config/gh", ".kube", ".netrc"] {
            assert!(p.deny_read.contains(&home.join(d)), "{d}");
        }
        for d in ["/holdouts", "/f/state", "/f/runs"] {
            assert!(p.deny_read.contains(&PathBuf::from(d)), "{d}");
        }
        for d in ["/sib", "/repo/.git", "/f", "/f/worktrees/r/1/.git"] {
            assert!(p.deny_write.contains(&PathBuf::from(d)), "{d}");
        }
        for d in [
            ".cargo/bin",
            ".codex/hooks",
            ".claude/settings.json",
            ".claude/commands",
        ] {
            assert!(p.deny_write.contains(&home.join(d)), "{d}");
        }
        assert_eq!(p.writable[0], PathBuf::from("/f/worktrees/r/1"));
    }

    #[test]
    fn cargo_and_rustup_secrets_stay_protected() {
        let home = std::env::home_dir().expect("home");
        let p = build_default_policy(
            Path::new("/w"),
            &[],
            None,
            None,
            &[],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        );
        for d in [".cargo/credentials", ".cargo/credentials.toml"] {
            assert!(p.deny_read.contains(&home.join(d)), "{d}");
        }
        for d in [
            ".cargo/config",
            ".cargo/config.toml",
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".cargo/bin",
            ".rustup/settings.toml",
        ] {
            assert!(p.deny_write.contains(&home.join(d)), "{d}");
        }
        for d in [
            ".cargo/registry",
            ".cargo/git",
            ".cargo/.package-cache",
            ".cargo/.package-cache-mutate",
            ".cargo/.global-cache",
        ] {
            assert!(p.writable.contains(&home.join(d)), "{d}");
        }
        // Neither root is writable as a whole.
        for d in [".cargo", ".rustup"] {
            assert!(!p.writable.contains(&home.join(d)), "{d}");
        }
    }

    #[test]
    fn self_host_root_checkout_protects_runtime_dirs() {
        let root = Path::new("/f");
        let p = build_default_policy(
            root,
            &[],
            Some(root),
            Some(Path::new("/f/.git")),
            &[],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        );
        assert!(!p.deny_write.contains(&root.to_path_buf()));
        for d in ["state", "runs", "worktrees", "factory.local.toml", ".git"] {
            assert!(p.deny_write.contains(&root.join(d)), "{d}");
        }
    }

    #[test]
    fn configure_antigravity_allows_own_cli_dir_and_protects_siblings() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let profile = home.join(".gemini/antigravity-cli");
        let gemini_config = home.join(".gemini/config");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(&gemini_config).unwrap();
        let settings = profile.join("settings.json");
        std::fs::write(&settings, "{}").unwrap();
        let wt = home.join("worktree");
        std::fs::create_dir_all(&wt).unwrap();
        let mut policy = build_default_policy(
            &wt,
            &[],
            None,
            None,
            &[],
            SandboxMode::Strict,
            SandboxNetwork::Denied,
        );
        policy.deny_read.push(profile.clone());
        let mut spec = SandboxSpec {
            worktree: wt,
            policy,
        };
        let mut env = BTreeMap::from([
            ("HOME".into(), home.display().to_string()),
            ("PATH".into(), "/usr/bin".into()),
        ]);
        configure_antigravity(&mut spec, &mut env).unwrap();
        assert!(!spec.policy.deny_read.contains(&profile));
        assert!(spec.policy.readable.contains(&profile));
        assert!(spec.policy.writable.contains(&profile));
        assert!(!spec.policy.deny_read.contains(&gemini_config));
        assert!(spec.policy.readable.contains(&gemini_config));
        assert!(spec.policy.deny_write.contains(&gemini_config));
        assert!(!spec.policy.writable.contains(&gemini_config));
        assert!(spec.policy.deny_write.contains(&settings));
        assert!(spec.policy.deny_read.contains(&home.join(".gemini")));
        assert!(spec.policy.deny_read.contains(&home.join(".codex")));
        assert!(spec.policy.deny_read.contains(&home.join(".claude")));
    }

    fn test_spec(worktree: &Path, mode: SandboxMode) -> SandboxSpec {
        SandboxSpec {
            worktree: worktree.to_path_buf(),
            policy: build_default_policy(
                worktree,
                &[],
                None,
                None,
                &[],
                mode,
                SandboxNetwork::Denied,
            ),
        }
    }

    fn dirty_provider_env(home: &Path, worktree: &Path) -> BTreeMap<String, String> {
        let wt_bin = worktree.join("bin");
        let path_val = std::env::join_paths([
            wt_bin.as_path(),
            Path::new("relative/bin"),
            Path::new("/usr/bin"),
            Path::new("/bin"),
        ])
        .expect("join PATH")
        .into_string()
        .expect("utf8 PATH");
        BTreeMap::from([
            (
                if cfg!(windows) { "USERPROFILE" } else { "HOME" }.into(),
                home.display().to_string(),
            ),
            ("PATH".into(), path_val),
            ("CARGO_TERM_COLOR".into(), "never".into()),
            ("CARGO_BUILD_JOBS".into(), "2".into()),
            ("RUSTC_WRAPPER".into(), "/usr/bin/sccache".into()),
            ("FACTORY_PORT_BASE".into(), "42000".into()),
            ("OPENAI_API_KEY".into(), "sk-secret".into()),
            ("OPENAI_BASE_URL".into(), "http://127.0.0.1:9999/v1".into()),
            ("CODEX_API_KEY".into(), "sk-codex".into()),
            ("ANTHROPIC_API_KEY".into(), "sk-ant-secret".into()),
            (
                "ANTHROPIC_BASE_URL".into(),
                "http://127.0.0.1:9999/anthropic".into(),
            ),
            ("CLAUDE_CODE_OAUTH_TOKEN".into(), "oauth-secret".into()),
            ("GEMINI_API_KEY".into(), "AIza-secret".into()),
            ("GOOGLE_API_KEY".into(), "AIza-google".into()),
            ("FACTORY_PROXY_NONCE".into(), "nonce-123".into()),
            ("FACTORY_MCP_URL".into(), "http://127.0.0.1:8888/mcp".into()),
            ("SSH_AUTH_SOCK".into(), "/tmp/host-agent.sock".into()),
            (
                "XDG_CONFIG_HOME".into(),
                home.join("custom-xdg").display().to_string(),
            ),
            (
                "CODEX_HOME".into(),
                home.join("ambient-codex").display().to_string(),
            ),
            (
                "CLAUDE_CONFIG_DIR".into(),
                home.join("ambient-claude").display().to_string(),
            ),
            (
                "GEMINI_HOME".into(),
                home.join("ambient-gemini").display().to_string(),
            ),
        ])
    }

    #[test]
    fn managed_oauth_rejects_disabled_mode_and_invalid_dirs() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("canon");
        let wt = base.join("wt");
        let ephem = base.join("ephem");
        let broker = base.join("broker");
        let file = base.join("not-a-dir");
        for d in [&wt, &ephem, &broker] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(&file, "x").expect("file");

        // Disabled sandbox mode must fail closed.
        let mut spec = test_spec(&wt, SandboxMode::Disabled);
        let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
        assert!(matches!(
            configure_managed_codex(&mut spec, &mut env, &ephem, Some(broker.clone())),
            Err(SandboxError::Policy(_))
        ));

        // Relative, parent-dir, missing, and regular-file dirs must fail closed.
        for bad in [
            PathBuf::from("relative/dir"),
            ephem.join("../ephem"),
            base.join("does-not-exist"),
            file.clone(),
        ] {
            let mut spec = test_spec(&wt, SandboxMode::Strict);
            let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
            assert!(
                matches!(
                    configure_managed_claude(&mut spec, &mut env, &bad, false),
                    Err(SandboxError::Policy(_))
                ),
                "expected rejection for {}",
                bad.display()
            );
        }

        // broker_socket_dir is only valid for Codex.
        let mut spec = test_spec(&wt, SandboxMode::Strict);
        let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
        let mut cfg = ManagedOAuthSandboxConfig::claude(&ephem);
        cfg.broker_socket_dir = Some(broker.clone());
        assert!(matches!(
            configure_managed_oauth(&mut spec, &mut env, cfg),
            Err(SandboxError::Policy(_))
        ));

        // Overlapping broker_socket_dir and ephemeral_dir must fail closed.
        let nested_broker = ephem.join("sock");
        std::fs::create_dir_all(&nested_broker).expect("nested");
        let mut spec = test_spec(&wt, SandboxMode::Strict);
        let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
        assert!(matches!(
            configure_managed_codex(&mut spec, &mut env, &ephem, Some(nested_broker)),
            Err(SandboxError::Policy(_))
        ));

        // ephemeral_dir overlapping worktree or existing deny_read must fail closed.
        let mut spec = test_spec(&wt, SandboxMode::Strict);
        let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
        assert!(matches!(
            configure_managed_codex(&mut spec, &mut env, &wt, None),
            Err(SandboxError::Policy(_))
        ));
        let mut spec = test_spec(&wt, SandboxMode::Strict);
        spec.policy.deny_read.push(ephem.clone());
        let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
        assert!(matches!(
            configure_managed_antigravity(&mut spec, &mut env, &ephem),
            Err(SandboxError::Policy(_))
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let ephem_link = base.join("ephem-link");
            symlink(&ephem, &ephem_link).expect("symlink ephem");
            let broker_link = base.join("broker-link");
            symlink(&broker, &broker_link).expect("symlink broker");

            // Symlink ephemeral_dir (without and with trailing slash) must fail closed.
            for link in [
                ephem_link.clone(),
                PathBuf::from(format!("{}/", ephem_link.display())),
            ] {
                let mut spec = test_spec(&wt, SandboxMode::Strict);
                let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
                assert!(
                    matches!(
                        configure_managed_codex(&mut spec, &mut env, &link, None),
                        Err(SandboxError::Policy(_))
                    ),
                    "expected symlink rejection for {}",
                    link.display()
                );
            }

            // Symlink broker_socket_dir must fail closed.
            let mut spec = test_spec(&wt, SandboxMode::Strict);
            let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
            assert!(matches!(
                configure_managed_codex(&mut spec, &mut env, &ephem, Some(broker_link)),
                Err(SandboxError::Policy(_))
            ));

            // Symlinked .credentials.json inside ephemeral_dir must fail closed.
            let claude_ephem = base.join("claude-ephem");
            std::fs::create_dir_all(&claude_ephem).expect("claude ephem");
            symlink(&file, claude_ephem.join(".credentials.json")).expect("symlink creds");
            let mut spec = test_spec(&wt, SandboxMode::Strict);
            let mut env = BTreeMap::from([("PATH".into(), "/usr/bin".into())]);
            assert!(matches!(
                configure_managed_claude(&mut spec, &mut env, &claude_ephem, true),
                Err(SandboxError::Policy(_))
            ));
        }
    }

    #[test]
    fn managed_codex_isolates_env_ambient_profiles_and_broker_socket() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("canon");
        let home = base.join("home");
        let wt = base.join("wt");
        let ephem = base.join("ephem");
        let broker = base.join("broker");
        for d in [
            &home,
            &wt.join("bin"),
            &ephem,
            &broker,
            &home.join(".codex"),
            &home.join(".claude"),
            &home.join(".gemini"),
            &home.join(".config/antigravity"),
            &home.join("ambient-codex"),
            &home.join("ambient-claude"),
            &home.join("ambient-gemini"),
        ] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        let mut spec = test_spec(&wt, SandboxMode::Strict);
        spec.policy.writable.push(home.join(".codex"));
        spec.policy.writable.push(home.join(".claude"));
        let mut env = dirty_provider_env(&home, &wt);

        configure_managed_codex(&mut spec, &mut env, &ephem, Some(broker.clone()))
            .expect("configure managed codex");

        assert!(matches!(spec.policy.network, SandboxNetwork::AllowOutbound));
        assert_eq!(
            env.get("CODEX_HOME").map(String::as_str),
            Some(ephem.to_str().expect("utf8"))
        );
        for stripped in [
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "CODEX_API_KEY",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "FACTORY_PROXY_NONCE",
            "FACTORY_MCP_URL",
            "SSH_AUTH_SOCK",
            "XDG_CONFIG_HOME",
            "CLAUDE_CONFIG_DIR",
            "GEMINI_HOME",
        ] {
            assert!(!env.contains_key(stripped), "{stripped} must be stripped");
        }
        assert_eq!(
            env.get("CARGO_TERM_COLOR").map(String::as_str),
            Some("never")
        );
        assert_eq!(
            env.get("RUSTC_WRAPPER").map(String::as_str),
            Some("/usr/bin/sccache")
        );
        let path_entries: Vec<PathBuf> = std::env::split_paths(&env["PATH"]).collect();
        assert!(!path_entries.contains(&wt.join("bin")));
        assert!(!path_entries.contains(&PathBuf::from("relative/bin")));
        assert!(path_entries.contains(&PathBuf::from("/usr/bin")));

        // Ephemeral dir is writable with protected config/rules/hooks; broker dir is ro + deny_write.
        assert!(spec.policy.readable.contains(&ephem));
        assert!(spec.policy.writable.contains(&ephem));
        for protected in ["config.toml", "rules", "hooks"] {
            assert!(spec.policy.deny_write.contains(&ephem.join(protected)));
        }
        assert!(spec.policy.readable.contains(&broker));
        assert!(spec.policy.deny_write.contains(&broker));
        assert!(!spec.policy.writable.contains(&broker));

        // Ambient dirs and env overrides are denied and scrubbed from writable.
        for rel in [
            ".codex",
            ".claude",
            ".claude.json",
            ".gemini",
            ".config/antigravity",
            ".ssh",
            ".aws",
            ".cargo/credentials",
            ".cargo/credentials.toml",
            ".config/gh",
            ".config/glab-cli",
            "ambient-codex",
            "ambient-claude",
            "ambient-gemini",
            "custom-xdg/antigravity",
        ] {
            assert!(
                spec.policy.deny_read.contains(&home.join(rel)),
                "missing deny_read for {rel}"
            );
        }
        assert!(!spec.policy.writable.contains(&home.join(".codex")));
        assert!(!spec.policy.writable.contains(&home.join(".claude")));

        #[cfg(unix)]
        {
            let profile = crate::seatbelt_profile(&spec).expect("seatbelt profile");
            assert!(profile.contains(&format!(
                "(allow network-outbound (subpath \"{}\"))",
                broker.display()
            )));
            assert!(profile.contains(&format!(
                "(deny network-bind (subpath \"{}\"))",
                broker.display()
            )));
            for rel in [".codex", ".claude", ".gemini", ".config/antigravity"] {
                let target = home.join(rel);
                assert!(
                    profile.contains(&format!(
                        "(deny file-read* file-write* (subpath \"{}\"))",
                        target.display()
                    )),
                    "seatbelt missing file deny for {rel}"
                );
                assert!(
                    profile.contains(&format!(
                        "(deny network-bind network-inbound network-outbound (subpath \"{}\"))",
                        target.display()
                    )),
                    "seatbelt missing network deny for {rel}"
                );
            }
        }
    }

    #[test]
    fn managed_claude_supports_writable_scratch_and_readonly_profile() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("canon");
        let home = base.join("home");
        let wt = base.join("wt");
        let ephem = base.join("claude-ephem");
        for d in [&home, &wt, &ephem] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(ephem.join(".credentials.json"), "{}").expect("creds");

        // Writable scratch mode with settings/hooks/commands write-protected.
        let mut spec = test_spec(&wt, SandboxMode::Strict);
        let mut env = dirty_provider_env(&home, &wt);
        configure_managed_claude(&mut spec, &mut env, &ephem, false).expect("claude rw");
        assert!(matches!(spec.policy.network, SandboxNetwork::AllowOutbound));
        assert_eq!(
            env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            Some(ephem.to_str().expect("utf8"))
        );
        assert!(!env.contains_key("CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(!env.contains_key("ANTHROPIC_API_KEY"));
        assert!(spec.policy.writable.contains(&ephem));
        for protected in ["settings.json", "settings.local.json", "hooks", "commands"] {
            assert!(spec.policy.deny_write.contains(&ephem.join(protected)));
        }

        // Read-only profile mode.
        let mut spec_ro = test_spec(&wt, SandboxMode::Strict);
        let mut env_ro = dirty_provider_env(&home, &wt);
        configure_managed_claude(&mut spec_ro, &mut env_ro, &ephem, true).expect("claude ro");
        assert!(spec_ro.policy.readable.contains(&ephem));
        assert!(spec_ro.policy.deny_write.contains(&ephem));
        assert!(!spec_ro.policy.writable.contains(&ephem));
        assert!(spec_ro.policy.deny_read.contains(&home.join(".claude")));
        assert!(
            spec_ro
                .policy
                .deny_read
                .contains(&home.join(".claude.json"))
        );
    }

    #[test]
    fn managed_antigravity_forces_file_storage_and_denies_ambient_gemini() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("canon");
        let home = base.join("home");
        let wt = base.join("wt");
        let ephem = base.join("agy-ephem");
        for d in [&home, &wt, &ephem.join("antigravity-acp")] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(
            ephem.join("antigravity-acp/antigravity-oauth-token"),
            "{\"access_token\":\"tok\"}",
        )
        .expect("token");

        let mut spec = test_spec(&wt, SandboxMode::Strict);
        let mut env = dirty_provider_env(&home, &wt);
        configure_managed_antigravity(&mut spec, &mut env, &ephem).expect("antigravity");

        assert!(matches!(spec.policy.network, SandboxNetwork::AllowOutbound));
        assert_eq!(
            env.get("GEMINI_HOME").map(String::as_str),
            Some(ephem.to_str().expect("utf8"))
        );
        assert_eq!(
            env.get("AGY_ACP_FORCE_FILE_STORAGE").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("SSH_CONNECTION").map(String::as_str),
            Some(ANTIGRAVITY_SYNTHETIC_SSH_CONNECTION)
        );
        assert!(!env.contains_key("GEMINI_API_KEY"));
        assert!(!env.contains_key("GOOGLE_API_KEY"));
        assert!(spec.policy.writable.contains(&ephem));
        assert!(
            spec.policy
                .deny_write
                .contains(&ephem.join("settings.json"))
        );
        assert!(spec.policy.deny_read.contains(&home.join(".gemini")));
        assert!(
            spec.policy
                .deny_read
                .contains(&home.join(".config/antigravity"))
        );
        assert!(spec.policy.deny_read.contains(&home.join(".codex")));
        assert!(spec.policy.deny_read.contains(&home.join(".claude")));
        assert!(spec.policy.deny_read.contains(&home.join(".claude.json")));
    }

    #[test]
    fn managed_oauth_rejects_path_with_only_worktree_entries() {
        let root = tempfile::tempdir().expect("root");
        let base = root.path().canonicalize().expect("canon");
        let wt = base.join("wt");
        let ephem = base.join("ephem");
        std::fs::create_dir_all(wt.join("bin")).expect("wt bin");
        std::fs::create_dir_all(&ephem).expect("ephem");

        let mut spec = test_spec(&wt, SandboxMode::Strict);
        let only_wt_path = std::env::join_paths([wt.join("bin").as_path(), Path::new("./rel")])
            .expect("join")
            .into_string()
            .expect("utf8");
        let mut env = BTreeMap::from([("PATH".into(), only_wt_path)]);
        assert!(matches!(
            configure_managed_codex(&mut spec, &mut env, &ephem, None),
            Err(SandboxError::Policy(_))
        ));
    }
}
