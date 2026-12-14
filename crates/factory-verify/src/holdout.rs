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
    run_planned_holdout(opts, None).await
}

fn approve_local_challenge(
    factory: &Path,
    repo: &str,
    challenge: &VerificationChallenge<'_>,
    raw: &str,
) -> Result<Option<tempfile::TempPath>> {
    let approvals = beneath(
        factory,
        &Path::new("state/verifier").join(repo).join("approvals"),
    )?;
    if !approvals.try_exists()? {
        return Ok(None);
    }
    let file = tempfile::NamedTempFile::new_in(&approvals)?;
    serde_json::to_writer(
        file.as_file(),
        &serde_json::json!({
            "repo": repo, "runId": challenge.plan.run_id,
            "expiresAt": chrono::Utc::now().timestamp_millis() + 240_000,
            "digest": factory_core::sha256(raw.as_bytes()),
        }),
    )?;
    file.as_file().sync_all()?;
    let path = approvals.join(format!("{}.json", challenge.nonce));
    let ticket = file.into_temp_path();
    ticket.persist_noclobber(&path).map_err(|err| err.error)?;
    Ok(Some(tempfile::TempPath::try_from_path(path)?))
}

pub async fn run_planned_holdout(
    opts: &HoldoutRunOptions<'_>,
    planned: Option<(&crate::CandidatePolicy, &factory_core::VerificationPlan)>,
) -> Result<HoldoutRunResult> {
    execute_holdout(opts, planned, None).await
}

pub async fn run_discovery_holdout(
    opts: &HoldoutRunOptions<'_>,
    plan: Option<&str>,
) -> Result<HoldoutRunResult> {
    if let Some(raw) = plan
        && (raw.len() > 16384
            || !serde_json::from_str::<serde_json::Value>(raw).is_ok_and(|value| value.is_object()))
    {
        return Err(VerifyError::Invalid(
            "QA plan must be a JSON object up to 16 KiB".into(),
        ));
    }
    execute_holdout(opts, None, plan).await
}

