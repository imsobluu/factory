use crate::{
    Result,
    args::{ReviewFlags, Target},
};
use factory_core::*;
use factory_store::SqliteStore;
use factory_verify::*;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

fn standalone_review_env(read: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
    ]
    .into_iter()
    .filter_map(|key| read(key).map(|value| (key.to_owned(), value)))
    .collect()
}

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
    fn sandbox_spec(&self, t: &RepoTarget<'_>, unsafe_no_sandbox: bool) -> Result<SandboxSpec> {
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
        let mut spec = self.sandbox_spec(t, unsafe_no_sandbox)?;
        factory_worker::mask_provider_profiles(&self.config, &mut spec)?;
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
    pub async fn holdout(
        &self,
        t: &RepoTarget<'_>,
        evidence: &Path,
        timeout: Duration,
        unsafe_no_sandbox: bool,
    ) -> Result<Vec<PathBuf>> {
        let script = resolve_holdout_script(
            std::slice::from_ref(&self.config.factory.holdouts_dir),
            t.name,
            &t.config.path,
        )
        .ok_or("external holdout unavailable")?;
        let mut spec = holdout_sandbox_spec(
            self.sandbox_spec(t, unsafe_no_sandbox)?,
            &self.config,
            t.name,
        )?;
        factory_worker::mask_provider_profiles(&self.config, &mut spec)?;
        let backend = factory_sandbox::default_backend(spec.policy.mode)?;
        let r = run_holdout(&HoldoutRunOptions {
            sandbox: Some((backend.as_ref(), &spec)),
            sandbox_mode: spec.policy.mode,
            script: &script,
            repo_name: t.name,
            repo_dir: &t.repo_dir,
            factory_root: &self.root,
            evidence_dir: evidence,
            port_base: 22000,
            timeout,
        })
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
        if !r.ok {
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
        self.holdout(
            &t,
            &self.evidence_path(&t.repo_dir, evidence)?,
            Duration::from_secs(300),
            unsafe_no_sandbox,
        )
        .await?;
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
        let seal = compute_worktree_tree_sha(&t.repo_dir)?;
        self.verify(&t, false, unsafe_no_sandbox, &diff.base_ref, timeout)
            .await?;
        let evidence = self.evidence_path(&t.repo_dir, evidence)?;
        let images = if review.skip_holdout {
            if evidence.is_dir() {
                fs::read_dir(&evidence)?
                    .map(|e| e.map(|f| f.path()))
                    .collect::<std::io::Result<Vec<_>>>()?
            } else {
                Vec::new()
            }
        } else {
            self.holdout(&t, &evidence, timeout, unsafe_no_sandbox)
                .await?
        };
        if compute_worktree_tree_sha(&t.repo_dir)? != seal {
            return Err("tree changed during verification".into());
        }
        let mut opts = ReviewGateOptions {
            worktree_dir: &t.repo_dir,
            repo_config: t.config,
            review_config: &cfg,
            diff: &diff,
            builder_cli: Some(builder),
            override_cli: review.reviewer_cli,
            full: review.full,
            ui: review.ui,
            no_ui: review.no_ui,
            evidence_root: evidence.is_dir().then_some(evidence.as_path()),
            evidence_images: &images,
            env: Default::default(),
        };
        let result = if !self.config.accounts.is_empty() {
            let (result, cost) = factory_worker::run_account_review_gate(
                &opts,
                &self.config,
                self.sandbox_spec(&t, unsafe_no_sandbox)?,
            )
            .await?;
            println!("Review cost ${cost:.4}");
            result
        } else {
            let proxy = if self.config.proxy.enabled {
                if !self.config.proxy.bind.ip().is_loopback() {
                    return Err("review proxy must bind loopback".into());
                }
                Some(
                    factory_proxy::ProxyServer::start(
                        factory_proxy::ProxyConfigRuntime::from_config(
                            &self.config,
                            Default::default(),
                        ),
                    )
                    .await?,
                )
            } else {
                None
            };
            let scratch = tempfile::tempdir()?;
            opts.env = if let Some(proxy) = &proxy {
                let mut env = proxy.sandbox_env_overrides();
                for key in ["CODEX_HOME", "CLAUDE_CONFIG_DIR"] {
                    env.insert(key.into(), scratch.path().display().to_string());
                }
                env
            } else {
                standalone_review_env(|key| std::env::var(key).ok())
            };
            let spec = self.sandbox_spec(&t, unsafe_no_sandbox)?;
            let (result, telemetry) =
                run_metered_review_gate_with_sandbox(&opts, Some(&spec)).await?;
            let pricing = factory_proxy::PricingTable::from_config(&self.config.pricing);
            let mut cost = 0.;
            for reviewer in &result.results {
                if reviewer.cli == AgentCli::Antigravity
                    && let Some(entry) = telemetry.get(&reviewer.role)
                    && let Some(tokens) = &entry.usage
                {
                    cost += pricing
                        .cli_usage(entry.model.as_deref().unwrap_or("unknown"), tokens)
                        .cost_usd;
                }
            }
            if proxy.is_some()
                || result
                    .results
                    .iter()
                    .any(|r| r.cli == AgentCli::Antigravity)
            {
                cost += proxy.as_ref().map_or(0., |proxy| proxy.usage().cost_usd);
                println!("Review cost ${cost:.4}");
            }
            if let Some(proxy) = proxy {
                proxy.shutdown().await;
            }
            result
        };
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

#[test]
fn standalone_review_env_keeps_only_reviewer_auth() {
    let fixtures = BTreeMap::from([
        ("OPENAI_API_KEY", "fixture-openai"),
        ("ANTHROPIC_API_KEY", "fixture-anthropic"),
        ("CODEX_HOME", "fixture-codex-profile"),
        ("CLAUDE_CONFIG_DIR", "fixture-claude-profile"),
        ("GITHUB_TOKEN", "fixture-unrelated"),
    ]);
    let env = standalone_review_env(|key| fixtures.get(key).map(|value| (*value).to_owned()));
    assert_eq!(env.len(), 4);
    for key in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
    ] {
        assert_eq!(env[key], fixtures[key]);
    }
}
