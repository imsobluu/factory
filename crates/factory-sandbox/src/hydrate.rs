//! Copy-on-write worktree hydration, build tool env, and build-slot throttling.
use crate::{backend::find_on_path, env::sanitized_host_env, proc::run_process_group};
use factory_core::{
    BuildClass, FactoryDefaults, RepoConfig, SandboxBackend, SandboxNetwork, SandboxSpec,
    SandboxedCommand,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};

const CLONE_TIMEOUT: Duration = Duration::from_secs(120);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_OUTPUT: usize = 1024 * 1024;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct HydrateResult {
    pub hydrated: Vec<String>,
    pub warnings: Vec<String>,
}

fn is_real_dir(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn label(sub: &str, what: &str, how: &str) -> String {
    if sub.is_empty() {
        format!("{what} ({how})")
    } else {
        format!("{sub}/{what} ({how})")
    }
}

/// CoW-clone `src` to a not-yet-existing `dst`. `Ok(None)` when the platform has no CoW copy.
async fn cow_clone(src: &Path, dst: &Path) -> Result<Option<&'static str>, String> {
    let (args, how): (&[&str], _) = if cfg!(target_os = "macos") {
        (&["-cR"], "apfs-cow")
    } else if cfg!(target_os = "linux") {
        (&["-R", "--reflink=auto"], "reflink")
    } else {
        return Ok(None);
    };
    let mut argv: Vec<&std::ffi::OsStr> = args.iter().map(|a| a.as_ref()).collect();
    argv.extend([src.as_os_str(), dst.as_os_str()]);
    let out = run_process_group(
        "cp",
        argv,
        Path::new("/"),
        &sanitized_host_env(),
        None,
        CLONE_TIMEOUT,
        MAX_OUTPUT,
    )
    .await
    .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(Some(how))
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Sandbox used for dependency installs: the backend plus the worktree's policy.
pub type HydrateSandbox<'a> = (&'a dyn SandboxBackend, &'a SandboxSpec);

/// Run a dependency installer inside the sandbox. Installers execute repository code (Python
/// build backends, `.pnpmfile.cjs`), so without a sandbox they are refused, never run on the host.
async fn install(
    sandbox: Option<HydrateSandbox<'_>>,
    cwd: &Path,
    program: PathBuf,
    args: &[&str],
) -> Result<(), String> {
    let Some((backend, spec)) = sandbox else {
        return Err(
            "no sandbox backend; refusing to run repository install hooks on the host".into(),
        );
    };
    // Both installers run offline, so no network is ever needed.
    let mut spec = spec.clone();
    spec.policy.network = SandboxNetwork::Denied;
    let command = SandboxedCommand {
        program,
        args: args.iter().map(|a| a.to_string()).collect(),
        cwd: cwd.to_path_buf(),
        env: sanitized_host_env(),
        stdin: None,
        timeout: INSTALL_TIMEOUT,
    };
    let out = backend
        .run(&spec, command)
        .await
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err
            .chars()
            .rev()
            .take(400)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect())
    }
}

/// Pre-populate build caches in a fresh worktree. Never fails the run: problems become warnings.
///
/// CoW cache clones run on the host (plain `cp`), but `pnpm install` / `uv sync` run only through
/// `sandbox` with networking denied; with `None` they are skipped with a warning (fail closed).
pub async fn hydrate_worktree(
    repo_dir: &Path,
    worktree_dir: &Path,
    repo_config: &RepoConfig,
    enabled: bool,
    sandbox: Option<HydrateSandbox<'_>>,
) -> HydrateResult {
    hydrate_with(
        repo_dir,
        worktree_dir,
        repo_config,
        enabled,
        sandbox,
        find_on_path,
    )
    .await
}