async fn execute_holdout(
    opts: &HoldoutRunOptions<'_>,
    planned: Option<(&crate::CandidatePolicy, &factory_core::VerificationPlan)>,
    discovery: Option<&str>,
) -> Result<HoldoutRunResult> {
    let challenge = planned.and_then(|(policy, plan)| policy.challenge(plan));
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
    if let Some(plan) = discovery {
        env.insert("FACTORY_QA_PLAN".into(), plan.into());
    }
    let _approval = if let Some(c) = &challenge {
        if opts.sandbox_mode != SandboxMode::Strict {
            return Err(VerifyError::Invalid(
                "signed verification requires strict isolation".into(),
            ));
        }
        let raw = serde_json::to_string(c)?;
        let approval = approve_local_challenge(&factory, opts.repo_name, c, &raw)?;
        env.insert("FACTORY_CHALLENGE".into(), raw);
        approval
    } else {
        None
    };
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
    if let (Some(c), Some((policy, _))) = (&challenge, planned) {
        if !ok || skipped {
            return Ok(HoldoutRunResult {
                ok: false,
                skipped,
                infra_error,
                status: status.into(),
                duration_ms: start.elapsed().as_millis() as u64,
                symptom_summary: None,
                evidence: vec![],
            });
        }
        verify_attestation(&dir, policy.verifier_key.as_deref().unwrap_or_default(), c)?;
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

#[derive(Serialize)]
pub struct VerificationChallenge<'a> {
    pub plan: &'a factory_core::VerificationPlan,
    pub nonce: factory_core::Uuid,
    pub cases: &'a std::collections::BTreeSet<String>,
    pub suite: &'a str,
}

impl crate::CandidatePolicy {
    pub fn challenge<'a>(
        &'a self,
        plan: &'a factory_core::VerificationPlan,
    ) -> Option<VerificationChallenge<'a>> {
        self.suite.as_deref().map(|suite| VerificationChallenge {
            plan,
            nonce: factory_core::Uuid::new_v4(),
            cases: &self.cases,
            suite,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attestation {
    challenge_sha256: String,
    artifact_sha256: String,
    tree: String,
    passed: Vec<String>,
}

fn decode_hex<const N: usize>(text: &str) -> Result<[u8; N]> {
    let bad = || VerifyError::Invalid("invalid verifier key encoding".into());
    if text.len() != 2 * N || !text.is_ascii() {
        return Err(bad());
    }
    let mut result = [0; N];
    for (i, b) in result.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
    }
    Ok(result)
}

fn verify_attestation(root: &Path, key: &str, challenge: &VerificationChallenge<'_>) -> Result<()> {
    let result = signed_result(root, key, &[])?;
    if result.challenge_sha256 != factory_core::sha256(&serde_json::to_vec(challenge)?) {
        return Err(VerifyError::Invalid("stale verifier response".into()));
    }
    check_cases(result, &challenge.plan.tree, challenge.cases)
}

pub fn check_recorded_attestation(
    root: &Path,
    policy: &crate::CandidatePolicy,
    tree: &str,
    evidence: &[EvidenceItem],
) -> Result<()> {
    let key = policy
        .verifier_key
        .as_deref()
        .ok_or_else(|| VerifyError::Invalid("missing verifier key".into()))?;
    if evidence.is_empty() {
        return Err(VerifyError::Invalid("missing recorded evidence".into()));
    }
    check_cases(signed_result(root, key, evidence)?, tree, &policy.cases)
}

fn signed_result(root: &Path, key: &str, evidence: &[EvidenceItem]) -> Result<Attestation> {
    let bytes = read_prefix(open_regular(root, Path::new("attestation.json"))?, 131073)?;
    let signature = read_prefix(open_regular(root, Path::new("attestation.sig"))?, 65)?;
    if bytes.len() > 131072 || signature.len() != 64 {
        return Err(VerifyError::Invalid(
            "invalid verifier response length".into(),
        ));
    }
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, decode_hex::<32>(key)?)
        .verify(&bytes, &signature)
        .map_err(|_| VerifyError::Invalid("untrusted verifier response".into()))?;
    for (name, data) in [
        ("attestation.json", &bytes),
        ("attestation.sig", &signature),
    ] {
        if !evidence.is_empty()
            && !evidence
                .iter()
                .any(|item| item.filename == name && item.sha256 == factory_core::sha256(data))
        {
            return Err(VerifyError::Invalid("evidence digest mismatch".into()));
        }
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn check_cases(
    result: Attestation,
    tree: &str,
    cases: &std::collections::BTreeSet<String>,
) -> Result<()> {
    if result.tree != tree
        || decode_hex::<32>(&result.artifact_sha256).is_err()
        || result.passed.is_empty()
        || result.passed.len() != cases.len()
        || result
            .passed
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            != *cases
    {
        return Err(VerifyError::Invalid(
            "stale or incomplete verifier response".into(),
        ));
    }
    Ok(())
}

pub fn resolve_discovery_script(root: &Path, repo: &str, checkout: &Path) -> Result<PathBuf> {
    component(repo)?;
    let file = beneath(root, &Path::new(repo).join("qa.sh"))?;
    if !file.is_file() || file.canonicalize()?.starts_with(checkout.canonicalize()?) {
        return Err(VerifyError::Invalid("missing external QA script".into()));
    }
    Ok(file)
}

#[cfg(test)]
mod attestation_tests {
    use super::*;
    use factory_core::{BlueprintKind, Uuid, VerificationPlan, sha256};
    use ring::signature::{Ed25519KeyPair, KeyPair};
    #[test]
    fn local_approval_is_scoped_to_one_exact_challenge_and_removed_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let plan = VerificationPlan::for_candidate(
            Uuid::new_v4(),
            BlueprintKind::Feature,
            "base",
            "tree",
            "policy".into(),
        );
        let cases = std::collections::BTreeSet::from(["order".to_owned()]);
        let challenge = VerificationChallenge {
            plan: &plan,
            nonce: Uuid::new_v4(),
            cases: &cases,
            suite: "orders",
        };
        let raw = serde_json::to_string(&challenge).unwrap();
        let approve = || approve_local_challenge(root.path(), "demo", &challenge, &raw);
        assert!(approve().unwrap().is_none());
        let dir = root.path().join("state/verifier/demo/approvals");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{}.json", challenge.nonce));
        let ticket = approve().unwrap().unwrap();
        let approval: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(approval["digest"], sha256(raw.as_bytes()));
        assert_eq!(approval["runId"], plan.run_id.to_string());
        assert!(approve().is_err());
        drop(ticket);
        assert!(!file.exists());
    }

    #[test]
    fn signed_proof_binds_exact_cases_and_fresh_nonce() {
        let dir = tempfile::tempdir().unwrap();
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let key = pair
            .public_key()
            .as_ref()
            .iter()
            .map(|v| format!("{v:02x}"))
            .collect::<String>();
        let plan = VerificationPlan::for_candidate(
            Uuid::new_v4(),
            BlueprintKind::Feature,
            "base",
            "tree",
            "policy".into(),
        );
        let cases = std::collections::BTreeSet::from(["order".to_owned()]);
        let mut c = VerificationChallenge {
            plan: &plan,
            nonce: Uuid::new_v4(),
            cases: &cases,
            suite: "orders",
        };
        for passed in [vec![], vec!["order", "order"], vec!["wrong"], vec!["order"]] {
            let data=serde_json::to_vec(&serde_json::json!({"challenge_sha256":sha256(&serde_json::to_vec(&c).unwrap()),"tree":"tree","artifact_sha256":sha256(b"artifact"),"passed":passed})).unwrap();
            fs::write(dir.path().join("attestation.json"), &data).unwrap();
            fs::write(dir.path().join("attestation.sig"), pair.sign(&data)).unwrap();
            assert_eq!(
                verify_attestation(dir.path(), &key, &c).is_ok(),
                passed == ["order"]
            );
        }
        let policy = crate::CandidatePolicy {
            verifier_key: Some(key.clone()),
            cases: cases.clone(),
            ..Default::default()
        };
        let mut evidence = ["attestation.json", "attestation.sig"].map(|file| EvidenceItem {
            filename: file.into(),
            media_type: "application/octet-stream".into(),
            sha256: sha256(&fs::read(dir.path().join(file)).unwrap()),
        });
        let check = |tree: &str, files: &[EvidenceItem]| {
            check_recorded_attestation(dir.path(), &policy, tree, files)
        };
        assert!(check("tree", &evidence).is_ok());
        assert!(check("different", &evidence).is_err());
        assert!(check("tree", &evidence[..1]).is_err());
        evidence[1].sha256 = sha256(b"changed");
        assert!(check("tree", &evidence).is_err());
        c.nonce = Uuid::new_v4();
        assert!(verify_attestation(dir.path(), &key, &c).is_err());
    }
}
