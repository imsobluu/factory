use crate::{
    Result, VerifyError,
    git::{commit, git, git_cmd, names},
    paths::open_regular,
    process::{checked, command, text},
    tamper::unchanged,
};
use factory_core::{StateStore, sha256};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretFinding {
    pub file: String,
    pub rule: String,
    pub line: Option<u64>,
}
#[derive(Debug, Clone)]
pub struct SecretScanOptions {
    pub staged_only: bool,
    pub history_only: bool,
    /// Use the explicit external policy or the bundled global policy.
    pub trusted_policy_only: bool,
    pub base_ref: String,
    pub public: bool,
    /// An explicitly trusted global policy outside the checkout.
    pub config: Option<PathBuf>,
}
impl Default for SecretScanOptions {
    fn default() -> Self {
        Self {
            staged_only: false,
            history_only: false,
            trusted_policy_only: true,
            base_ref: "HEAD".into(),
            public: false,
            config: None,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretScanResult {
    pub ok: bool,
    pub findings: Vec<SecretFinding>,
    pub history_cached: bool,
}

fn forbidden(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if [".env.example", ".env.sample", ".env.template"].contains(&name.as_str()) {
        return false;
    }
    name == ".env"
        || name.starts_with(".env.")
        || [
            ".db",
            ".sqlite",
            ".sqlite3",
            ".db-wal",
            ".db-shm",
            ".sqlite-wal",
            ".sqlite-shm",
            ".sqlite3-wal",
            ".sqlite3-shm",
            ".log",
            ".pem",
            ".p12",
            ".pfx",
            ".key",
            ".mobileprovision",
        ]
        .iter()
        .any(|ext| name.ends_with(ext))
}
#[derive(Deserialize)]
struct Leak {
    #[serde(rename = "File")]
    file: String,
    #[serde(rename = "RuleID")]
    rule: String,
    #[serde(rename = "StartLine")]
    line: u64,
}

fn scan(cwd: &Path, target: &Path, mode: &[&str], config: &Path) -> Result<Vec<SecretFinding>> {
    let out = command(cwd, "gitleaks")
        .args(mode)
        .args([
            "--redact",
            "--no-banner",
            "--no-color",
            "--ignore-gitleaks-allow",
            "--gitleaks-ignore-path",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            "--report-format",
            "json",
            "--report-path",
            "-",
            "--exit-code",
            "42",
            "-c",
        ])
        .arg(config)
        .arg(target)
        .output()?;
    if !out.status.success() && out.status.code() != Some(42) {
        return Err(VerifyError::Command {
            program: "gitleaks".into(),
            code: out.status.code(),
        });
    }
    // Never copy match, secret, entire report or diagnostics to proof packets.
    let leaks = if out.stdout.iter().all(u8::is_ascii_whitespace) {
        Vec::new()
    } else {
        serde_json::from_slice::<Option<Vec<Leak>>>(&out.stdout)?.unwrap_or_default()
    };
    if out.status.code() == Some(42) && leaks.is_empty() {
        return Err(VerifyError::Invalid(
            "gitleaks reported an incomplete finding".into(),
        ));
    }
    Ok(leaks
        .into_iter()
        .map(|l| SecretFinding {
            file: l.file,
            rule: l.rule,
            line: Some(l.line),
        })
        .collect())
}

pub fn scan_repo_secrets(
    repo_dir: &Path,
    opts: &SecretScanOptions,
    store: Option<&dyn StateStore<Error = factory_store::StoreError>>,
) -> Result<SecretScanResult> {
    if opts.staged_only && opts.history_only {
        return Err(VerifyError::Invalid("conflicting scan modes".into()));
    }
    let repo = &repo_dir.canonicalize()?;
    let mut findings = Vec::new();
    let tracked = names(repo, &["ls-files", "-z"])?;
    let untracked = names(repo, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    for path in tracked
        .into_iter()
        .chain(untracked)
        .collect::<BTreeSet<_>>()
    {
        if forbidden(&path) {
            findings.push(SecretFinding {
                file: path,
                rule: "forbidden-artifact".into(),
                line: None,
            });
        }
    }
    let base = commit(repo, &opts.base_ref)?;
    if opts.trusted_policy_only
        && (!unchanged(repo, &base, ".gitleaksignore", false)?
            || !git_cmd(repo)
                .args([
                    "diff",
                    "--cached",
                    "--quiet",
                    &base,
                    "--",
                    ".gitleaksignore",
                ])
                .status()?
                .success())
    {
        findings.push(SecretFinding {
            file: ".gitleaksignore".into(),
            rule: "untrusted-ignore-policy".into(),
            line: None,
        });
    }
    if !findings.is_empty() {
        return Ok(SecretScanResult {
            ok: false,
            findings,
            history_cached: false,
        });
    }
    let mut policy_dir = None;
    let policy = if let Some(path) = &opts.config {
        let path = path.canonicalize()?;
        if opts.trusted_policy_only && path.starts_with(repo) {
            return Err(VerifyError::Invalid(
                "global policy must be outside checkout".into(),
            ));
        }
        policy_dir = path.parent().map(Path::to_owned);
        std::fs::read(path)?
    } else {
        let local = if !opts.trusted_policy_only && repo.join(".gitleaks.toml").try_exists()? {
            let mut b = Vec::new();
            open_regular(repo, Path::new(".gitleaks.toml"))?.read_to_end(&mut b)?;
            Some(b)
        } else {
            None
        };
        local.unwrap_or_else(|| {
            if opts.public {
                include_bytes!("../../../config/gitleaks-public.toml").to_vec()
            } else {
                include_bytes!("../../../config/gitleaks-private.toml").to_vec()
            }
        })
    };
    // A TOML key can also be quoted with Unicode escapes. Only cache policies
    // whose digest covers all rules, including gitleaks' versioned built-ins.
    let source = String::from_utf8_lossy(&policy).to_ascii_lowercase();
    let tokens = || source.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    let shipped = policy.as_slice() == include_bytes!("../../../config/gitleaks-private.toml")
        || policy.as_slice() == include_bytes!("../../../config/gitleaks-public.toml");
    let may_include = !shipped
        && (source.contains(r"\u")
            || (tokens().any(|t| t == "extend") && tokens().any(|t| t == "path")));
    let (cwd, target) = match policy_dir.as_deref() {
        Some(trusted) if may_include => (trusted, repo.as_path()),
        _ => (repo.as_path(), Path::new(".")),
    };
    let mut cfg = tempfile::Builder::new().suffix(".toml").tempfile()?;
    cfg.write_all(&policy)?;
    let mut history_cached = false;
    if !opts.staged_only {
        let store =
            if !may_include && git(repo, &["rev-parse", "--is-shallow-repository"])? == "false" {
                store
            } else {
                None
            };
        let sha = commit(repo, "HEAD")?;
        let version = text(checked(command(repo, "gitleaks").arg("version"))?)?;
        let digest = sha256(&[policy.as_slice(), b"\0", version.trim().as_bytes()].concat());
        let common = git(
            repo,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?;
        let key = format!("gitleaks-history:{common}:{sha}:{digest}");
        history_cached = store
            .map(|s| s.has_clean_check(&key))
            .transpose()?
            .unwrap_or(false);
        if !history_cached {
            findings.extend(scan(cwd, target, &["git", "--log-opts", &sha], cfg.path())?);
            if findings.is_empty()
                && let Some(store) = store
            {
                store.cache_clean_check(&key)?;
            }
        }
    }
    if !opts.history_only {
        findings.extend(scan(cwd, target, &["git", "--staged"], cfg.path())?);
        if !opts.staged_only {
            findings.extend(scan(cwd, target, &["dir"], cfg.path())?);
        }
    }
    Ok(SecretScanResult {
        ok: findings.is_empty(),
        findings,
        history_cached,
    })
}