async fn hydrate_with(
    repo_dir: &Path,
    worktree_dir: &Path,
    _repo_config: &RepoConfig,
    enabled: bool,
    sandbox: Option<HydrateSandbox<'_>>,
    which: fn(&str) -> Option<PathBuf>,
) -> HydrateResult {
    let mut r = HydrateResult::default();
    if !enabled {
        return r;
    }

    let (src, dst) = (repo_dir.join("target"), worktree_dir.join("target"));
    if worktree_dir.join("Cargo.toml").exists() && is_real_dir(&src) && !dst.exists() {
        match cow_clone(&src, &dst).await {
            Ok(Some(how)) => r.hydrated.push(label("", "target", how)),
            Ok(None) => {}
            Err(e) => r.warnings.push(format!("target clone skipped: {e}")),
        }
    }

    for sub in ["", "frontend", "web", "review-ui"] {
        let (wt, main) = (worktree_dir.join(sub), repo_dir.join(sub));
        let dst = wt.join("node_modules");
        if !wt.join("package.json").exists() || dst.exists() {
            continue;
        }
        let src = main.join("node_modules");
        if is_real_dir(&src) {
            match cow_clone(&src, &dst).await {
                Ok(Some(how)) => {
                    r.hydrated.push(label(sub, "node_modules", how));
                    continue;
                }
                Ok(None) => {}
                Err(e) => r.warnings.push(format!(
                    "{} clone failed: {e}",
                    label(sub, "node_modules", "cow")
                )),
            }
        }
        if wt.join("pnpm-lock.yaml").exists()
            && let Some(pnpm) = which("pnpm")
        {
            let args = [
                "install",
                "--frozen-lockfile",
                "--prefer-offline",
                "--ignore-scripts",
            ];
            match install(sandbox, &wt, pnpm, &args).await {
                Ok(()) => r.hydrated.push(label(sub, "node_modules", "pnpm")),
                Err(e) => r
                    .warnings
                    .push(format!("pnpm hydrate failed in {sub:?}: {e}")),
            }
        }
    }

    // Never clone Python .venv: shebangs and editable .pth files hardcode the main checkout path,
    // so the worktree would silently import main-repo code. Recreate offline from uv.lock instead.
    for sub in ["", "backend"] {
        let wt = worktree_dir.join(sub);
        if !wt.join("pyproject.toml").exists() || wt.join(".venv").exists() {
            continue;
        }
        if wt.join("uv.lock").exists()
            && let Some(uv) = which("uv")
        {
            match install(sandbox, &wt, uv, &["sync", "--frozen", "--offline"]).await {
                Ok(()) => r.hydrated.push(label(sub, ".venv", "uv offline")),
                Err(e) => r
                    .warnings
                    .push(format!("uv offline hydrate failed in {sub:?}: {e}")),
            }
        }
    }
    r
}

/// Extra env for build tools inside the sandbox.
pub fn build_tool_env(
    defaults: &FactoryDefaults,
    _repo_config: &RepoConfig,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([
        ("CARGO_TERM_COLOR".to_string(), "never".to_string()),
        (
            "CARGO_BUILD_JOBS".to_string(),
            defaults.cargo_build_jobs.max(1).to_string(),
        ),
    ]);
    // sccache uses a local TCP daemon and host cache directories that strict sandboxes forbid.
    if defaults.sandbox_mode == factory_core::SandboxMode::Disabled
        && std::env::var_os("RUSTC_WRAPPER").is_none()
        && find_on_path("sccache").is_some()
    {
        env.insert("RUSTC_WRAPPER".into(), "sccache".into());
    }
    env
}

/// Independent heavy (`heavy-rust`) and light build slot pools.
#[derive(Debug, Clone)]
pub struct BuildSemaphore {
    heavy: Arc<Semaphore>,
    light: Arc<Semaphore>,
}

impl BuildSemaphore {
    /// Zero slots are clamped to one so a misconfiguration cannot deadlock every build.
    pub fn new(heavy_slots: u32, light_slots: u32) -> Self {
        let pool = |n: u32| Arc::new(Semaphore::new(usize::try_from(n.max(1)).unwrap_or(1)));
        Self {
            heavy: pool(heavy_slots),
            light: pool(light_slots),
        }
    }

