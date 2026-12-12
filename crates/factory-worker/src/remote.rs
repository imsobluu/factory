use crate::{
    Result, RunTaskOptions, WorkerError, WorkerStore,
    health::{self, Health},
    resources::ResourceSampler,
    runner::{execute, shutdown_signal},
    upgrade::{
        coordinator_url, endpoint, install_release, lock_installation, release_asset,
        trusted_transport, update_client,
    },
};
use factory_core::*;
use factory_sandbox::{BuildSemaphore, find_on_path};
use factory_store::SqliteStore;
use reqwest::{Client, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    future::Future,
    io::Read,
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

const MAX_EVIDENCE_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;
const WORKTREE_GC_INTERVAL: Duration = Duration::from_secs(5 * 60);

#[derive(Clone)]
pub struct RemoteWorkerConfig {
    pub server: String,
    pub token: Option<String>,
    pub worker_id: String,
    pub factory_root: PathBuf,
    pub config: Arc<FactoryConfig>,
    pub poll_interval: Duration,
    pub upgrade_executable: Option<PathBuf>,
    pub extra_tags: Vec<String>,
    pub health_bind: Option<SocketAddr>,
}
pub fn detect_host_capabilities() -> (String, String, Vec<String>) {
    let os = std::env::consts::OS.to_owned();
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        v => v,
    }
    .to_owned();
    let mut tags = vec![format!("os:{os}"), format!("arch:{arch}")];
    for (tag, bins) in [
        ("rust", &["cargo"][..]),
        ("node", &["node"]),
        ("python", &["python3", "python"]),
        ("playwright", &["playwright"]),
        ("docker", &["docker"]),
    ] {
        if bins.iter().any(|bin| find_on_path(bin).is_some()) {
            tags.push(tag.into());
        }
    }
    (os, arch, tags)
}
pub(crate) fn registration(id: &str, cfg: &FactoryConfig) -> WorkerRegistration {
    let (os, arch, mut tags) = detect_host_capabilities();
    let device = cfg.fleet.devices.get(id);
    if let Some(d) = device {
        tags.extend(d.tags.clone());
        tags.sort();
        tags.dedup();
    }
    WorkerRegistration {
        worker_id: id.into(),
        build_id: Some(build_id().into()),
        label: device.map_or(id, |d| &d.label).into(),
        os,
        arch,
        tags,
        t3_environment_id: device.and_then(|d| d.t3_environment_id.clone()),
        max_concurrency: device.map_or(cfg.factory.default_concurrency, |d| d.max_concurrency),
    }
}

#[derive(Clone)]
struct Coordinator {
    cfg: RemoteWorkerConfig,
    client: Client,
    base: Url,
    local_start: Arc<Mutex<()>>,
    account_state: Arc<crate::accounts::AccountState>,
    transcript_storage: Arc<std::sync::atomic::AtomicBool>,
}
#[derive(Serialize)]
struct RecordedTurn {
    turn: Turn,
    findings: Vec<StructuredFinding>,
}

pub(crate) struct RemoteAttempt {
    coordinator: Coordinator,
    lease: Lease,
    repo: String,
    holdout_digest: Option<String>,
    pub(crate) cancel: watch::Receiver<bool>,
    pub(crate) spent_elsewhere: f64,
}

impl RemoteAttempt {
    #[cfg(not(unix))]
    pub(crate) fn check_local_holdout_allowed(&self) -> Result<()> {
        match self.holdout_digest.as_deref() {
            None => Ok(()),
            Some(factory_core::holdout_bundle::UNAVAILABLE) => Err(WorkerError::Invalid(
                "coordinator holdout bundle unavailable".into(),
            )),
            Some(_) => Err(WorkerError::Invalid(
                "coordinator holdout bundle synchronization requires Unix".into(),
            )),
        }
    }

    #[cfg(unix)]
    pub(crate) async fn sync_holdout(
        &self,
        root: &std::path::Path,
        repo: &str,
    ) -> Result<crate::holdouts::Cache> {
        use factory_core::holdout_bundle::{DIGEST_HEADER, MAX_WIRE_BYTES};

        let digest = self.holdout_digest.as_deref();
        if digest.is_some_and(|d| d.len() != 64 || !d.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(WorkerError::Invalid(
                "coordinator holdout bundle unavailable".into(),
            ));
        }
        let cache = {
            let root = root.to_owned();
            let repo = repo.to_owned();
            tokio::task::spawn_blocking(move || crate::holdouts::Cache::lock(&root, &repo))
                .await??
        };
        let local = cache.read(repo)?;
        if let Some(digest) = digest {
            if let Some(local) = local.filter(|bundle| bundle.has_script())
                && sha256(&local.encode()?) == digest
            {
                return Ok(cache);
            }
            let c = &self.coordinator;
            if !trusted_transport(&c.base) {
                return Err(WorkerError::Invalid(
                    "holdout downloads require HTTPS or a loopback coordinator".into(),
                ));
            }
            let mut response = c
                .authenticate(c.client.get(c.url(&["holdouts", repo])?))
                .send()
                .await?
                .error_for_status()?;
            if response.status() != StatusCode::OK
                || response
                    .headers()
                    .get(DIGEST_HEADER)
                    .and_then(|h| h.to_str().ok())
                    != Some(digest)
            {
                return Err(WorkerError::Invalid(
                    "coordinator holdout digest mismatch".into(),
                ));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                if chunk.len() > MAX_WIRE_BYTES - body.len() {
                    return Err(WorkerError::Invalid(
                        "oversized coordinator holdout bundle".into(),
                    ));
                }
                body.extend_from_slice(&chunk);
            }
            cache.install(root, repo, &body, digest)?;
        } else if !local.is_some_and(|bundle| bundle.has_script()) {
            return Err(WorkerError::Invalid(
                "configured holdout unavailable; use skip_holdout to skip".into(),
            ));
        }
        Ok(cache)
    }

    pub(crate) fn start_local(
        &self,
        store: &WorkerStore,
        run: &NewRun,
        ttl: u32,
        resume: bool,
    ) -> Result<Lease> {
        let cfg = &self.coordinator.cfg;
        // An older attempt may still be starting while a new registration is being adopted.
        let _start = self
            .coordinator
            .local_start
            .lock()
            .map_err(|_| WorkerError::Invalid("local worker initialization failed".into()))?;
        store.register_local_worker(&worker_registration(cfg, &cfg.config))?;
        Ok(store.start_local_attempt(run, &cfg.worker_id, ttl, resume)?)
    }

