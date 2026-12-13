use crate::{
    Result,
    args::{ReviewFlags, Target},
};
use factory_core::*;
use factory_server::LocalProviders;
use factory_store::SqliteStore;
use factory_verify::*;
use factory_worker::{HttpLeaseCredentialProvider, LeaseCredentialProvider, RunTaskOptions};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

pub struct Local {
    pub root: PathBuf,
    pub config: FactoryConfig,
}
impl Local {
    pub fn load(root: Option<PathBuf>) -> Result<Self> {
        let cwd = std::env::current_dir()?;
        let root = root
            .or_else(|| {
                cwd.ancestors()
                    .find(|p| p.join("factory.toml").is_file())
                    .map(Path::to_owned)
            })
            .or_else(|| std::env::home_dir().map(|p| p.join(".factory")))
            .ok_or("set FACTORY_ROOT")?
            .canonicalize()?;
        Ok(Self {
            config: FactoryConfig::load(&root)?,
            root,
        })
    }
    fn db_path(&self, worker: bool) -> PathBuf {
        self.root
            .join("state")
            .join(if worker { "worker.db" } else { "factory.db" })
    }
    pub fn store(&self, worker: bool) -> Result<Arc<SqliteStore>> {
        fs::create_dir_all(self.root.join("state"))?;
        Ok(Arc::new(SqliteStore::open(self.db_path(worker))?))
    }
    async fn providers(
        &self,
        store: Arc<SqliteStore>,
        worker_id: &str,
        review_run: Option<Uuid>,
    ) -> Result<(LocalProviders, Arc<dyn LeaseCredentialProvider>)> {
        // The ephemeral listener and its bearer token live only for this command.
        let token = Uuid::new_v4().to_string();
        let server = factory_server::start_local_providers(
            self.config.clone(),
            store,
            self.root.join("runs"),
            token.clone(),
            review_run.map(|run_id| (run_id, worker_id.to_owned())),
        )
        .await?;
        let credentials = HttpLeaseCredentialProvider::new(
            format!("http://{}", server.addr),
            worker_id,
            Some(token),
        )?;
        Ok((server, Arc::new(credentials)))
    }

    pub async fn task_options(
        &self,
        store: &Arc<SqliteStore>,
        request: NewRun,
        concurrency: Option<u32>,
    ) -> Result<(RunTaskOptions, LocalProviders)> {
        let mut config = self.config.clone();
        if let Some(n) = concurrency {
            config.factory.default_concurrency = n;
        }
        let mut opts = RunTaskOptions::new(self.root.clone(), Arc::new(config), request);
        let (server, credentials) = self.providers(store.clone(), &opts.worker_id, None).await?;
        opts.lease_credentials = Some(credentials);
        Ok((opts, server))
    }

