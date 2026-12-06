use crate::{
    Result, VerifyError,
    paths::{beneath, component, future_path, open_regular, read_prefix},
    process::{arg, clean_env},
};
use factory_core::{
    EvidenceItem, FactoryConfig, SandboxBackend, SandboxMode, SandboxNetwork, SandboxPlatform,
    SandboxSpec, SandboxedCommand,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const HOLDOUT_SKIP_EXIT: i32 = 77;
pub const HOLDOUT_INFRA_EXIT: i32 = 3;
pub fn resolve_holdout_script(
    holdouts_roots: &[PathBuf],
    repo_name: &str,
    repo_dir: &Path,
) -> Option<PathBuf> {
    component(repo_name).ok()?;
    let original_repo = std::path::absolute(repo_dir).ok()?;
    let repo = repo_dir.canonicalize().ok()?;
    let rel = Path::new(repo_name).join("run.sh");
    holdouts_roots.iter().find_map(|root| {
        let candidate = std::path::absolute(root.join(&rel)).ok()?;
        if candidate.starts_with(&original_repo) || candidate.starts_with(&repo) {
            return None;
        }
        let file = beneath(root, &rel).ok()?;
        (file.is_file() && !file.starts_with(&repo)).then_some(file)
    })
}
pub struct HoldoutRunOptions<'a> {
    pub sandbox: Option<(&'a dyn SandboxBackend, &'a SandboxSpec)>,
    pub sandbox_mode: SandboxMode,
    pub script: &'a Path,
    pub repo_name: &'a str,
    pub repo_dir: &'a Path,
    pub factory_root: &'a Path,
    /// Fresh, external directory dedicated to this attempt.
    pub evidence_dir: &'a Path,
    pub port_base: u16,
    pub timeout: Duration,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceFile {
    #[serde(flatten)]
    pub item: EvidenceItem,
    pub kind: String,
    pub bytes: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HoldoutRunResult {
    pub ok: bool,
    pub skipped: bool,
    pub infra_error: bool,
    pub status: String,
    pub duration_ms: u64,
    pub symptom_summary: Option<String>,
    pub evidence: Vec<EvidenceFile>,
}
impl From<HoldoutRunResult> for factory_core::HoldoutSummary {
    fn from(r: HoldoutRunResult) -> Self {
        Self {
            ok: r.ok,
            skipped: r.skipped,
            infra_error: r.infra_error,
            status: r.status,
            duration_ms: r.duration_ms,
            symptom_summary: r.symptom_summary,
            evidence: r.evidence.into_iter().map(|e| e.item).collect(),
        }
    }
}

fn evidence(root: &Path) -> Result<Vec<EvidenceFile>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(root)? {
        let e = entry?;
        if !e.file_type()?.is_file() {
            continue;
        }
        let filename = e
            .file_name()
            .into_string()
            .map_err(|_| VerifyError::Invalid("non-UTF-8 evidence filename".into()))?;
        let mut file = open_regular(root, Path::new(&filename))?;
        let mut hash = Sha256::new();
        use std::io::Read;
        let mut buf = [0; 8192];
        let mut bytes = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            bytes += n as u64;
        }
        let (kind, media) = match Path::new(&filename)
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => ("image", "image/png"),
            "jpg" | "jpeg" => ("image", "image/jpeg"),
            "webp" => ("image", "image/webp"),
            "json" => ("json", "application/json"),
            "log" | "txt" => ("log", "text/plain"),
            _ => ("other", "application/octet-stream"),
        };
        files.push(EvidenceFile {
            item: EvidenceItem {
                filename,
                media_type: media.into(),
                sha256: hash
                    .finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            },
            kind: kind.into(),
            bytes,
        });
    }
    files.sort_by(|a, b| a.item.filename.cmp(&b.item.filename));
    Ok(files)
}

