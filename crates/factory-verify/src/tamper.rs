use crate::{
    Result, VerifyError,
    git::{commit, git, git_cmd, names},
    paths::{beneath, open_regular},
    process::checked,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::Path,
};

pub(crate) const NODE_DIRS: [&str; 4] = ["", "frontend", "web", "review-ui"];
const SCRIPTS: &[&str] = &[
    "test",
    "pretest",
    "posttest",
    "lint",
    "prelint",
    "postlint",
    "typecheck",
    "pretypecheck",
    "posttypecheck",
    "build",
    "prebuild",
    "postbuild",
    "verify",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TamperReport {
    pub ok: bool,
    pub violations: Vec<String>,
}

fn base_file(repo: &Path, base: &str, path: &str) -> Result<Option<(String, Vec<u8>)>> {
    let entry = git(repo, &["ls-tree", base, "--", path])?;
    if entry.is_empty() {
        return Ok(None);
    }
    let mode = entry
        .split_whitespace()
        .next()
        .ok_or_else(|| VerifyError::Invalid("invalid tree entry".into()))?;
    if !matches!(mode, "100755" | "100644") {
        return Err(VerifyError::Invalid(format!(
            "protected path is not a regular file: {path}"
        )));
    }
    Ok(Some((
        mode.into(),
        checked(git_cmd(repo).args(["cat-file", "blob", &format!("{base}:{path}")]))?,
    )))
}

pub(crate) fn unchanged(repo: &Path, base: &str, path: &str, package: bool) -> Result<bool> {
    let relative = Path::new(path);
    match beneath(repo, relative) {
        Err(VerifyError::Invalid(_)) => return Ok(false),
        r => r?,
    };
    let old = match base_file(repo, base, path) {
        Err(VerifyError::Invalid(_)) => return Ok(false),
        r => r?,
    };
    let mut file = match open_regular(repo, relative) {
        Ok(f) => Some(f),
        Err(VerifyError::Io(e)) if e.kind() == io::ErrorKind::NotFound => None,
        Err(VerifyError::Invalid(_)) => return Ok(false),
        Err(e) => return Err(e),
    };
    if package {
        let before: Value = match old {
            Some((_, bytes)) => serde_json::from_slice(&bytes)?,
            None => Value::Null,
        };
        let now: Value = match file {
            Some(f) => match serde_json::from_reader(f) {
                Ok(v) => v,
                Err(_) => return Ok(false),
            },
            None => Value::Null,
        };
        return Ok(SCRIPTS
            .iter()
            .all(|key| before["scripts"].get(key) == now["scripts"].get(key)));
    }
    match (old, file.as_mut()) {
        (None, None) => Ok(true),
        (Some((mode, old)), Some(f)) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if (f.metadata()?.permissions().mode() & 0o100 != 0) != (mode == "100755") {
                    return Ok(false);
                }
            }
            #[cfg(not(unix))]
            let _ = mode;
            let mut now = Vec::new();
            f.take((old.len() as u64).saturating_mul(2) + 1)
                .read_to_end(&mut now)?;
            if now == old {
                return Ok(true);
            }
            // Git may check text out with CRLF. Confirm equivalence using Git's own attributes.
            let normalized = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace("\r\n", "\n");
            if std::str::from_utf8(&now).is_ok()
                && std::str::from_utf8(&old).is_ok()
                && normalized(&now) == normalized(&old)
            {
                return Ok(git_cmd(repo)
                    .args(["diff", "--no-ext-diff", "--quiet", base, "--", path])
                    .status()?
                    .success());
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

// Walk the filesystem too: a candidate can hide a new hook in .gitignore.
fn agent_config_unchanged(repo: &Path, base: &str, root: &str) -> Result<bool> {
    let mut expected: BTreeSet<_> =
        names(repo, &["ls-tree", "-rtz", "--name-only", base, "--", root])?
            .into_iter()
            .collect();
    let mut pending = vec![root.to_owned()];
    while let Some(name) = pending.pop() {
        let absolute = repo.join(&name);
        let meta = match fs::symlink_metadata(&absolute) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if !expected.remove(&name) {
            return Ok(false);
        }
        if meta.is_dir() {
            if git(repo, &["cat-file", "-t", &format!("{base}:{name}")])? != "tree" {
                return Ok(false);
            }
            for entry in fs::read_dir(absolute)? {
                let child = entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| VerifyError::Invalid("invalid agent config filename".into()))?;
                pending.push(format!("{name}/{child}"));
            }
        } else if !unchanged(repo, base, &name, false)? {
            return Ok(false);
        }
    }
    Ok(expected.is_empty())
}

pub fn check_config_tamper(
    worktree_dir: &Path,
    base_sha: &str,
    allow_config_edit: bool,
) -> Result<TamperReport> {
    let mut violations = Vec::new();
    if !allow_config_edit {
        let base = commit(worktree_dir, base_sha)?;
        for path in [
            "scripts/verify.sh",
            ".gitleaks.toml",
            ".gitleaksignore",
            ".mcp.json",
            "tsconfig.json",
            "ruff.toml",
            "clippy.toml",
            ".clippy.toml",
            "rustfmt.toml",
            "biome.json",
            "eslint.config.js",
            "eslint.config.mjs",
            "eslint.config.ts",
        ] {
            if !unchanged(worktree_dir, &base, path, false)? {
                violations.push(path.into());
            }
        }
        for root in [".claude", ".codex"] {
            if !agent_config_unchanged(worktree_dir, &base, root)? {
                violations.push(root.into());
            }
        }
        for dir in NODE_DIRS {
            let path = if dir.is_empty() {
                "package.json".into()
            } else {
                format!("{dir}/package.json")
            };
            if !unchanged(worktree_dir, &base, &path, true)? {
                violations.push(path);
            }
        }
    }
    Ok(TamperReport {
        ok: violations.is_empty(),
        violations,
    })
}
