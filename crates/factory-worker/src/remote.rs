use crate::{
    Result, RunTaskOptions, WorkerError, WorkerStore,
    runner::{execute, shutdown_signal},
    upgrade::{
        coordinator_url, endpoint, install_release, lock_installation, release_asset,
        trusted_transport, update_client,
    },
};
use factory_core::*;
use factory_sandbox::find_on_path;
use reqwest::{Client, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    future::Future,
    io::Read,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

const MAX_EVIDENCE_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;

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
}
#[derive(Serialize)]
struct RecordedTurn {
    turn: Turn,
    findings: Vec<StructuredFinding>,
}

pub(crate) struct RemoteAttempt {
    coordinator: Coordinator,
    lease: Lease,
    pub(crate) cancel: watch::Receiver<bool>,
    pub(crate) spent_elsewhere: f64,
}

impl RemoteAttempt {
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
        store.register_worker(&worker_registration(cfg, &cfg.config))?;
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
                result => return result.map(|_| ()),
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

    async fn fetch_catalog(&self, digest: &str) -> Result<String> {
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
        let shared = FactoryConfig::parse(body, None)
            .map_err(|_| WorkerError::Invalid("invalid coordinator catalog".into()))?;
        worker_catalog(shared, &self.cfg.config)
    }

    async fn refresh_catalog(
        &self,
        observed: &str,
        fetched: &mut Option<(String, String)>,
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
        let config = shared_config(&self.cfg.factory_root, base, local.as_deref())?;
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
    async fn beat(&self, lease: Option<&Lease>) -> Result<Heartbeat> {
        let reply: Heartbeat = self
            .post(
                &["workers", &self.cfg.worker_id, "heartbeat"],
                &json!({"leases":lease.as_slice()}),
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
    async fn complete(&self, claim: &ClaimedRun, store: &WorkerStore) -> Result<()> {
        let id = claim.lease.run_id;
        let record = store.get_run(id)?;
        let proof = record.as_ref().and_then(|r| r.proof_packet.as_ref());
        if let Some(proof) = proof {
            self.upload_evidence(claim, proof).await?;
        }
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

fn worker_catalog(mut shared: FactoryConfig, local: &FactoryConfig) -> Result<String> {
    // Repository definitions and execution policy are controlled by the worker host.
    shared.repos.clone_from(&local.repos);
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
    shared
        .catalog_toml()
        .map_err(|_| WorkerError::Invalid("could not prepare coordinator catalog".into()))
}

fn shared_config(root: &std::path::Path, base: &str, local: Option<&str>) -> Result<FactoryConfig> {
    let config = FactoryConfig::parse_at(root, base, local)
        .map_err(|_| WorkerError::Invalid("invalid merged worker configuration".into()))?;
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

async fn handle_claim(
    c: &Coordinator,
    claim: ClaimedRun,
    store: Arc<WorkerStore>,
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
    let attempt = RemoteAttempt {
        coordinator: c.clone(),
        lease: lease.clone(),
        cancel: rx,
        spent_elsewhere: (spent - previous.as_ref().map_or(0., |r| r.usage.cost_usd)).max(0.),
    };
    let opts = RunTaskOptions::new(
        c.cfg.factory_root.clone(),
        c.cfg.config.clone(),
        claim.run.request.clone(),
    );
    let opts = RunTaskOptions {
        worker_id: c.cfg.worker_id.clone(),
        ..opts
    };
    // Renew before starting local work. The coordinator's TTL avoids client wall-clock skew.
    let start = tokio::time::Instant::now();
    let ttl = Duration::from_secs(c.beat(Some(lease)).await?.lease_ttl_sec.into());
    let mut deadline = start + ttl;
    let interval = Duration::from_secs(c.cfg.config.factory.heartbeat_interval_sec.max(1).into());
    let mut heartbeat = interval.min(ttl / 3);
    let local = store.clone();
    let handle = tokio::runtime::Handle::current();
    let mut job = tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            if previous
                .as_ref()
                .is_some_and(|r| r.status.is_terminal() && r.proof_packet.is_some())
            {
                return Ok(());
            }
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
            c.beat(Some(lease))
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
                break c.complete(&claim, store.as_ref()).await;
            }
            result = &mut job, if !finished => {
                if let Err(error) = result? {
                    tracing::error!(run_id = %id, %error, "local run failed");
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
    store: Arc<WorkerStore>,
    shutdown: impl Future<Output = ()> + Send,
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
    };
    let mut config = cfg.config.clone();
    let mut reg = worker_registration(&cfg, &config);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut jobs = tokio::task::JoinSet::new();
    let daemon = async {
        let mut registered = false;
        let mut fetched = None;
        let mut applied = None;
        let mut catalog_seen = false;
        let mut warned = false;
        let mut delay = Duration::ZERO;
        let mut retry_upgrade_at = tokio::time::Instant::now();
        'poll: loop {
            if *shutdown_rx.borrow() {
                return Ok(());
            }
            let iteration = async {
                if !registered {
                    c.post(&["workers", "register"], &reg).await?;
                    registered = true;
                }
                let beat = c.beat(None).await?;
                if jobs.is_empty()
                    && let (Some((executable, _lock, client)), Some(update)) =
                        (&updater, beat.update)
                    && update.target_version != BUILD_ID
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
                        let claim = r.json::<ClaimedRun>().await?;
                        let mut attempt = c.clone();
                        attempt.cfg.config = config.clone();
                        let store = store.clone();
                        let shutdown = shutdown_rx.clone();
                        jobs.spawn(
                            async move { handle_claim(&attempt, claim, store, shutdown).await },
                        );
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
                    delay = next_delay(delay);
                }
                Err(e) if retryable(&e) => {
                    registered = false;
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
mod config_tests {
    use super::*;

    #[test]
    fn catalog_merge_resolves_local_paths_and_rejects_invalid_overrides() {
        let root = tempfile::tempdir().unwrap();
        let fixture = include_str!("../../../factory.toml");
        let startup = FactoryConfig::parse_at(root.path(), fixture, None).unwrap();
        let mut shared = startup.clone();
        let repo = shared.repos.get_mut("factory").unwrap();
        repo.path = "../coordinator-checkout".into();
        repo.remote = Some("coordinator-remote".into());
        repo.remote_pattern = Some("fixture/coordinator".into());
        repo.host = GitHost::Gitlab;
        repo.ui_globs.clear();
        repo.security_globs.clear();
        let extra = repo.clone();
        shared.repos.insert("coordinator-only".into(), extra);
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
        let base = worker_catalog(shared, &startup).unwrap();
        let override_file = root.path().join("factory.local.toml");
        let load = || {
            let local = FactoryConfig::read_local(root.path()).unwrap();
            shared_config(root.path(), &base, local.as_deref())
        };
        assert_eq!(
            load().unwrap().repos["factory"].path,
            startup.repos["factory"].path
        );
        std::fs::write(
            &override_file,
            "[repos.factory]\npath = 'local-checkout'\n[proxy]\nmax_mcp_tools = 7",
        )
        .unwrap();
        let config = load().unwrap();
        assert_eq!(
            config.repos["factory"].path,
            root.path().join("local-checkout")
        );
        assert_eq!(config.proxy.max_mcp_tools, 7);
        let repo = &config.repos["factory"];
        let expected = &startup.repos["factory"];
        assert_eq!(repo.remote, expected.remote);
        assert_eq!(repo.remote_pattern, expected.remote_pattern);
        assert_eq!(repo.host, expected.host);
        assert_eq!(repo.ui_globs, expected.ui_globs);
        assert_eq!(repo.security_globs, expected.security_globs);
        assert!(!config.repos.contains_key("coordinator-only"));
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
}