    pub fn target(&self, name: Option<&str>, cwd: Option<&Path>) -> Result<RepoTarget<'_>> {
        let current = std::env::current_dir()?;
        let mut target = resolve_target(&self.config, name, cwd.unwrap_or(&current), &self.root)?;
        if let (Some(_), Some(cwd)) = (name, cwd) {
            let out = Command::new("git")
                .current_dir(cwd)
                .args(["rev-parse", "--show-toplevel"])
                .output()?;
            if !out.status.success() {
                return Err(format!("{} is not a Git checkout", cwd.display()).into());
            }
            target.repo_dir =
                PathBuf::from(String::from_utf8(out.stdout)?.trim_end()).canonicalize()?;
        }
        Ok(target)
    }
    pub fn doctor(&self) -> Result<()> {
        println!(
            "Configuration OK  {} (local overrides {})",
            self.root.join("factory.toml").display(),
            if self.root.join("factory.local.toml").is_file() {
                "loaded"
            } else {
                "absent"
            }
        );
        let mut failures = Vec::new();
        for tool in [
            "git", "gitleaks", "codex", "claude", "agy", "gh", "glab", "cargo", "rustc", "sccache",
            "uv", "pnpm", "node",
        ] {
            let required = match tool {
                "git" | "gitleaks" => true,
                "codex" => {
                    self.config.factory.default_builder == AgentCli::Codex
                        || self.config.review.cross_model_diversity
                        || self.config.review.default_cli == AgentCli::Codex
                }
                "claude" => {
                    self.config.factory.default_builder == AgentCli::Claude
                        || self.config.review.cross_model_diversity
                        || self.config.review.default_cli == AgentCli::Claude
                }
                "agy" => {
                    self.config.factory.default_builder == AgentCli::Antigravity
                        || self.config.review.default_cli == AgentCli::Antigravity
                        || self
                            .config
                            .review
                            .roles
                            .values()
                            .any(|role| role.cli == Some(AgentCli::Antigravity))
                }
                "cargo" | "rustc" => self
                    .config
                    .repos
                    .values()
                    .any(|r| r.required_tags.iter().any(|t| t == "rust")),
                "node" => self
                    .config
                    .repos
                    .values()
                    .any(|r| r.required_tags.iter().any(|t| t == "node")),
                _ => false,
            };
            let path = factory_sandbox::find_on_path(tool);
            println!(
                "{tool:10} {:8} {}",
                if required { "required" } else { "optional" },
                path.as_deref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "missing".into())
            );
            if required && path.is_none() {
                failures.push(tool.to_owned());
            }
        }
        let (os, arch, tags) = factory_worker::detect_host_capabilities();
        let available = factory_sandbox::is_native_sandbox_available();
        println!(
            "Sandbox    {}  {}",
            match os.as_str() {
                "macos" => "Seatbelt",
                "linux" => "bubblewrap",
                "windows" => "Windows restricted job",
                other => other,
            },
            if available {
                "available"
            } else {
                "unavailable"
            }
        );
        if !available && self.config.factory.sandbox_mode == SandboxMode::Strict {
            failures.push("native sandbox".into());
        }
        println!("Host       {os}/{arch}  {}", tags.join(","));
        let h = &self.config.factory.holdouts_dir;
        println!(
            "Holdouts   {}  {}",
            h.display(),
            if h.is_dir() { "available" } else { "missing" }
        );
        let db = self.store(false)?;
        db.list_runs(None, None, 1, 0)?;
        println!("State DB   {}  OK", self.db_path(false).display());
        for (name, r) in &self.config.repos {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&r.path)
                .args(["rev-parse", "--show-toplevel"])
                .output()
                .is_ok_and(|o| {
                    o.status.success()
                        && Path::new(String::from_utf8_lossy(&o.stdout).trim())
                            .canonicalize()
                            .ok()
                            == r.path.canonicalize().ok()
                });
            println!(
                "Repo       {name}  {}  {}",
                r.path.display(),
                if ok { "OK" } else { "unavailable" }
            );
            if !ok {
                failures.push(name.clone());
            }
        }
        if !failures.is_empty() {
            return Err(format!("doctor failed: {}", failures.join(", ")).into());
        }
        Ok(())
    }
    pub(crate) fn sandbox_spec(
        &self,
        t: &RepoTarget<'_>,
        unsafe_no_sandbox: bool,
    ) -> Result<SandboxSpec> {
        let mode = self
            .config
            .factory
            .sandbox_mode
            .for_run(unsafe_no_sandbox)?;
        let wt = t.repo_dir.canonicalize()?;
        let common = Command::new("git")
            .arg("-C")
            .arg(&wt)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .output()?;
        if !common.status.success() {
            return Err("cannot identify repository git directory".into());
        }
        let common = PathBuf::from(String::from_utf8(common.stdout)?.trim_end());
        let mut policy = factory_sandbox::build_default_policy(
            &wt,
            std::slice::from_ref(&self.config.factory.holdouts_dir),
            Some(&self.root),
            Some(&common),
            &self
                .config
                .repos
                .values()
                .map(|r| r.path.clone())
                .collect::<Vec<_>>(),
            mode,
            SandboxNetwork::loopback_only(),
        );
        policy.deny_read.push(self.root.join("factory.local.toml"));
        Ok(SandboxSpec {
            worktree: wt,
            policy,
        })
    }

    pub async fn verify(
        &self,
        t: &RepoTarget<'_>,
        skip_hook: bool,
        unsafe_no_sandbox: bool,
        base: &str,
        timeout: Duration,
    ) -> Result<()> {
        let spec = self.sandbox_spec(t, unsafe_no_sandbox)?;
        let backend = factory_sandbox::default_backend(spec.policy.mode)?;
        let wt = &spec.worktree;
        let tamper = check_config_tamper(wt, base, false)?;
        if !tamper.ok {
            return Err(format!(
                "protected configuration changed: {}",
                tamper.violations.join(", ")
            )
            .into());
        }
        let tree = compute_worktree_tree_sha(wt)?;
        let policy = candidate_policy(wt, base, &tree)?;
        if !policy.violations.is_empty() {
            return Err(policy.violations.join("\n").into());
        }
        let store = self.store(false)?;
        let scan = scan_repo_secrets(
            wt,
            &SecretScanOptions {
                public: t.config.public,
                base_ref: base.into(),
                ..Default::default()
            },
            Some(store.as_ref()),
        )?;
        if !scan.ok {
            for f in scan.findings {
                eprintln!("{}  {}", f.file, f.rule);
            }
            return Err("secret scan failed".into());
        }
        let result = run_stack_checks(
            wt,
            &StackCheckOptions {
                skip_repo_hook: skip_hook,
                secrets_already_verified: true,
                timeout,
            },
            Some((backend.as_ref(), &spec)),
        )
        .await?;
        if result.ok {
            if compute_worktree_tree_sha(wt)? != tree {
                return Err("candidate changed during verification".into());
            }
            for mutation in &policy.mutations {
                let verdict = mutation
                    .check(&tree, backend.as_ref(), &spec, timeout)
                    .await?;
                println!("{} {verdict:?}", mutation.gate());
                if verdict != MutationResult::Killed {
                    return Err("mutation check did not pass".into());
                }
            }
        }
        println!("Secrets PASS | checks {}", result.mode);
        for s in result.steps {
            println!(
                "{}  {}  {} ms",
                s.summary.name,
                if s.summary.ok { "PASS" } else { "FAIL" },
                s.summary.duration_ms
            );
            if !s.summary.ok {
                let detail = if !s.stderr.trim().is_empty() {
                    s.stderr.trim()
                } else {
                    s.stdout.trim()
                };
                if !detail.is_empty() {
                    let lines: Vec<&str> = detail.lines().collect();
                    let start = lines.len().saturating_sub(25);
                    eprintln!("{}", lines[start..].join("\n"));
                }
            }
        }
        if !result.ok {
            return Err("stack verification failed".into());
        }
        Ok(())
    }
    fn evidence_path(&self, repo: &Path, evidence: Option<PathBuf>) -> Result<PathBuf> {
        if let Some(dir) = evidence {
            return Ok(std::path::absolute(dir)?);
        }
        let runs = self.root.join("runs");
        let parent = if runs.starts_with(repo.canonicalize()?) {
            std::env::temp_dir()
        } else {
            runs
        };
        Ok(parent
            .join(format!("factory-gate-{}", Uuid::new_v4()))
            .join("evidence"))
    }
    async fn planned_holdout(
        &self,
        t: &RepoTarget<'_>,
        evidence: &Path,
        timeout: Duration,
        unsafe_no_sandbox: bool,
        planned: Option<(&CandidatePolicy, &VerificationPlan)>,
    ) -> Result<Vec<PathBuf>> {
        let script = resolve_holdout_script(
            std::slice::from_ref(&self.config.factory.holdouts_dir),
            t.name,
            &t.config.path,
        )
        .ok_or("external holdout unavailable")?;
        let spec = holdout_sandbox_spec(
            self.sandbox_spec(t, unsafe_no_sandbox)?,
            &self.config,
            t.name,
        )?;
        let backend = factory_sandbox::default_backend(spec.policy.mode)?;
        let r = run_planned_holdout(
            &HoldoutRunOptions {
                sandbox: Some((backend.as_ref(), &spec)),
                sandbox_mode: spec.policy.mode,
                script: &script,
                repo_name: t.name,
                repo_dir: &t.repo_dir,
                factory_root: &self.root,
                evidence_dir: evidence,
                port_base: 22000,
                timeout,
            },
            planned,
        )
        .await?;
        println!("Holdout {} ({} ms)", r.status, r.duration_ms);
        if let Some(s) = r.symptom_summary {
            println!("{s}");
        }
        let files = r
            .evidence
            .into_iter()
            .map(|e| {
                let p = evidence.join(e.item.filename);
                println!("{}  {}", p.display(), e.item.sha256);
                p
            })
            .collect();
        if !r.ok || (planned.is_some() && r.skipped) {
            return Err(format!("holdout {}", r.status).into());
        }
        Ok(files)
    }
    pub async fn standalone_holdout(
        &self,
        target: Target,
        evidence: Option<PathBuf>,
        unsafe_no_sandbox: bool,
    ) -> Result<()> {
        let t = self.target(target.repo.as_deref(), target.cwd.as_deref())?;
        let base = resolve_commit(&t.repo_dir, "HEAD")?;
        let tree = compute_worktree_tree_sha(&t.repo_dir)?;
        let policy = candidate_policy(&t.repo_dir, &base, &tree)?;
        let plan = holdout_plan(&base, &tree, &policy);
        self.planned_holdout(
            &t,
            &self.evidence_path(&t.repo_dir, evidence)?,
            Duration::from_secs(300),
            unsafe_no_sandbox,
            policy.suite.is_some().then_some((&policy, &plan)),
        )
        .await?;
        if policy.suite.is_some() && compute_worktree_tree_sha(&t.repo_dir)? != tree {
            return Err("candidate changed during signed verification".into());
        }
        Ok(())
    }
    pub async fn gate(
        &self,
        target: Target,
        base: Option<String>,
        review: ReviewFlags,
        evidence: Option<PathBuf>,
        dry: bool,
        unsafe_no_sandbox: bool,
    ) -> Result<()> {
        let t = self.target(target.repo.as_deref(), target.cwd.as_deref())?;
        let diff = collect_diff_context(
            &t.repo_dir,
            base.as_deref(),
            &t.config.default_branch,
            t.config.remote.as_deref().unwrap_or("origin"),
        )?;
        let mut cfg = self.config.review.clone();
        if let Some(s) = review.timeout {
            cfg.default_timeout_sec = s;
        }
        let timeout = Duration::from_secs(cfg.default_timeout_sec.into());
        let builder = self.config.factory.default_builder;
        if cfg.cross_model_diversity && review.reviewer_cli == Some(builder) {
            return Err("cross-model review requires a different CLI".into());
        }
        let roles = select_reviewers(
            t.config,
            &diff.changed_files,
            review.full,
            review.ui,
            review.no_ui,
        );
        println!(
            "{} against {} | reviewers {}",
            t.name,
            diff.base_ref,
            roles
                .iter()
                .map(|p| format!("{:?}", p.role))
                .collect::<Vec<_>>()
                .join(", ")
        );
        if dry {
            return Ok(());
        }
        let base_sha = resolve_commit(&t.repo_dir, &diff.base_ref)?;
        let seal = compute_worktree_tree_sha(&t.repo_dir)?;
        self.verify(&t, false, unsafe_no_sandbox, &base_sha, timeout)
            .await?;
        let evidence = self.evidence_path(&t.repo_dir, evidence)?;
        let policy = candidate_policy(&t.repo_dir, &base_sha, &seal)?;
        let plan = holdout_plan(&base_sha, &seal, &policy);
        if policy.suite.is_some() && review.skip_holdout {
            return Err("mandatory journey coverage cannot be skipped".into());
        }
        let images = if review.skip_holdout {
            println!("Diagnostic only. Holdout skipped. Ineligible for publication.");
            if evidence.is_dir() {
                fs::read_dir(&evidence)?
                    .map(|e| e.map(|f| f.path()))
                    .collect::<std::io::Result<Vec<_>>>()?
            } else {
                Vec::new()
            }
        } else {
            self.planned_holdout(
                &t,
                &evidence,
                timeout,
                unsafe_no_sandbox,
                Some((&policy, &plan)),
            )
            .await?
        };
        if compute_worktree_tree_sha(&t.repo_dir)? != seal {
            return Err("tree changed during verification".into());
        }
        let opts = ReviewGateOptions {
            worktree_dir: &t.repo_dir,
            repo_config: t.config,
            review_config: &cfg,
            diff: &diff,
            scope: None,
            builder_cli: Some(builder),
            override_cli: review.reviewer_cli,
            full: review.full,
            ui: review.ui,
            no_ui: review.no_ui,
            evidence_root: evidence.is_dir().then_some(evidence.as_path()),
            evidence_images: &images,
        };
        let run_id = Uuid::new_v4();
        let (_server, credentials) = self
            .providers(self.store(false)?, "local-review", Some(run_id))
            .await?;
        let (result, cost) = factory_worker::run_account_review_gate(
            &opts,
            &self.config,
            self.sandbox_spec(&t, unsafe_no_sandbox)?,
            credentials,
            run_id,
        )
        .await?;
        println!("Review cost ${cost:.4}");
        println!("{}", serde_json::to_string_pretty(&result)?);
        if compute_worktree_tree_sha(&t.repo_dir)? != seal {
            return Err("tree changed during review".into());
        }
        if !result.ok {
            return Err("review gate blocked".into());
        }
        println!("Verified tree {seal}");
        Ok(())
    }
}

fn holdout_plan(base: &str, tree: &str, policy: &CandidatePolicy) -> VerificationPlan {
    let mut plan = VerificationPlan::for_candidate(
        Uuid::new_v4(),
        BlueprintKind::Feature,
        base,
        tree,
        policy.digest.clone(),
    );
    plan.required.extend(policy.cases.iter().cloned());
    plan.required
        .extend(policy.mutations.iter().map(Mutation::gate));
    plan
}