    pub(crate) async fn submit(&self, turn: &Turn, findings: &[StructuredFinding]) -> Result<()> {
        let mut delay = Duration::ZERO;
        loop {
            match self.coordinator.turn(&self.lease, turn, findings).await {
                Err(e) if retryable(&e) => {
                    delay = next_delay(delay);
                    tokio::time::sleep(delay).await;
                }
                Ok(_) => {
                    self.coordinator
                        .upload_turn_transcript(&self.lease, &self.repo, turn.turn_id)
                        .await;
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
    }
}

#[derive(Deserialize)]
struct Heartbeat {
    leases: Vec<Lease>,
    lost_run_ids: Vec<Uuid>,
    lease_ttl_sec: u32,
    config_sha256: Option<String>,
    #[serde(default)]
    account_telemetry: bool,
    #[serde(default)]
    plan_limits_telemetry: bool,
    #[serde(default)]
    model_catalog_telemetry: bool,
    #[serde(default)]
    probe_plan_limits: Option<Vec<AgentCli>>,
    #[serde(default)]
    sync_issues_repos: Vec<String>,
    #[serde(default)]
    transcript_storage: bool,
    update: Option<ReleaseManifest>,
}

impl Coordinator {
    fn url(&self, parts: &[&str]) -> Result<Url> {
        endpoint(&self.base, parts)
    }

    fn authenticate(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.cfg.token {
            Some(token) => req.bearer_auth(token),
            None => req,
        }
    }

    async fn upload_issues(&self, snapshots: &[factory_core::RepoIssuesSnapshot]) -> Result<()> {
        if snapshots.is_empty() {
            return Ok(());
        }
        self.post(
            &["workers", &self.cfg.worker_id, "issues"],
            &json!({ "snapshots": snapshots }),
        )
        .await?;
        Ok(())
    }

    async fn fetch_catalog(&self, digest: &str) -> Result<FactoryConfig> {
        let mut response = self
            .authenticate(self.client.get(self.url(&["config"])?))
            .send()
            .await?
            .error_for_status()?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > MAX_CATALOG_BYTES - body.len() {
                return Err(WorkerError::Invalid("oversized coordinator catalog".into()));
            }
            body.extend_from_slice(&chunk);
        }
        if sha256(&body) != digest {
            return Err(WorkerError::Invalid(
                "coordinator catalog digest mismatch".into(),
            ));
        }
        let invalid = |_| WorkerError::Invalid("invalid coordinator catalog".into());
        let body = std::str::from_utf8(&body).map_err(invalid)?;
        FactoryConfig::parse(body, None)
            .map_err(|_| WorkerError::Invalid("invalid coordinator catalog".into()))
    }

    async fn refresh_catalog(
        &self,
        observed: &str,
        fetched: &mut Option<(String, FactoryConfig)>,
        applied: Option<&(String, Option<String>)>,
    ) -> Result<Option<CatalogUpdate>> {
        if fetched
            .as_ref()
            .is_none_or(|(digest, _)| digest != observed)
        {
            *fetched = Some((observed.to_owned(), self.fetch_catalog(observed).await?));
        }
        let Some((digest, base)) = fetched else {
            return Err(WorkerError::Invalid("missing fetched catalog".into()));
        };
        let local = FactoryConfig::read_local(&self.cfg.factory_root)
            .map_err(|_| WorkerError::Invalid("could not read worker overrides".into()))?;
        if applied.is_some_and(|(sha, previous)| sha == digest && *previous == local) {
            return Ok(None);
        }
        let mut config = shared_config(
            &self.cfg.factory_root,
            base.clone(),
            &self.cfg.config,
            local.as_deref(),
        )?;
        config.accounts.clone_from(&self.cfg.config.accounts);
        let registration = worker_registration(&self.cfg, &config);
        if !valid_capability_tags(&registration.tags) {
            return Err(WorkerError::Invalid("invalid catalog worker tags".into()));
        }
        Ok(Some(CatalogUpdate {
            config,
            registration,
            version: (digest.clone(), local),
        }))
    }

    async fn post(&self, parts: &[&str], body: &impl Serialize) -> Result<Response> {
        let req = self.authenticate(self.client.post(self.url(parts)?).json(body));
        Ok(req.send().await?.error_for_status()?)
    }
    async fn beat(
        &self,
        lease: Option<&Lease>,
        resources: Option<WorkerResources>,
        accounts: Option<Vec<AccountTelemetry>>,
        plan_limits: Option<Vec<ProviderPlanLimits>>,
        model_catalogs: Option<Vec<ProviderModelCatalog>>,
    ) -> Result<Heartbeat> {
        #[derive(Serialize)]
        struct Body<'a> {
            leases: &'a [&'a Lease],
            #[serde(skip_serializing_if = "Option::is_none")]
            resources: Option<WorkerResources>,
            #[serde(skip_serializing_if = "Option::is_none")]
            accounts: Option<Vec<AccountTelemetry>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            plan_limits: Option<Vec<ProviderPlanLimits>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            model_catalogs: Option<Vec<ProviderModelCatalog>>,
        }
        let reply: Heartbeat = self
            .post(
                &["workers", &self.cfg.worker_id, "heartbeat"],
                &Body {
                    leases: lease.as_slice(),
                    resources,
                    accounts,
                    plan_limits,
                    model_catalogs,
                },
            )
            .await?
            .json()
            .await?;
        if let Some(l) = lease
            && (reply.lost_run_ids.contains(&l.run_id)
                || !reply.leases.iter().any(|r| {
                    r.run_id == l.run_id && r.token == l.token && r.worker_id == l.worker_id
                }))
        {
            return Err(WorkerError::Stopped(RunStatus::Interrupted));
        }
        if reply.lease_ttl_sec == 0 {
            return Err(WorkerError::Invalid("invalid coordinator lease TTL".into()));
        }
        Ok(reply)
    }
    async fn events(&self, lease: &Lease, store: &WorkerStore, seq: &mut i64) -> Result<()> {
        let id = lease.run_id.to_string();
        for event in store.events(lease.run_id)? {
            if event.sequence <= *seq {
                continue;
            }
            if !matches!(
                event.phase,
                RunPhase::Queued | RunPhase::Failed | RunPhase::Done
            ) {
                self.post(
                    &["runs", &id, "events"],
                    &json!({"lease":lease,"phase":event.phase,"message":event.message}),
                )
                .await?;
            }
            *seq = event.sequence;
        }
        Ok(())
    }
    async fn post_budget_exceeded(&self, lease: &Lease) -> Result<()> {
        self.post(
            &["runs", &lease.run_id.to_string(), "complete"],
            &json!({"lease":lease, "status":RunStatus::BudgetExceeded}),
        )
        .await?;
        Ok(())
    }

    async fn turn(
        &self,
        lease: &Lease,
        turn: &Turn,
        findings: &[StructuredFinding],
    ) -> Result<UsageMetrics> {
        Ok(self
            .post(
                &["runs", &lease.run_id.to_string(), "turns"],
                &json!({"lease":lease, "turn":turn, "findings":findings}),
            )
            .await?
            .json()
            .await?)
    }
    fn local_turns(id: Uuid, store: &WorkerStore) -> Result<Vec<RecordedTurn>> {
        let turns = store.turns(id)?;
        let mut findings = std::collections::BTreeMap::<Uuid, Vec<StructuredFinding>>::new();
        for f in store
            .findings(None, Some(id), None, u32::MAX)?
            .into_iter()
            .rev()
        {
            findings.entry(f.turn_id).or_default().push(f.finding);
        }
        Ok(turns
            .into_iter()
            .map(|turn| {
                let findings = findings.remove(&turn.turn_id).unwrap_or_default();
                RecordedTurn { turn, findings }
            })
            .collect())
    }
    async fn upload_evidence(&self, claim: &ClaimedRun, proof: &ProofPacket) -> Result<()> {
        if proof.holdout.evidence.is_empty() {
            return Ok(());
        }
        let id = claim.lease.run_id;
        let evidence_dir = self
            .cfg
            .factory_root
            .join("runs")
            .join(format!("{}-{id}", claim.run.request.repo))
            .join("evidence");
        if !std::fs::symlink_metadata(&evidence_dir).is_ok_and(|m| m.file_type().is_dir()) {
            return Ok(());
        }
        let lease_header = serde_json::to_string(&claim.lease)?;
        for item in &proof.holdout.evidence {
            let name = &item.filename;
            if name.is_empty()
                || name.len() > 255
                || name.starts_with('.')
                || name.contains("..")
                || name.contains(['/', '\\', '\0', ':'])
            {
                tracing::warn!(run_id = %id, filename = %name, "skipping unsafe evidence filename");
                continue;
            }
            let path = evidence_dir.join(name);
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                tracing::warn!(run_id = %id, filename = %name, "evidence file missing locally");
                continue;
            };
            if !meta.file_type().is_file() || meta.len() > MAX_EVIDENCE_UPLOAD_BYTES {
                tracing::warn!(run_id = %id, filename = %name, "skipping non-regular or oversized evidence");
                continue;
            }
            let file = std::fs::File::open(&path)?;
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            file.take(MAX_EVIDENCE_UPLOAD_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > MAX_EVIDENCE_UPLOAD_BYTES {
                tracing::warn!(run_id = %id, filename = %name, "skipping oversized evidence");
                continue;
            }
            let digest = sha256(&bytes);
            if !digest.eq_ignore_ascii_case(&item.sha256) {
                tracing::warn!(run_id = %id, filename = %name, "evidence digest mismatch; skipping upload");
                continue;
            }
            let mut url = self.base.clone();
            url.path_segments_mut()
                .map_err(|_| WorkerError::Invalid("invalid coordinator base".into()))?
                .pop_if_empty()
                .extend(["api", "v1", "runs", &id.to_string(), "evidence", name]);
            let mut req = self
                .client
                .put(url)
                .header("x-factory-lease", &lease_header)
                .header("x-factory-sha256", &digest)
                .header("content-type", item.media_type.as_str())
                .body(bytes);
            if let Some(token) = &self.cfg.token {
                req = req.bearer_auth(token);
            }
            req.send().await?.error_for_status()?;
        }
        Ok(())
    }
    async fn upload_turn_transcript(&self, lease: &Lease, repo: &str, turn_id: Uuid) {
        if !self
            .transcript_storage
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let dir = self
            .cfg
            .factory_root
            .join("runs")
            .join(format!("{repo}-{}", lease.run_id))
            .join("transcripts");
        for ext in ["jsonl", "json"] {
            let name = format!("{turn_id}.{ext}");
            let path = dir.join(&name);
            if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) {
                self.upload_transcript_file(lease, &name, &path).await;
                return;
            }
        }
    }

    async fn upload_transcript_file(&self, lease: &Lease, name: &str, path: &std::path::Path) {
        const MAX_TRANSCRIPT_UPLOAD_BYTES: u64 = 16 * 1024 * 1024;
        let content_type = if name.ends_with(".jsonl") {
            "application/x-ndjson; charset=utf-8"
        } else if name.ends_with(".json") {
            "application/json; charset=utf-8"
        } else {
            return;
        };
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return;
        };
        if !meta.file_type().is_file() || meta.len() > MAX_TRANSCRIPT_UPLOAD_BYTES {
            return;
        }
        let Ok(file) = std::fs::File::open(path) else {
            return;
        };
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        if file
            .take(MAX_TRANSCRIPT_UPLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_TRANSCRIPT_UPLOAD_BYTES
        {
            return;
        }
        let Ok(lease_header) = serde_json::to_string(lease) else {
            return;
        };
        let digest = sha256(&bytes);
        let id = lease.run_id;
        let mut url = self.base.clone();
        let Ok(mut segments) = url.path_segments_mut() else {
            return;
        };
        segments
            .pop_if_empty()
            .extend(["api", "v1", "runs", &id.to_string(), "transcripts", name]);
        drop(segments);
        let mut req = self
            .client
            .put(url)
            .header("x-factory-lease", &lease_header)
            .header("x-factory-sha256", &digest)
            .header("content-type", content_type)
            .body(bytes);
        if let Some(token) = &self.cfg.token {
            req = req.bearer_auth(token);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => {
                tracing::warn!(run_id = %id, filename = %name, status = %resp.status(), "transcript upload rejected");
            }
            Err(e) => {
                tracing::warn!(run_id = %id, filename = %name, error = %e, "transcript upload failed");
            }
        }
    }

    async fn upload_transcripts(&self, claim: &ClaimedRun) {
        if !self
            .transcript_storage
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let id = claim.lease.run_id;
        let transcripts_dir = self
            .cfg
            .factory_root
            .join("runs")
            .join(format!("{}-{id}", claim.run.request.repo))
            .join("transcripts");
        if !std::fs::symlink_metadata(&transcripts_dir).is_ok_and(|m| m.file_type().is_dir()) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&transcripts_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            self.upload_transcript_file(&claim.lease, &name, &entry.path())
                .await;
        }
    }

    async fn complete(&self, claim: &ClaimedRun, store: &WorkerStore) -> Result<()> {
        let id = claim.lease.run_id;
        let record = store.get_run(id)?;
        let proof = record.as_ref().and_then(|r| r.proof_packet.as_ref());
        if let Some(proof) = proof {
            self.upload_evidence(claim, proof).await?;
        }
        self.upload_transcripts(claim).await;
        let status = proof.map_or(RunStatus::InfraError, |p| p.status);
        let turns = Self::local_turns(id, store)?;
        self.post(
            &["runs", &id.to_string(), "complete"],
            &json!({"lease":claim.lease,"status":status,"proof":proof,"turns":turns}),
        )
        .await?;
        Ok(())
    }
}
struct CatalogUpdate {
    config: FactoryConfig,
    registration: WorkerRegistration,
    version: (String, Option<String>),
}

