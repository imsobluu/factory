//! Host credential scrubbing and the default fail-closed filesystem policy.
use factory_core::{SandboxMode, SandboxNetwork, SandboxPolicy};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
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
}
