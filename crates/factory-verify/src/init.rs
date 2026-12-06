use crate::{
    Result, VerifyError,
    paths::{beneath, component, future_path},
    stacks::plan,
};
use factory_core::RepoConfig;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitResult {
    pub dry_run: bool,
    pub targets: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
}

pub fn init_repo_factory(
    repo_name: &str,
    config: &RepoConfig,
    holdouts_root: &Path,
    dry_run: bool,
    force: bool,
) -> Result<InitResult> {
    component(repo_name)?;
    let root = config.path.canonicalize()?;
    let holdouts = future_path(holdouts_root)?;
    if holdouts.starts_with(&root) {
        return Err(VerifyError::Invalid(
            "holdouts must be outside repository".into(),
        ));
    }
    let verify = beneath(&root, Path::new("scripts/verify.sh"))?;
    let map = beneath(&root, Path::new("feature-map.json"))?;
    let holdout_dir = future_path(&holdouts.join(repo_name))?;
    if holdout_dir.starts_with(&root) || !holdout_dir.starts_with(&holdouts) {
        return Err(VerifyError::Invalid("unsafe holdout directory".into()));
    }
    let stub = if holdout_dir.exists() {
        beneath(&holdout_dir, Path::new("run.sh"))?
    } else {
        holdout_dir.join("run.sh")
    };
    let mut script = String::from("#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")/..\"\n");
    script.push_str("if [ \"${FACTORY_SECRETS_VERIFIED:-0}\" != 1 ]; then\n  for mode in 'git' 'git --staged' 'dir'; do\n    gitleaks $mode --redact --no-banner --no-color --ignore-gitleaks-allow --gitleaks-ignore-path /dev/null .\n  done\nfi\n");
    let (steps, _) = plan(&root, true)?;
    if steps.is_empty() {
        script.push_str(
            "echo 'Configure a deterministic stack check in scripts/verify.sh' >&2\nexit 1\n",
        );
    }
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\"'\"'"));
    for step in steps {
        let cwd = step
            .dir
            .strip_prefix(&root)
            .map_err(|e| VerifyError::Invalid(e.to_string()))?;
        let cmd = std::iter::once(step.program)
            .chain(step.args)
            .map(|word| quote(&word))
            .collect::<Vec<_>>()
            .join(" ");
        if cwd.as_os_str().is_empty() {
            script.push_str(&cmd);
        } else {
            script.push_str(&format!("(cd {} && {cmd})", quote(&cwd.to_string_lossy())));
        }
        script.push('\n');
    }
    let mut result = InitResult {
        dry_run,
        targets: Vec::new(),
        skipped: Vec::new(),
    };
    for (path, content, executable) in [
        (verify, script.as_str(), true),
        (
            stub,
            "#!/bin/sh\nset -eu\n: \"${FACTORY_EVIDENCE_DIR:?}\" \"${FACTORY_SYMPTOM_FILE:?}\"\n# Write public failure symptoms to FACTORY_SYMPTOM_FILE and artifacts to FACTORY_EVIDENCE_DIR.\nexit 77\n",
            true,
        ),
        (map, "{\n  \"flows\": []\n}\n", false),
    ] {
        if let Ok(meta) = fs::symlink_metadata(&path)
            && !meta.is_file()
        {
            return Err(VerifyError::Invalid(format!(
                "unsafe onboarding target {}",
                path.display()
            )));
        }
        if path.try_exists()? && !force {
            result.skipped.push(path);
            continue;
        }
        if !dry_run {
            let parent = path
                .parent()
                .ok_or_else(|| VerifyError::Invalid("missing parent".into()))?;
            fs::create_dir_all(parent)?;
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            tmp.write_all(content.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                tmp.as_file()
                    .set_permissions(fs::Permissions::from_mode(if executable {
                        0o755
                    } else {
                        0o644
                    }))?;
            }
            #[cfg(not(unix))]
            let _ = executable;
            tmp.as_file().sync_all()?;
            if force {
                tmp.persist(&path)
            } else {
                tmp.persist_noclobber(&path)
            }
            .map_err(|e| e.error)?;
        }
        result.targets.push(path);
    }
    Ok(result)
}