fn shared_config(
    root: &std::path::Path,
    mut shared: FactoryConfig,
    local: &FactoryConfig,
    overrides: Option<&str>,
) -> Result<FactoryConfig> {
    let invalid = || WorkerError::Invalid("invalid merged worker configuration".into());
    // Startup config already includes the override file that was present at launch.
    // Reload repo paths so deleting an override restores the worker's current base path.
    let disk_base = match std::fs::read_to_string(root.join("factory.toml")) {
        Ok(base) => Some(toml::from_str::<toml::Table>(&base).map_err(|_| invalid())?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let mut overlay: toml::Table =
        toml::from_str(overrides.unwrap_or_default()).map_err(|_| invalid())?;
    let mut overrides = overlay.get_mut("repos").and_then(toml::Value::as_table_mut);
    for (name, repo) in &mut shared.repos {
        if !holdout_bundle::valid_component(name) {
            return Err(invalid());
        }
        if let Some(fields) = overrides
            .as_deref_mut()
            .and_then(|repos| repos.get_mut(name))
            .and_then(toml::Value::as_table_mut)
        {
            fields.retain(|key, value| key == "path" && value.as_str() != Some(""));
            if fields.contains_key("path") {
                continue;
            }
        }
        let worker_path = match &disk_base {
            Some(base) => base
                .get("repos")
                .and_then(|r| r.get(name))
                .and_then(|r| r.get("path"))
                .and_then(toml::Value::as_str)
                .map(std::path::Path::new),
            None => local.repos.get(name).map(|r| r.path.as_path()),
        };
        if let Some(path) = worker_path
            && !path.as_os_str().is_empty()
            && root.join(expand_home(path)).is_dir()
        {
            repo.path = path.into();
        } else if repo.path.as_os_str().is_empty() || !root.join(expand_home(&repo.path)).is_dir() {
            repo.path = PathBuf::from("repos").join(name.as_str());
        }
    }
    for (name, repo) in &local.repos {
        shared
            .repos
            .entry(name.clone())
            .or_insert_with(|| repo.clone());
    }
    // Worker execution policy remains host-controlled.
    shared.review.clone_from(&local.review);
    shared.factory.default_builder = local.factory.default_builder;
    shared.proxy.clone_from(&local.proxy);
    shared.server.clone_from(&local.server);
    shared
        .factory
        .holdouts_dir
        .clone_from(&local.factory.holdouts_dir);
    shared.factory.sandbox_mode = local.factory.sandbox_mode;
    shared.factory.cargo_build_jobs = local.factory.cargo_build_jobs;
    shared.factory.heavy_build_slots = local.factory.heavy_build_slots;
    shared.factory.light_build_slots = local.factory.light_build_slots;
    shared.factory.hydrate_worktrees = local.factory.hydrate_worktrees;
    shared.factory.worktree_gc_enabled = local.factory.worktree_gc_enabled;
    shared.factory.worktree_retention_hours = local.factory.worktree_retention_hours;
    shared.factory.failed_worktree_retention_hours = local.factory.failed_worktree_retention_hours;
    let base = shared.catalog_toml().map_err(|_| invalid())?;
    let overlay = toml::to_string(&overlay).map_err(|_| invalid())?;
    let config = FactoryConfig::parse_at(root, &base, Some(&overlay)).map_err(|_| invalid())?;
    config
        .factory
        .sandbox_mode
        .for_run(false)
        .map_err(|_| WorkerError::Invalid("remote workers require strict sandbox mode".into()))?;
    Ok(config)
}

fn worker_registration(cfg: &RemoteWorkerConfig, config: &FactoryConfig) -> WorkerRegistration {
    let mut reg = registration(&cfg.worker_id, config);
    if !config.fleet.devices.contains_key(&cfg.worker_id) {
        reg.max_concurrency = 1;
    }
    reg.tags.extend(cfg.extra_tags.iter().cloned());
    reg.tags.sort();
    reg.tags.dedup();
    reg
}

fn retryable(e: &WorkerError) -> bool {
    matches!(e,WorkerError::Http(e) if e.is_connect() || e.is_timeout() || e.is_body() || e.is_request() && e.status().is_none() || e.status().is_some_and(|s|s.is_server_error() || s==StatusCode::TOO_MANY_REQUESTS))
}

async fn acquire_build_slot(
    slots: &BuildSemaphore,
    class: BuildClass,
    cancel: &mut watch::Receiver<bool>,
) -> Result<tokio::sync::OwnedSemaphorePermit> {
    if *cancel.borrow() {
        return Err(WorkerError::Stopped(RunStatus::Interrupted));
    }
    tokio::select! {
        permit = slots.acquire(class) => {
            permit.map_err(|e| WorkerError::Invalid(e.to_string()))
        }
        changed = cancel.changed() => {
            let _ = changed;
            Err(WorkerError::Stopped(RunStatus::Interrupted))
        }
    }
}

async fn handle_claim(
    c: &Coordinator,
    claim: ClaimedRun,
    holdout_digest: Option<String>,
    store: Arc<WorkerStore>,
    slots: Arc<BuildSemaphore>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let lease = &claim.lease;
    let id = lease.run_id;
    if claim.run.request.run_id != id || lease.worker_id != c.cfg.worker_id {
        return Err(WorkerError::Invalid("claim identity mismatch".into()));
    }
    let policy = &claim.run.request.options;
    if !policy.budget.allows_turn(claim.run.usage.cost_usd) {
        return c.post_budget_exceeded(lease).await;
    }
    let rejection = if policy.unsafe_no_sandbox || policy.allow_config_edit {
        Some("sandbox and protected-config overrides require local execution")
    } else if !c.cfg.config.repos.contains_key(&claim.run.request.repo) {
        Some("repository is not configured on this worker")
    } else if policy.execution.no_proxy && c.cfg.config.proxy.enabled {
        Some("worker configuration requires the credential proxy")
    } else {
        None
    };
    if let Some(reason) = rejection {
        c.post(
            &["runs", &id.to_string(), "events"],
            &json!({"lease":lease,"phase":RunPhase::Building,"message":reason}),
        )
        .await?;
        c.post(
            &["runs", &id.to_string(), "complete"],
            &json!({"lease":lease,"status":RunStatus::InfraError}),
        )
        .await?;
        return Ok(());
    }
    let (cancel, rx) = watch::channel(false);
    let mut seq = 0;
    let previous = store.get_run(id)?;
    if previous
        .as_ref()
        .is_some_and(|r| r.request != claim.run.request)
    {
        return Err(WorkerError::Invalid("local run identity mismatch".into()));
    }
    // Reconcile the local ledger first: its turns may overlap any previous coordinator attempt.
    let mut spent = claim.run.usage.cost_usd;
    if previous.is_some() {
        for recorded in Coordinator::local_turns(id, store.as_ref())? {
            spent = c
                .turn(lease, &recorded.turn, &recorded.findings)
                .await?
                .cost_usd;
        }
        if !policy.budget.allows_turn(spent) {
            return c.post_budget_exceeded(lease).await;
        }
    }
    let build_class = c
        .cfg
        .config
        .repos
        .get(&claim.run.request.repo)
        .map_or(BuildClass::Light, |r| r.build_class);
    let mut slot_cancel = rx.clone();
    let attempt = RemoteAttempt {
        coordinator: c.clone(),
        lease: lease.clone(),
        repo: claim.run.request.repo.clone(),
        holdout_digest,
        cancel: rx,
        spent_elsewhere: (spent - previous.as_ref().map_or(0., |r| r.usage.cost_usd)).max(0.),
    };
    let lease_credentials: Arc<dyn crate::coordinator_auth::LeaseCredentialProvider> = Arc::new(
        crate::coordinator_auth::HttpLeaseCredentialProvider::with_client(
            c.client.clone(),
            c.base.as_str(),
            c.cfg.worker_id.clone(),
            c.cfg.token.clone(),
        )?,
    );
    let opts = RunTaskOptions::new(
        c.cfg.factory_root.clone(),
        c.cfg.config.clone(),
        claim.run.request.clone(),
    );
    let opts = RunTaskOptions {
        worker_id: c.cfg.worker_id.clone(),
        account_state: c.account_state.clone(),
        lease_credentials: Some(lease_credentials),
        lease_token: Some(lease.token),
        ..opts
    };
    // Renew before starting local work. The coordinator's TTL avoids client wall-clock skew.
    let start = tokio::time::Instant::now();
    let ttl = Duration::from_secs(
        c.beat(Some(lease), None, None, None, None)
            .await?
            .lease_ttl_sec
            .into(),
    );
    let mut deadline = start + ttl;
    let interval = Duration::from_secs(c.cfg.config.factory.heartbeat_interval_sec.max(1).into());
    let mut heartbeat = interval.min(ttl / 3);
    let local = store.clone();
    if slots.available(build_class) == 0 {
        let _ = c
            .post(
                &["runs", &id.to_string(), "events"],
                &json!({"lease":lease,"phase":RunPhase::Queued,"message":"waiting for build slot"}),
            )
            .await;
    }
    let handle = tokio::runtime::Handle::current();
    let mut job = tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            if previous
                .as_ref()
                .is_some_and(|r| r.status.is_terminal() && r.proof_packet.is_some())
            {
                return Ok(());
            }
            let _slot = acquire_build_slot(&slots, build_class, &mut slot_cancel).await?;
            execute(opts, local.as_ref(), previous.is_some(), Some(attempt))
                .await
                .map(|_| ())
        })
    });
    let mut delay = Duration::ZERO;
    let mut finished = false;
    let result = loop {
        let renew = async {
            tokio::time::sleep(delay).await;
            let sent = tokio::time::Instant::now();
            c.beat(Some(lease), None, None, None, None)
                .await
                .map(|reply| (sent, Duration::from_secs(reply.lease_ttl_sec.into())))
        };
        let renewal = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => break Ok(()),
            _ = async { let _ = stop.wait_for(|v| *v).await; } => {
                cancel.send_replace(true);
                if !finished {
                    let _ = (&mut job).await?;
                    finished = true;
                }
                c.events(lease, store.as_ref(), &mut seq).await?;
                break c.complete(&claim, store.as_ref()).await;
            }
            result = &mut job, if !finished => {
                match result? {
                    Ok(()) => {}
                    Err(WorkerError::QuotaDeferred { retry_after, reason }) => {
                        tracing::info!(
                            run_id = %id,
                            retry_after,
                            %reason,
                            "run deferred for quota auto-resume"
                        );
                        finished = true;
                        break Ok(());
                    }
                    Err(error) => {
                        tracing::error!(run_id = %id, %error, "local run failed");
                    }
                }
                finished = true;
                delay = Duration::ZERO;
                continue;
            }
            result = renew => result,
        };
        let result = match renewal {
            Ok((sent, ttl)) => {
                deadline = sent + ttl;
                heartbeat = interval.min(ttl / 3);
                let submission = async {
                    c.events(lease, store.as_ref(), &mut seq).await?;
                    if finished {
                        c.complete(&claim, store.as_ref()).await?;
                    }
                    Ok::<_, WorkerError>(())
                };
                match tokio::time::timeout_at(deadline, submission).await {
                    Ok(r) => r,
                    Err(_) => break Ok(()),
                }
            }
            Err(e) => Err(e),
        };
        match result {
            Ok(()) if finished => break Ok(()),
            Ok(()) => delay = heartbeat,
            Err(e) if retryable(&e) => delay = next_delay(delay).min(heartbeat),
            Err(WorkerError::Stopped(RunStatus::Interrupted)) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    cancel.send_replace(true);
    if !finished {
        let _ = job.await?;
    }
    result
}