/// Hide other configured checkouts, including ignored secrets at any depth.
pub fn holdout_sandbox_spec(
    mut spec: SandboxSpec,
    config: &FactoryConfig,
    repo_name: &str,
) -> Result<SandboxSpec> {
    for (name, repo) in &config.repos {
        if name != repo_name {
            spec.policy.deny_read.push(std::path::absolute(&repo.path)?);
        }
    }
    Ok(spec)
}

fn build_holdout_policy(
    base: &SandboxSpec,
    fixtures: &Path,
    factory: &Path,
    evidence: &Path,
    scratch: &Path,
) -> Result<SandboxSpec> {
    let mut spec = base.clone();
    let policy = &mut spec.policy;
    policy.network = SandboxNetwork::LoopbackOnly {
        unix_socket_dirs: vec![scratch.to_owned()],
    };
    policy.writable = [
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
        "/dev/null",
    ]
    .map(PathBuf::from)
    .into();
    policy
        .writable
        .extend([evidence.to_owned(), scratch.to_owned()]);
    policy.readable = vec![
        base.worktree.clone(),
        fixtures.to_owned(),
        evidence.to_owned(),
        scratch.to_owned(),
    ];
    policy.deny_write.push(fixtures.to_owned());
    if let Some(home) = std::env::home_dir() {
        let cargo = home.join(".cargo");
        // Hide the directory first so credentials created after launch are hidden as well.
        policy.deny_read.push(cargo.clone());
        match fs::read_dir(cargo) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    if !entry
                        .file_name()
                        .as_encoded_bytes()
                        .starts_with(b"credentials")
                        && !entry.file_type()?.is_symlink()
                    {
                        policy.readable.push(entry.path());
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        policy
            .deny_read
            .extend([home.join(".codex"), home.join(".claude")]);
    }
    // An evidence override cannot turn a credential directory or a sibling checkout writable.
    let runs = factory.join("runs");
    for denied in policy.deny_read.iter().chain(&policy.deny_write) {
        let denied = future_path(denied)?;
        let run_evidence = (denied == factory || denied == runs)
            && evidence.starts_with(&runs)
            && evidence != runs;
        if (evidence.starts_with(&denied) && !run_evidence) || scratch.starts_with(&denied) {
            return Err(VerifyError::Invalid(
                "holdout output overlaps a protected directory".into(),
            ));
        }
    }
    Ok(spec)
}

pub async fn run_holdout(opts: &HoldoutRunOptions<'_>) -> Result<HoldoutRunResult> {
    component(opts.repo_name)?;
    let repo = opts.repo_dir.canonicalize()?;
    let script = opts.script.canonicalize()?;
    let lexical_script = std::path::absolute(opts.script)?;
    if lexical_script.starts_with(std::path::absolute(opts.repo_dir)?)
        || script.starts_with(&repo)
        || !fs::symlink_metadata(opts.script)?.is_file()
        || lexical_script.starts_with(&repo)
    {
        return Err(VerifyError::Invalid(
            "holdout must be a regular external script".into(),
        ));
    }
    let dir = future_path(opts.evidence_dir)?;
    if dir.starts_with(&repo)
        || std::path::absolute(opts.evidence_dir)?.starts_with(std::path::absolute(opts.repo_dir)?)
        || fs::symlink_metadata(opts.evidence_dir).is_ok_and(|m| m.is_symlink())
    {
        return Err(VerifyError::Invalid("unsafe evidence directory".into()));
    }
    // Use a short /tmp prefix on Unix so holdout services (e.g. Postgres pg_ctl -k "$TMPDIR")
    // stay well below macOS's 104-byte Unix domain socket sun_path limit.
    let scratch = if cfg!(unix) && Path::new("/tmp").is_dir() {
        tempfile::Builder::new().prefix("fh-").tempdir_in("/tmp")?
    } else {
        tempfile::tempdir()?
    };
    let temp = scratch.path().canonicalize()?;
    let factory = opts.factory_root.canonicalize()?;
    let sandbox = match opts.sandbox {
        Some((backend, base))
            if base.policy.mode == opts.sandbox_mode && base.worktree.canonicalize()? == repo =>
        {
            let spec = if opts.sandbox_mode == SandboxMode::Strict {
                if backend.platform() == SandboxPlatform::Disabled {
                    return Err(VerifyError::Invalid(
                        "strict holdout requires an isolated backend".into(),
                    ));
                }
                let fixtures = script
                    .parent()
                    .filter(|dir| dir.file_name().is_some_and(|n| n == opts.repo_name))
                    .ok_or_else(|| {
                        VerifyError::Invalid(
                            "holdout fixture directory must match the repository".into(),
                        )
                    })?;
                build_holdout_policy(base, fixtures, &factory, &dir, &temp)?
            } else {
                base.clone()
            };
            Some((backend, spec))
        }
        None if opts.sandbox_mode == SandboxMode::Disabled => None,
        _ => {
            return Err(VerifyError::Invalid(
                "holdout requires a matching sandbox backend and worktree policy".into(),
            ));
        }
    };
    fs::create_dir_all(&dir)?;
    if fs::read_dir(&dir)?.next().is_some() {
        return Err(VerifyError::Invalid(
            "holdout evidence directory must be external and empty".into(),
        ));
    }
    let symptom = temp.join("symptom.txt");
    let mut env = clean_env();
    for (key, value) in [
        ("TMPDIR", arg(&temp)?),
        ("TEMP", arg(&temp)?),
        ("TMP", arg(&temp)?),
        ("FACTORY_REPO_NAME", opts.repo_name),
        ("FACTORY_REPO_DIR", arg(&repo)?),
        ("FACTORY_ROOT", arg(&factory)?),
        ("FACTORY_EVIDENCE_DIR", arg(&dir)?),
        ("FACTORY_SYMPTOM_FILE", arg(&symptom)?),
    ] {
        env.insert(key.into(), value.into());
    }
    env.insert("FACTORY_PORT_BASE".into(), opts.port_base.to_string());
    let cmd = SandboxedCommand {
        program: "bash".into(),
        args: vec![arg(&script)?.into(), arg(&repo)?.into()],
        cwd: repo.clone(),
        env,
        stdin: None,
        timeout: opts.timeout,
    };
    let start = Instant::now();
    let out = match sandbox {
        Some((backend, spec)) => backend.run(&spec, cmd).await?,
        None => {
            factory_sandbox::run_process_group(
                &cmd.program,
                &cmd.args,
                &cmd.cwd,
                &cmd.env,
                None,
                cmd.timeout,
                8192,
            )
            .await?
        }
    };
    let (ok, skipped, infra_error, status) = match out.status.code() {
        Some(0) => (true, false, false, "PASS"),
        Some(HOLDOUT_SKIP_EXIT) => (true, true, false, "SKIPPED"),
        Some(HOLDOUT_INFRA_EXIT) => (false, false, true, "INFRA_ERROR"),
        _ => (false, false, false, "FAIL"),
    };
    let symptom_summary = if ok {
        None
    } else {
        match fs::symlink_metadata(&symptom) {
            Ok(m) if m.is_file() => Some(
                String::from_utf8_lossy(&read_prefix(
                    open_regular(scratch.path(), Path::new("symptom.txt"))?,
                    8192,
                )?)
                .into_owned(),
            ),
            Ok(_) => Some("Invalid holdout symptom file".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Some("External holdout failed.".into())
            }
            Err(e) => return Err(e.into()),
        }
    };
    if dir.canonicalize()? != dir {
        return Err(VerifyError::Invalid(
            "holdout replaced evidence directory".into(),
        ));
    }
    Ok(HoldoutRunResult {
        ok,
        skipped,
        infra_error,
        status: status.into(),
        duration_ms: start.elapsed().as_millis() as u64,
        symptom_summary,
        evidence: evidence(&dir)?,
    })
}