    pub fn from_defaults(defaults: &FactoryDefaults) -> Self {
        Self::new(defaults.heavy_build_slots, defaults.light_build_slots)
    }

    /// Wait for a slot of `class`; the slot is released when the permit drops.
    pub async fn acquire(&self, class: BuildClass) -> Result<OwnedSemaphorePermit, AcquireError> {
        let pool = match class {
            BuildClass::HeavyRust => &self.heavy,
            BuildClass::Light => &self.light,
        };
        pool.clone().acquire_owned().await
    }

    pub fn available(&self, class: BuildClass) -> usize {
        match class {
            BuildClass::HeavyRust => self.heavy.available_permits(),
            BuildClass::Light => self.light.available_permits(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::{GitHost, RiskTier, SandboxMode};
    use std::path::PathBuf;

    fn repo() -> RepoConfig {
        RepoConfig {
            path: PathBuf::from("/r"),
            host: GitHost::Github,
            remote: None,
            remote_url: None,
            remote_pattern: None,
            public: false,
            default_branch: "main".into(),
            build_class: BuildClass::HeavyRust,
            required_tags: vec![],
            risk_tier: RiskTier::T1,
            ui_globs: vec![],
            security_globs: vec![],
            notes: None,
        }
    }

    fn defaults() -> FactoryDefaults {
        FactoryDefaults {
            default_builder: factory_core::AgentCli::Codex,
            default_blueprint: factory_core::BlueprintKind::Feature,
            max_repairs: 1,
            max_review_fixes: 1,
            default_concurrency: 1,
            heavy_build_slots: 1,
            light_build_slots: 0,
            cargo_build_jobs: 3,
            holdouts_dir: PathBuf::from("/h"),
            hydrate_worktrees: true,
            sandbox_mode: SandboxMode::Strict,
            lease_ttl_sec: 90,
            heartbeat_interval_sec: 20,
            worktree_gc_enabled: true,
            worktree_retention_hours: 24,
            failed_worktree_retention_hours: 72,
            scheduling: Default::default(),
            provider_transport: Default::default(),
        }
    }

    #[test]
    fn tool_env() {
        let env = build_tool_env(&defaults(), &repo());
        assert_eq!(env["CARGO_TERM_COLOR"], "never");
        assert_eq!(env["CARGO_BUILD_JOBS"], "3");
        assert!(
            !env.contains_key("RUSTC_WRAPPER"),
            "strict sandbox must not auto-inject sccache"
        );
    }

    #[tokio::test]
    async fn semaphore_throttles_per_class() {
        let s = BuildSemaphore::from_defaults(&defaults());
        let heavy = s.acquire(BuildClass::HeavyRust).await.expect("permit");
        assert_eq!(s.available(BuildClass::HeavyRust), 0);
        assert_eq!(s.available(BuildClass::Light), 1, "zero slots clamp to one");
        let blocked =
            tokio::time::timeout(Duration::from_millis(50), s.acquire(BuildClass::HeavyRust)).await;
        assert!(blocked.is_err());
        drop(heavy);
        assert_eq!(s.available(BuildClass::HeavyRust), 1);
    }

    #[tokio::test]
    async fn hydrates_target_and_node_modules_but_never_venv() {
        let repo_dir = tempfile::tempdir().expect("repo");
        let wt = tempfile::tempdir().expect("wt");
        let (r, w) = (repo_dir.path(), wt.path());
        for d in ["target/debug", "node_modules/pkg", ".venv/bin", "web"] {
            std::fs::create_dir_all(r.join(d)).expect("mkdir");
        }
        std::fs::write(r.join("target/debug/x"), "x").expect("w");
        std::fs::write(r.join("node_modules/pkg/index.js"), "x").expect("w");
        std::fs::write(w.join("Cargo.toml"), "").expect("w");
        std::fs::write(w.join("package.json"), "{}").expect("w");
        std::fs::write(w.join("pyproject.toml"), "").expect("w");

        let disabled = hydrate_worktree(r, w, &repo(), false, None).await;
        assert!(disabled.hydrated.is_empty());

        let res = hydrate_worktree(r, w, &repo(), true, None).await;
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(w.join("target/debug/x").exists(), "{res:?}");
            assert!(w.join("node_modules/pkg/index.js").exists(), "{res:?}");
            assert_eq!(res.hydrated.len(), 2, "{res:?}");
        }
        assert!(
            !w.join(".venv").exists(),
            "python .venv must never be cloned"
        );
    }

    fn fake_which(name: &str) -> Option<PathBuf> {
        Some(PathBuf::from(format!("/fake/bin/{name}")))
    }

    fn install_fixture() -> (tempfile::TempDir, tempfile::TempDir) {
        let repo_dir = tempfile::tempdir().expect("repo");
        let wt = tempfile::tempdir().expect("wt");
        for f in [
            "package.json",
            "pnpm-lock.yaml",
            "pyproject.toml",
            "uv.lock",
        ] {
            std::fs::write(wt.path().join(f), "").expect("w");
        }
        (repo_dir, wt)
    }

    #[tokio::test]
    async fn installs_fail_closed_without_sandbox() {
        let (r, w) = install_fixture();
        let res = hydrate_with(r.path(), w.path(), &repo(), true, None, fake_which).await;
        assert!(res.hydrated.is_empty(), "{res:?}");
        assert_eq!(res.warnings.len(), 2, "{res:?}");
        assert!(
            res.warnings.iter().all(|w| w.contains("refusing")),
            "{res:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn installs_run_through_sandbox_offline() {
        use factory_core::{SandboxError, SandboxMode, SandboxPlatform, SandboxPolicy};
        use std::{os::unix::process::ExitStatusExt, process::Output, sync::Mutex};

        #[derive(Default)]
        struct Recorder(Mutex<Vec<(PathBuf, Vec<String>, SandboxNetwork)>>);
        impl SandboxBackend for Recorder {
            fn platform(&self) -> SandboxPlatform {
                SandboxPlatform::MacOsSeatbelt
            }
            fn run<'a>(
                &'a self,
                spec: &'a SandboxSpec,
                command: SandboxedCommand,
            ) -> crate::backend::RunFuture<'a> {
                self.0.lock().expect("lock").push((
                    command.program,
                    command.args,
                    spec.policy.network.clone(),
                ));
                Box::pin(async {
                    Ok::<_, SandboxError>(Output {
                        status: std::process::ExitStatus::from_raw(0),
                        stdout: vec![],
                        stderr: vec![],
                    })
                })
            }
        }

        let (r, w) = install_fixture();
        let spec = SandboxSpec {
            worktree: w.path().to_path_buf(),
            policy: SandboxPolicy {
                mode: SandboxMode::Strict,
                readable: vec![],
                writable: vec![],
                deny_read: vec![],
                deny_write: vec![],
                network: SandboxNetwork::AllowOutbound,
            },
        };
        let rec = Recorder::default();
        let res = hydrate_with(
            r.path(),
            w.path(),
            &repo(),
            true,
            Some((&rec, &spec)),
            fake_which,
        )
        .await;
        assert_eq!(res.hydrated.len(), 2, "{res:?}");
        let calls = rec.0.lock().expect("lock").clone();
        let programs: Vec<_> = calls.iter().map(|c| c.0.clone()).collect();
        assert_eq!(
            programs,
            [
                PathBuf::from("/fake/bin/pnpm"),
                PathBuf::from("/fake/bin/uv")
            ]
        );
        assert!(calls.iter().all(|c| matches!(c.2, SandboxNetwork::Denied)));
        assert!(calls[1].1.contains(&"--offline".to_string()));
    }
}