fn next_delay(previous: Duration) -> Duration {
    (previous * 2).clamp(Duration::from_millis(250), Duration::from_secs(30))
}

pub async fn run_remote_worker(
    cfg: RemoteWorkerConfig,
    store: Arc<SqliteStore>,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<()> {
    let listener = match cfg.health_bind {
        Some(addr) => Some(health::bind(addr).await?),
        None => None,
    };
    run_worker(cfg, store, shutdown, listener).await
}

async fn run_worker(
    cfg: RemoteWorkerConfig,
    store: Arc<SqliteStore>,
    shutdown: impl Future<Output = ()> + Send,
    listener: Option<tokio::net::TcpListener>,
) -> Result<()> {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (health_tx, health_rx) = watch::channel(Health::default());
    let worker = async {
        let result = run_daemon(&cfg, store, shutdown, &shutdown_tx, &health_tx).await;
        shutdown_tx.send_replace(true);
        result
    };
    if let Some(listener) = listener {
        tracing::info!(addr = %listener.local_addr()?, "worker health listener started");
        let (result, health_result) = tokio::join!(
            worker,
            health::serve(listener, cfg.worker_id.clone(), health_rx, shutdown_rx),
        );
        result.and(health_result)
    } else {
        worker.await
    }
}

/// A refresh covers every local login of the requested providers. Replacing the
/// whole set also evicts a former login's fingerprint after a sign-out or switch.
fn replace_plan_limits(
    cache: &mut Vec<ProviderPlanLimits>,
    providers: &[AgentCli],
    fresh: Vec<ProviderPlanLimits>,
) {
    cache.retain(|entry| !providers.contains(&entry.provider));
    cache.extend(fresh);
    cache.sort_by(|a, b| (a.provider, &a.pool_account_id).cmp(&(b.provider, &b.pool_account_id)));
}

async fn run_daemon(
    cfg: &RemoteWorkerConfig,
    store: Arc<SqliteStore>,
    shutdown: impl Future<Output = ()> + Send,
    shutdown_tx: &watch::Sender<bool>,
    health_tx: &watch::Sender<Health>,
) -> Result<()> {
    let base = coordinator_url(&cfg.server)?;
    let updater = if let Some(executable) = &cfg.upgrade_executable
        && trusted_transport(&base)
        && release_asset().is_ok()
    {
        match lock_installation(executable) {
            Ok(lock) => Some((executable, lock, update_client()?)),
            Err(WorkerError::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                tracing::warn!(%e, "worker executable directory does not permit upgrades");
                None
            }
            Err(e) => return Err(e),
        }
    } else {
        None
    };
    let c = Coordinator {
        client: Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?,
        cfg: cfg.clone(),
        base,
        local_start: Arc::new(Mutex::new(())),
        account_state: Arc::default(),
        transcript_storage: Arc::default(),
    };
    let mut config = cfg.config.clone();
    let mut reg = worker_registration(cfg, &config);
    let installed = AgentCli::ALL
        .map(|cli| (cli, find_on_path(cli.binary()).is_some()))
        .into_iter()
        .filter_map(|(cli, found)| found.then_some(cli))
        .collect::<Vec<_>>();
    let cli_auth_providers = crate::cli_auth_worker::detect_cli_auth_providers();
    let shutdown_rx = shutdown_tx.subscribe();
    let slots = Arc::new(BuildSemaphore::from_defaults(&config.factory));
    let mut jobs = tokio::task::JoinSet::new();
    let mut auth_jobs = tokio::task::JoinSet::new();
    let mut sweep: Option<tokio::task::JoinHandle<Result<()>>> = None;
    let daemon = async {
        let mut sampler = ResourceSampler::default();
        let mut next_sample = tokio::time::Instant::now();
        let mut registered = false;
        let mut auth_jobs_supported = !cli_auth_providers.is_empty();
        let mut next_auth_job_poll = tokio::time::Instant::now();
        let mut account_telemetry = false;
        let mut plan_limits_telemetry = false;
        let mut model_catalog_telemetry = false;
        let mut coordinator_plan_limits_clock = false;
        let mut pending_plan_limits_probe: Vec<AgentCli> = Vec::new();
        let mut pending_issues_repos: Vec<String> = Vec::new();
        let mut issues_sync_job: Option<tokio::task::JoinHandle<()>> = None;
        let mut cached_plan_limits: Option<Vec<ProviderPlanLimits>> = None;
        // Dropping the set cancels an in-flight batch, including queued profile probes.
        let mut plan_limits_job =
            tokio::task::JoinSet::<(Vec<AgentCli>, Vec<ProviderPlanLimits>)>::new();
        let mut next_plan_limits_probe = tokio::time::Instant::now();
        let mut fetched = None;
        let mut applied = None;
        let mut catalog_seen = false;
        let mut warned = false;
        let mut delay = Duration::ZERO;
        let mut retry_upgrade_at = tokio::time::Instant::now();
        let mut next_sweep = tokio::time::Instant::now();
        'poll: loop {
            if *shutdown_rx.borrow() {
                return Ok(());
            }
            let iteration = async {
                if !registered {
                    c.post(&["workers", "register"], &reg).await?;
                    registered = true;
                }
                // Use the daemon heartbeat to track worker registration and connectivity.
                // Per-run renewals can fail independently when the coordinator revokes a lease.
                let now = tokio::time::Instant::now();
                if let Some(result) = plan_limits_job.try_join_next() {
                    if let Ok((providers, probed)) = result {
                        let cache = cached_plan_limits.get_or_insert_with(Vec::new);
                        replace_plan_limits(cache, &providers, probed);
                        c.account_state.update_ambient_plans(cache);
                    }
                    next_plan_limits_probe = now + Duration::from_secs(300);
                }
                if (plan_limits_telemetry || model_catalog_telemetry)
                    && plan_limits_job.is_empty()
                    && !installed.is_empty()
                {
                    let to_probe = if cached_plan_limits.is_none() {
                        // Startup probe so the Coordinator learns installed providers & account IDs.
                        installed.clone()
                    } else if !pending_plan_limits_probe.is_empty() {
                        std::mem::take(&mut pending_plan_limits_probe)
                    } else if !coordinator_plan_limits_clock && now >= next_plan_limits_probe {
                        // Fallback for older Coordinators without single-clock election.
                        installed.clone()
                    } else {
                        // Another worker may keep winning the election for a shared login.
                        // Re-check this host before its cached identity expires at 10 min.
                        let epoch = chrono::Utc::now().timestamp();
                        let mut overdue = Vec::new();
                        for plan in cached_plan_limits.iter().flatten() {
                            if epoch.saturating_sub(plan.checked_at) >= 540
                                && !overdue.contains(&plan.provider)
                            {
                                overdue.push(plan.provider);
                            }
                        }
                        overdue
                    };
                    if !to_probe.is_empty() {
                        // Catalog refresh preserves local profile paths and updates protected repositories.
                        let effective = config.clone();
                        let root = cfg.factory_root.clone();
                        plan_limits_job.spawn(async move {
                            let limits = crate::plan_limits::probe_installed_plan_limits(
                                &to_probe, effective, root,
                            )
                            .await;
                            (to_probe, limits)
                        });
                    }
                }
                if issues_sync_job.as_ref().is_some_and(|j| j.is_finished())
                    && let Some(job) = issues_sync_job.take()
                {
                    let _ = job.await;
                }
                if issues_sync_job.is_none() && !pending_issues_repos.is_empty() {
                    let repo_targets: Vec<(String, factory_core::RepoConfig)> =
                        std::mem::take(&mut pending_issues_repos)
                            .into_iter()
                            .filter_map(|name| {
                                config.repos.get(&name).cloned().map(|cfg| (name, cfg))
                            })
                            .collect();
                    if !repo_targets.is_empty() {
                        let uploader = c.clone();
                        issues_sync_job = Some(tokio::spawn(async move {
                            let mut snapshots = Vec::with_capacity(repo_targets.len());
                            for (name, repo_cfg) in repo_targets {
                                if let Some(snap) =
                                    crate::issues::fetch_repo_issues(&name, &repo_cfg).await
                                {
                                    snapshots.push(snap);
                                }
                            }
                            if let Err(e) = uploader.upload_issues(&snapshots).await {
                                tracing::warn!(%e, "worker issue snapshot upload failed");
                            }
                        }));
                    }
                }
                let resources = if now >= next_sample {
                    next_sample =
                        now + Duration::from_secs(config.factory.heartbeat_interval_sec.into());
                    sampler.sample(&cfg.factory_root)
                } else {
                    None
                };
                let accounts =
                    account_telemetry.then(|| c.account_state.snapshot(&config, &installed));
                let plan_limits = plan_limits_telemetry.then(|| {
                    let mut plans = cached_plan_limits.clone().unwrap_or_default();
                    plans.extend(c.account_state.managed_plans());
                    plans
                });
                let model_catalogs = model_catalog_telemetry
                    .then(crate::plan_limits::cached_model_catalogs)
                    .filter(|catalogs| !catalogs.is_empty());
                let mut beat = c
                    .beat(
                        None,
                        resources.clone(),
                        accounts,
                        plan_limits,
                        model_catalogs,
                    )
                    .await;
                if (account_telemetry || plan_limits_telemetry || model_catalog_telemetry)
                    && matches!(&beat, Err(WorkerError::Http(e)) if e.status() == Some(StatusCode::BAD_REQUEST))
                {
                    // A Coordinator rollback can restore the strict legacy heartbeat body.
                    beat = c.beat(None, resources, None, None, None).await;
                }
                health_tx.send_modify(|health| match &beat {
                    Ok(reply) => health.record_heartbeat(reply.lease_ttl_sec),
                    Err(_) => health.disconnect(),
                });
                let beat = beat?;
                account_telemetry = beat.account_telemetry;
                plan_limits_telemetry = beat.plan_limits_telemetry;
                model_catalog_telemetry = beat.model_catalog_telemetry;
                if let Some(requested) = beat.probe_plan_limits {
                    coordinator_plan_limits_clock = true;
                    for cli in requested {
                        if installed.contains(&cli) && !pending_plan_limits_probe.contains(&cli) {
                            pending_plan_limits_probe.push(cli);
                        }
                    }
                }
                for repo_name in beat.sync_issues_repos {
                    if config.repos.contains_key(&repo_name)
                        && !pending_issues_repos.contains(&repo_name)
                    {
                        pending_issues_repos.push(repo_name);
                    }
                }
                c.transcript_storage.store(
                    beat.transcript_storage,
                    std::sync::atomic::Ordering::Relaxed,
                );
                while auth_jobs.try_join_next().is_some() {}
                if auth_jobs_supported
                    && auth_jobs.len() < crate::cli_auth_worker::MAX_CONCURRENT_AUTH_JOBS
                    && now >= next_auth_job_poll
                    && !*shutdown_rx.borrow()
                {
                    next_auth_job_poll = now + crate::cli_auth_worker::AUTH_JOB_POLL_INTERVAL;
                    match crate::cli_auth_worker::claim_auth_job(
                        &c.client,
                        &c.base,
                        cfg.token.as_deref(),
                        &cfg.worker_id,
                        &cli_auth_providers,
                    )
                    .await
                    {
                        crate::cli_auth_worker::AuthJobClaimOutcome::Claimed(job) => {
                            let client = c.client.clone();
                            let base_url = c.base.as_str().to_owned();
                            let token = cfg.token.clone();
                            let worker_id = cfg.worker_id.clone();
                            auth_jobs.spawn(async move {
                                crate::cli_auth_worker::run_delegated_cli_auth_job(
                                    client, base_url, token, worker_id, job, None,
                                )
                                .await;
                            });
                        }
                        crate::cli_auth_worker::AuthJobClaimOutcome::NoneAvailable => {}
                        crate::cli_auth_worker::AuthJobClaimOutcome::Unsupported => {
                            auth_jobs_supported = false;
                        }
                        crate::cli_auth_worker::AuthJobClaimOutcome::Error(err) => {
                            tracing::debug!(error = %err, "delegated auth job claim failed");
                        }
                    }
                }
                if sweep.as_ref().is_some_and(|job| !job.is_finished()) {
                    return Ok(false);
                }
                if let Some(job) = sweep.take() {
                    match job.await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => tracing::warn!(%e, "worker worktree GC failed"),
                        Err(e) => tracing::warn!(%e, "worker worktree GC task failed"),
                    }
                }
                if jobs.is_empty()
                    && let (Some((executable, _lock, client)), Some(update)) =
                        (&updater, beat.update)
                    && update.target_version != build_id()
                    && !*shutdown_rx.borrow()
                    && tokio::time::Instant::now() >= retry_upgrade_at
                {
                    let install =
                        install_release(client, &c.base, cfg.token.as_deref(), executable, &update);
                    let mut stop = shutdown_rx.clone();
                    tokio::select! {
                        _ = stop.wait_for(|v| *v) => return Ok(true),
                        result = install => match result {
                            Ok(true) => {
                                tracing::info!(target_version = %update.target_version, "worker upgraded; restarting through supervisor");
                                return Ok(true);
                            }
                            Ok(false) => {}
                            Err(e) => {
                                tracing::warn!(%e, "worker upgrade failed");
                                retry_upgrade_at = tokio::time::Instant::now() + Duration::from_secs(60);
                            }
                        }
                    }
                }
                let observed = beat.config_sha256;
                if let Some(observed) = &observed {
                    catalog_seen = true;
                    match c
                        .refresh_catalog(observed, &mut fetched, applied.as_ref())
                        .await
                    {
                        Ok(Some(update)) => {
                            if update.registration != reg {
                                c.post(&["workers", "register"], &update.registration)
                                    .await?;
                            }
                            config = Arc::new(update.config);
                            reg = update.registration;
                            applied = Some(update.version);
                            warned = false;
                        }
                        Ok(None) => warned = false,
                        Err(_) => {
                            if !warned {
                                tracing::warn!(
                                    "coordinator catalog refresh failed; retaining previous configuration"
                                );
                                warned = true;
                            }
                            return Ok(false);
                        }
                    }
                } else if catalog_seen {
                    if !warned {
                        tracing::warn!(
                            "coordinator stopped advertising its catalog; retaining previous configuration"
                        );
                        warned = true;
                    }
                    return Ok(false);
                }
                if jobs.len() < reg.max_concurrency as usize {
                    let mut request = json!({"tags":reg.tags});
                    if let Some(digest) = &observed {
                        request["config_sha256"] = json!(digest);
                    }
                    let r = c
                        .post(&["workers", &cfg.worker_id, "claim"], &request)
                        .await?;
                    if r.status() != StatusCode::NO_CONTENT {
                        let holdout_digest = r
                            .headers()
                            .get(factory_core::holdout_bundle::DIGEST_HEADER)
                            .map(|value| {
                                value
                                    .to_str()
                                    .unwrap_or(factory_core::holdout_bundle::UNAVAILABLE)
                                    .to_owned()
                            });
                        let claim = r.json::<ClaimedRun>().await?;
                        let mut attempt = c.clone();
                        attempt.cfg.config = config.clone();
                        let store = store.clone();
                        let slots = slots.clone();
                        let shutdown = shutdown_rx.clone();
                        jobs.spawn(async move {
                            handle_claim(&attempt, claim, holdout_digest, store, slots, shutdown)
                                .await
                        });
                        health_tx.send_modify(|health| health.active_runs = jobs.len());
                    } else if jobs.is_empty()
                        && config.factory.worktree_gc_enabled
                        && tokio::time::Instant::now() >= next_sweep
                        && !*shutdown_rx.borrow()
                    {
                        next_sweep = tokio::time::Instant::now() + WORKTREE_GC_INTERVAL;
                        let root = cfg.factory_root.clone();
                        let config = config.clone();
                        let store = store.clone();
                        let shutdown = shutdown_rx.clone();
                        sweep = Some(tokio::task::spawn_blocking(move || {
                            crate::gc::sweep(&root, &config, &store, &shutdown)
                        }));
                    }
                }
                Ok::<_, WorkerError>(false)
            };
            match iteration.await {
                Ok(true) => return Ok(()),
                Ok(false) => delay = Duration::ZERO,
                Err(WorkerError::Http(e))
                    if matches!(
                        e.status(),
                        Some(StatusCode::CONFLICT | StatusCode::NOT_FOUND | StatusCode::GONE)
                    ) =>
                {
                    registered = false;
                    health_tx.send_modify(Health::disconnect);
                    delay = next_delay(delay);
                }
                Err(e) if retryable(&e) => {
                    registered = false;
                    health_tx.send_modify(Health::disconnect);
                    delay = next_delay(delay);
                }
                Err(e) => return Err(e),
            }
            let next_poll = tokio::time::sleep(cfg.poll_interval.max(delay));
            tokio::pin!(next_poll);
            loop {
                tokio::select! {
                    _ = &mut next_poll => continue 'poll,
                    Some(result) = jobs.join_next() => {
                        health_tx.send_modify(|health| health.active_runs = jobs.len());
                        check_attempt(result?)?;
                    }
                }
            }
        }
    };
    let result = {
        tokio::pin!(daemon);
        tokio::select! {
            result = &mut daemon => result,
            _ = shutdown => Ok(()),
            result = shutdown_signal() => result,
        }
    };
    shutdown_tx.send_replace(true);
    auth_jobs.abort_all();
    while auth_jobs.join_next().await.is_some() {}
    if let Some(job) = sweep {
        let _ = job.await;
    }
    let mut result = result;
    while let Some(attempt) = jobs.join_next().await {
        result = result.and(attempt.map_err(WorkerError::from).and_then(check_attempt));
    }
    result
}

