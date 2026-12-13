use crate::{
    Result, VerifyError,
    git::{commit, git_cmd},
    paths::{beneath, open_regular},
    process::{checked, text},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read},
    path::Path,
};

pub(crate) const NODE_DIRS: [&str; 4] = ["", "frontend", "web", "review-ui"];
const PROTECTED_FILES: [&str; 23] = [
    ".factory-policy.json",
    ".gitlab-ci.yml",
    "jest.config.js",
    "jest.config.ts",
    "vitest.config.js",
    "playwright.config.js",
    "feature-map.json",
    "feature-map.toml",
    "vitest.config.ts",
    "playwright.config.ts",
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
];
const AGENT_CONFIG_ROOTS: [&str; 4] = [".claude", ".codex", ".github", ".agents"];
const PACKAGE_FILES: [&str; 4] = [
    "package.json",
    "frontend/package.json",
    "web/package.json",
    "review-ui/package.json",
];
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

struct TreeEntry {
    mode: String,
    kind: String,
    oid: String,
}

fn parse_ls_tree(raw: &str) -> Result<BTreeMap<String, TreeEntry>> {
    let mut entries = BTreeMap::new();
    for record in raw.split('\0').filter(|record| !record.is_empty()) {
        let (meta, path) = record
            .split_once('\t')
            .ok_or_else(|| VerifyError::Invalid("invalid tree entry".into()))?;
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(oid)) = (parts.next(), parts.next(), parts.next()) else {
            return Err(VerifyError::Invalid("invalid tree entry".into()));
        };
        entries.insert(
            path.to_owned(),
            TreeEntry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                oid: oid.to_owned(),
            },
        );
    }
    Ok(entries)
}

fn base_entries(repo: &Path, base: &str, paths: &[&str]) -> Result<BTreeMap<String, TreeEntry>> {
    let raw = text(checked(
        git_cmd(repo)
            .args(["ls-tree", "-rtz", base, "--"])
            .args(paths),
    )?)?;
    parse_ls_tree(&raw)
}

fn base_blob(repo: &Path, path: &str, entry: &TreeEntry) -> Result<(String, Vec<u8>)> {
    if entry.kind != "blob" || !matches!(entry.mode.as_str(), "100755" | "100644") {
        return Err(VerifyError::Invalid(format!(
            "protected path is not a regular file: {path}"
        )));
    }
    Ok((
        entry.mode.clone(),
        checked(git_cmd(repo).args(["cat-file", "blob", &entry.oid]))?,
    ))
}

pub(crate) fn unchanged(repo: &Path, base: &str, path: &str, package: bool) -> Result<bool> {
    let entries = base_entries(repo, base, &[path])?;
    unchanged_with_entry(repo, base, path, entries.get(path), package)
}

fn unchanged_with_entry(
    repo: &Path,
    base: &str,
    path: &str,
    entry: Option<&TreeEntry>,
    package: bool,
) -> Result<bool> {
    let relative = Path::new(path);
    match beneath(repo, relative) {
        Err(VerifyError::Invalid(_)) => return Ok(false),
        r => r?,
    };
    let mut file = match open_regular(repo, relative) {
        Ok(f) => Some(f),
        Err(VerifyError::Io(e)) if e.kind() == io::ErrorKind::NotFound => None,
        Err(VerifyError::Invalid(_)) => return Ok(false),
        Err(e) => return Err(e),
    };
    if entry.is_none() && file.is_none() {
        return Ok(true);
    }
    if !package && (entry.is_none() || file.is_none()) {
        return Ok(false);
    }
    let old = match entry {
        Some(entry) => match base_blob(repo, path, entry) {
            Err(VerifyError::Invalid(_)) => return Ok(false),
            Ok(blob) => Some(blob),
            Err(e) => return Err(e),
        },
        None => None,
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
fn agent_config_unchanged(
    repo: &Path,
    base: &str,
    root: &str,
    entries: &BTreeMap<String, TreeEntry>,
) -> Result<bool> {
    let prefix = format!("{root}/");
    let mut expected: BTreeSet<String> = entries
        .keys()
        .filter(|key| key.as_str() == root || key.starts_with(&prefix))
        .cloned()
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
            if !entries.get(&name).is_some_and(|entry| entry.kind == "tree") {
                return Ok(false);
            }
            for entry in fs::read_dir(absolute)? {
                let child = entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| VerifyError::Invalid("invalid agent config filename".into()))?;
                pending.push(format!("{name}/{child}"));
            }
        } else if !unchanged_with_entry(repo, base, &name, entries.get(&name), false)? {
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
        let mut all_paths: Vec<&str> = Vec::with_capacity(
            PROTECTED_FILES.len() + AGENT_CONFIG_ROOTS.len() + PACKAGE_FILES.len(),
        );
        all_paths.extend(PROTECTED_FILES);
        all_paths.extend(AGENT_CONFIG_ROOTS);
        all_paths.extend(PACKAGE_FILES);
        let entries = base_entries(worktree_dir, &base, &all_paths)?;
        for path in PROTECTED_FILES {
            if !unchanged_with_entry(worktree_dir, &base, path, entries.get(path), false)? {
                violations.push(path.into());
            }
        }
        for root in AGENT_CONFIG_ROOTS {
            if !agent_config_unchanged(worktree_dir, &base, root, &entries)? {
                violations.push(root.into());
            }
        }
        for path in PACKAGE_FILES {
            if !unchanged_with_entry(worktree_dir, &base, path, entries.get(path), true)? {
                violations.push(path.into());
            }
        }
    }
    Ok(TamperReport {
        ok: violations.is_empty(),
        violations,
    })
}