fn check_attempt(result: Result<()>) -> Result<()> {
    match result {
        Err(WorkerError::Stopped(RunStatus::Interrupted)) => Ok(()),
        Err(WorkerError::Http(error))
            if matches!(
                error.status(),
                Some(StatusCode::CONFLICT | StatusCode::NOT_FOUND | StatusCode::GONE)
            ) =>
        {
            Ok(())
        }
        Err(error) if retryable(&error) => {
            tracing::warn!(%error, "remote attempt interrupted by coordinator communication failure");
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod health_tests {
    use super::*;
    use axum::{Json, Router, extract::State, routing::post};
    use serde_json::Value;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::{net::TcpListener, sync::oneshot};

    #[test]
    fn refresh_replaces_all_logins_of_only_the_requested_provider() {
        let plan = |provider: AgentCli, profile: Option<&str>, id: &str| {
            serde_json::from_value::<ProviderPlanLimits>(json!({
                "provider": provider, "pool_account_id": profile, "account_id": id,
                "checked_at": 100, "windows": []
            }))
            .unwrap()
        };
        let claude = plan(AgentCli::Claude, None, "shared");
        let mut cache = vec![claude.clone(), plan(AgentCli::Codex, None, "previous")];
        let one = plan(AgentCli::Codex, Some("one"), "new");
        let two = plan(AgentCli::Codex, Some("two"), "other");
        replace_plan_limits(
            &mut cache,
            &[AgentCli::Codex],
            vec![two.clone(), one.clone()],
        );
        assert_eq!(cache.len(), 3);
        assert!(cache.contains(&one) && cache.contains(&two) && cache.contains(&claude));
        replace_plan_limits(&mut cache, &[AgentCli::Codex], vec![]);
        assert_eq!(cache, vec![claude]);
    }

    #[tokio::test]
    async fn daemon_reports_accounts_after_coordinator_advertises_telemetry() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
        config.factory.worktree_gc_enabled = false;
        config.accounts.insert(
            AgentCli::Codex,
            AccountPoolConfig {
                strategy: AccountStrategy::Priority,
                cooldown_sec: 30,
                entries: vec![ProviderAccount::OAuth {
                    id: "fixture".into(),
                    profile: temp.path().join("fixture-profile"),
                }],
            },
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
        let routes = Router::new()
            .route("/api/v1/workers/register", post(|| async { StatusCode::OK }))
            .route("/api/v1/workers/fixture/claim", post(|| async { StatusCode::NO_CONTENT }))
            .route("/api/v1/workers/fixture/heartbeat", post(move |Json(body): Json<Value>| {
                let send = send.clone();
                async move {
                    send.send(body).unwrap();
                    Json(json!({"leases":[],"lost_run_ids":[],"lease_ttl_sec":90,"account_telemetry":true}))
                }
            }));
        let server_task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let (stop, stopped) = oneshot::channel();
        let worker = tokio::spawn(run_remote_worker(
            RemoteWorkerConfig {
                server,
                token: None,
                worker_id: "fixture".into(),
                factory_root: temp.path().to_owned(),
                config: Arc::new(config),
                poll_interval: Duration::from_millis(20),
                upgrade_executable: None,
                extra_tags: vec![],
                health_bind: None,
            },
            Arc::new(SqliteStore::open(temp.path().join("state.sqlite")).unwrap()),
            async {
                let _ = stopped.await;
            },
        ));
        let (first, second) = tokio::time::timeout(Duration::from_secs(5), async {
            (
                received.recv().await.unwrap(),
                received.recv().await.unwrap(),
            )
        })
        .await
        .unwrap();
        assert!(first.get("accounts").is_none());
        let account = &second["accounts"][0];
        assert_eq!(account["account_id"], "fixture");
        assert_eq!(account["kind"], "oauth");
        assert_eq!(account["status"], "standby");
        assert!(!second["accounts"].to_string().contains("fixture-profile"));
        stop.send(()).unwrap();
        worker.await.unwrap().unwrap();
        server_task.abort();
    }

    #[tokio::test]
    async fn heartbeat_includes_model_catalogs_only_when_telemetry_enabled() {
        use axum::{Json, Router, routing::post};
        use serde_json::Value;
        use tokio::{net::TcpListener, sync::oneshot};

        crate::plan_limits::record_model_catalog(ProviderModelCatalog {
            provider: AgentCli::Codex,
            models: vec![ProviderModelInfo {
                id: "gpt-5.4-fixture".into(),
                display_name: Some("GPT-5.4 Fixture".into()),
                is_default: true,
                supported_efforts: vec!["low".into(), "medium".into(), "high".into()],
                default_effort: Some("medium".into()),
            }],
            updated_at: 1_796_700_000,
        });

        let temp = tempfile::tempdir().unwrap();
        let config = FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
        let routes = Router::new()
            .route(
                "/api/v1/workers/register",
                post(|| async { StatusCode::OK }),
            )
            .route(
                "/api/v1/workers/fixture-models/claim",
                post(|| async { StatusCode::NO_CONTENT }),
            )
            .route(
                "/api/v1/workers/fixture-models/heartbeat",
                post(move |Json(body): Json<Value>| {
                    let send = send.clone();
                    async move {
                        send.send(body).unwrap();
                        Json(json!({
                            "leases": [],
                            "lost_run_ids": [],
                            "lease_ttl_sec": 90,
                            "model_catalog_telemetry": true
                        }))
                    }
                }),
            );
        let server_task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let (stop, stopped) = oneshot::channel();
        let worker = tokio::spawn(run_remote_worker(
            RemoteWorkerConfig {
                server,
                token: None,
                worker_id: "fixture-models".into(),
                factory_root: temp.path().to_owned(),
                config: Arc::new(config),
                poll_interval: Duration::from_millis(20),
                upgrade_executable: None,
                extra_tags: vec![],
                health_bind: None,
            },
            Arc::new(SqliteStore::open(temp.path().join("state.sqlite")).unwrap()),
            async {
                let _ = stopped.await;
            },
        ));
        let (first, second) = tokio::time::timeout(Duration::from_secs(5), async {
            (
                received.recv().await.unwrap(),
                received.recv().await.unwrap(),
            )
        })
        .await
        .unwrap();
        assert!(first.get("model_catalogs").is_none());
        let catalogs = second["model_catalogs"]
            .as_array()
            .expect("model_catalogs array on second heartbeat");
        assert!(catalogs.iter().any(|c| {
            c["provider"] == "codex"
                && c["models"]
                    .as_array()
                    .is_some_and(|ms| ms.iter().any(|m| m["id"] == "gpt-5.4-fixture"))
        }));
        stop.send(()).unwrap();
        worker.await.unwrap().unwrap();
        server_task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn holdout_sync_checks_bytes_and_reuses_the_verified_cache() {
        use axum::http::HeaderMap;
        use factory_core::holdout_bundle::{self, DIGEST_HEADER};
        use std::{fs, sync::atomic::AtomicUsize};

        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let source = base.join("source");
        fs::create_dir_all(source.join("example")).unwrap();
        fs::write(source.join("example/run.sh"), "exit 0\n").unwrap();
        let body = holdout_bundle::load(&source, "example").unwrap().unwrap();
        let digest = sha256(&body);
        let serve_corrupt = Arc::new(AtomicBool::new(true));
        let requests = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let routes = Router::new().route(
            "/api/v1/holdouts/example",
            axum::routing::get({
                let digest = digest.clone();
                let serve_corrupt = serve_corrupt.clone();
                let requests = requests.clone();
                move |headers: HeaderMap| {
                    let body = if serve_corrupt.load(Ordering::Relaxed) {
                        b"invalid fixture".to_vec()
                    } else {
                        body.clone()
                    };
                    let digest = digest.clone();
                    requests.fetch_add(1, Ordering::Relaxed);
                    async move {
                        assert_eq!(headers["authorization"], "Bearer fixture-bearer");
                        ([(DIGEST_HEADER, digest)], body)
                    }
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let (_, cancel) = watch::channel(false);
        let mut attempt = RemoteAttempt {
            coordinator: Coordinator {
                base: Url::parse(&server).unwrap(),
                client: Client::builder().no_proxy().build().unwrap(),
                local_start: Arc::default(),
                account_state: Arc::default(),
                transcript_storage: Arc::default(),
                cfg: RemoteWorkerConfig {
                    server,
                    token: Some("fixture-bearer".into()),
                    worker_id: "fixture-worker".into(),
                    factory_root: base.clone(),
                    config: Arc::new(
                        FactoryConfig::parse(include_str!("../../../factory.toml"), None).unwrap(),
                    ),
                    poll_interval: Duration::ZERO,
                    upgrade_executable: None,
                    extra_tags: vec![],
                    health_bind: None,
                },
            },
            lease: Lease {
                worktree_key: "fixture".into(),
                run_id: Uuid::nil(),
                worker_id: "fixture-worker".into(),
                token: Uuid::nil(),
                acquired_at: 0,
                expires_at: 0,
            },
            repo: "example".into(),
            holdout_digest: Some(digest),
            cancel,
            spent_elsewhere: 0.,
        };
        let root = base.join("cache");
        assert!(attempt.sync_holdout(&root, "example").await.is_err());
        assert!(!root.join("example").exists());
        serve_corrupt.store(false, Ordering::Relaxed);
        drop(attempt.sync_holdout(&root, "example").await.unwrap());
        assert_eq!(fs::read(root.join("example/run.sh")).unwrap(), b"exit 0\n");
        drop(attempt.sync_holdout(&root, "example").await.unwrap());
        attempt.holdout_digest = None;
        assert!(attempt.sync_holdout(&root, "missing").await.is_err());
        attempt.holdout_digest = Some(holdout_bundle::UNAVAILABLE.into());
        assert!(attempt.sync_holdout(&root, "example").await.is_err());
        assert_eq!(requests.load(Ordering::Relaxed), 2);
        task.abort();
    }

    #[tokio::test]
    async fn health_follows_worker_heartbeats_and_closes_on_shutdown() {
        let coordinator = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", coordinator.local_addr().unwrap());
        let available = Arc::new(AtomicBool::new(false));
        let routes = Router::new()
            .route(
                "/api/v1/workers/register",
                post(|| async { StatusCode::OK }),
            )
            .route(
                "/api/v1/workers/fixture-worker/heartbeat",
                post(|State(available): State<Arc<AtomicBool>>| async move {
                    let status = if available.load(Ordering::Relaxed) {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    };
                    (
                        status,
                        Json(json!({"leases": [], "lost_run_ids": [], "lease_ttl_sec": 5})),
                    )
                }),
            )
            .route(
                "/api/v1/workers/fixture-worker/claim",
                post(|| async { StatusCode::NO_CONTENT }),
            )
            .with_state(available.clone());
        let coordinator =
            tokio::spawn(async move { axum::serve(coordinator, routes).await.unwrap() });

        let listener = health::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let root = tempfile::tempdir().unwrap();
        let config =
            FactoryConfig::parse_at(root.path(), include_str!("../../../factory.toml"), None)
                .unwrap();
        let store =
            Arc::new(factory_store::SqliteStore::open(root.path().join("worker.db")).unwrap());
        let (stop, stopped) = oneshot::channel();
        let worker = tokio::spawn(run_worker(
            RemoteWorkerConfig {
                server,
                token: Some("fixture-bearer".into()),
                worker_id: "fixture-worker".into(),
                factory_root: root.path().into(),
                config: Arc::new(config),
                poll_interval: Duration::from_millis(20),
                upgrade_executable: None,
                extra_tags: vec![],
                health_bind: Some(addr),
            },
            store,
            async {
                let _ = stopped.await;
            },
            Some(listener),
        ));

        let client = Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{addr}/health");
        let wait_for_status = |expected| {
            let req = client.get(&url);
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let response = req.try_clone().unwrap().send().await.unwrap();
                        if response.status() == expected {
                            return response.json::<Value>().await.unwrap();
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap()
            }
        };
        let initial = wait_for_status(StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(
            initial,
            json!({
                "ok": false, "connected": false, "active_runs": 0,
                "worker_id": "fixture-worker", "last_heartbeat_at": null,
                "build_id": build_id(),
            })
        );

        available.store(true, Ordering::Relaxed);
        let healthy = wait_for_status(StatusCode::OK).await;
        chrono::DateTime::parse_from_rfc3339(healthy["last_heartbeat_at"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            healthy,
            json!({
                "ok": true, "connected": true, "active_runs": 0,
                "worker_id": "fixture-worker", "last_heartbeat_at": healthy["last_heartbeat_at"],
                "build_id": build_id(),
            })
        );

        available.store(false, Ordering::Relaxed);
        let degraded = wait_for_status(StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(degraded["ok"], false);
        assert_eq!(degraded["connected"], false);
        assert!(degraded["last_heartbeat_at"].is_string());

        available.store(true, Ordering::Relaxed);
        wait_for_status(StatusCode::OK).await;
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut closed = false;
        for _ in 0..40 {
            if tokio::net::TcpStream::connect(addr).await.is_err() {
                closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            closed,
            "health listener remained open after worker shutdown"
        );
        coordinator.abort();
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn removing_a_startup_override_restores_the_worker_base_path() {
        let root = tempfile::tempdir().unwrap();
        let base = include_str!("../../../factory.toml");
        std::fs::write(root.path().join("factory.toml"), base).unwrap();
        std::fs::create_dir(root.path().join("previous")).unwrap();
        let startup = FactoryConfig::parse_at(
            root.path(),
            base,
            Some("[repos.factory]\npath = 'previous'"),
        )
        .unwrap();
        let shared = FactoryConfig::parse(base, None).unwrap();
        let config = shared_config(root.path(), shared, &startup, None).unwrap();
        assert_eq!(config.repos["factory"].path, root.path());
    }

    #[test]
    fn catalog_merge_resolves_local_paths_and_rejects_invalid_overrides() {
        let root = tempfile::tempdir().unwrap();
        let fixture = include_str!("../../../factory.toml");
        let mut startup = FactoryConfig::parse_at(root.path(), fixture, None).unwrap();
        let mut shared = startup.clone();
        startup
            .repos
            .insert("local-only".into(), startup.repos["factory"].clone());
        let repo = shared.repos.get_mut("factory").unwrap();
        repo.path = "../coordinator-checkout".into();
        repo.remote = Some("coordinator-remote".into());
        repo.remote_pattern = Some("fixture/coordinator".into());
        repo.remote_url = Some("ssh://git@git.example/fixture/coordinator.git".into());
        repo.host = GitHost::Gitlab;
        repo.ui_globs.clear();
        repo.security_globs.clear();
        let extra = repo.clone();
        shared
            .repos
            .insert("coordinator-only".into(), extra.clone());
        let mut present = extra.clone();
        present.path = "on-disk".into();
        std::fs::create_dir(root.path().join("on-disk")).unwrap();
        shared.repos.insert("present".into(), present);
        let mut stale = extra;
        stale.path = "missing-worker-path".into();
        startup.repos.insert("present".into(), stale);

        shared
            .review
            .roles
            .get_mut(&ReviewRole::Change)
            .unwrap()
            .label = "Shared reviewer".into();
        shared
            .review
            .roles
            .get_mut(&ReviewRole::Change)
            .unwrap()
            .model = Some("fixture-model".into());
        shared.factory.default_builder = AgentCli::Claude;
        shared.builder.defaults.insert(
            AgentCli::Codex,
            BuilderDefaults {
                model: Some("gpt-catalog-fixture".into()),
                effort: Some("medium".into()),
            },
        );
        shared.factory.worktree_gc_enabled = false;
        shared.factory.worktree_retention_hours = 1;
        let expected = shared.repos["factory"].clone();
        let override_file = root.path().join("factory.local.toml");
        let load = || {
            let local = FactoryConfig::read_local(root.path()).unwrap();
            shared_config(root.path(), shared.clone(), &startup, local.as_deref())
        };
        assert_eq!(
            load().unwrap().repos["factory"].path,
            startup.repos["factory"].path
        );
        std::fs::write(
            &override_file,
            "[repos.factory]\npath = 'local-checkout'\nhost = 'github'\nnotes = 'stale'\n[proxy]\nmax_mcp_tools = 7\n\
             [builder.codex]\neffort = 'high'",
        )
        .unwrap();
        let config = load().unwrap();
        let builder = &config.builder.defaults[&AgentCli::Codex];
        assert_eq!(builder.model.as_deref(), Some("gpt-catalog-fixture"));
        assert_eq!(builder.effort.as_deref(), Some("high"));
        assert_eq!(
            config.repos["factory"].path,
            root.path().join("local-checkout")
        );
        assert_eq!(config.proxy.max_mcp_tools, 7);
        assert!(config.factory.worktree_gc_enabled);
        assert_eq!(config.factory.worktree_retention_hours, 24);
        let repo = &config.repos["factory"];

        assert_eq!(config.repos["present"].path, root.path().join("on-disk"));
        assert!(config.repos.contains_key("local-only"));
        assert_eq!(repo.remote_url, expected.remote_url);
        assert_eq!(repo.notes, expected.notes);
        assert_eq!(repo.remote, expected.remote);
        assert_eq!(repo.remote_pattern, expected.remote_pattern);
        assert_eq!(repo.host, expected.host);
        assert_eq!(repo.ui_globs, expected.ui_globs);
        assert_eq!(repo.security_globs, expected.security_globs);
        assert_eq!(
            config.repos["coordinator-only"].path,
            root.path().join("repos/coordinator-only")
        );
        assert_eq!(
            config.review.roles[&ReviewRole::Change].label,
            startup.review.roles[&ReviewRole::Change].label
        );
        assert_eq!(
            config.review.roles[&ReviewRole::Change].model,
            startup.review.roles[&ReviewRole::Change].model
        );
        assert_eq!(
            config.factory.default_builder,
            startup.factory.default_builder
        );
        std::fs::write(&override_file, "[factory]\nsandbox_mode = 'disabled'").unwrap();
        assert!(load().is_err());
        std::fs::write(&override_file, "[proxy]\nmax_mcp_tools = 'invalid'").unwrap();
        assert!(load().is_err());
    }

    #[tokio::test]
    async fn acquire_build_slot_serializes_heavy_builds_and_honors_cancel() {
        let slots = BuildSemaphore::new(1, 2);
        let (tx, mut rx1) = watch::channel(false);
        let mut rx2 = rx1.clone();
        let mut rx_light = rx1.clone();

        let heavy1 = acquire_build_slot(&slots, BuildClass::HeavyRust, &mut rx1)
            .await
            .expect("first heavy slot");
        let _light = acquire_build_slot(&slots, BuildClass::Light, &mut rx_light)
            .await
            .expect("light slot available alongside heavy");

        let waiter = tokio::spawn({
            let slots = slots.clone();
            async move { acquire_build_slot(&slots, BuildClass::HeavyRust, &mut rx2).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "second heavy run must wait");

        tx.send_replace(true);
        let cancelled = waiter.await.expect("join");
        assert!(matches!(
            cancelled,
            Err(WorkerError::Stopped(RunStatus::Interrupted))
        ));

        drop(heavy1);
        let (_tx3, mut rx3) = watch::channel(false);
        let _heavy2 = acquire_build_slot(&slots, BuildClass::HeavyRust, &mut rx3)
            .await
            .expect("slot released after first heavy completes");
    }
}
