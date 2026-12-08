use crate::{
    Result, VerifyError,
    paths::{beneath, open_regular},
    process::{available, clean_env, run},
    tamper::NODE_DIRS,
};
use factory_core::{SandboxBackend, SandboxSpec, SandboxedCommand, StepSummary};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug, Clone)]
pub struct StackCheckOptions {
    pub skip_repo_hook: bool,
    pub secrets_already_verified: bool,
    pub timeout: Duration,
}
impl Default for StackCheckOptions {
    fn default() -> Self {
        Self {
            skip_repo_hook: false,
            secrets_already_verified: false,
            timeout: Duration::from_secs(900),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackStepResult {
    #[serde(flatten)]
    pub summary: StepSummary,
    pub stdout: String,
    pub stderr: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackCheckResult {
    pub ok: bool,
    pub mode: String,
    pub steps: Vec<StackStepResult>,
}

pub(crate) struct Step {
    pub(crate) dir: PathBuf,
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
}
impl Step {
    fn new(dir: &Path, program: &str, args: &[&str]) -> Self {
        Self {
            dir: dir.into(),
            program: program.into(),
            args: args.iter().map(|v| v.to_string()).collect(),
        }
    }
}

pub(crate) fn plan(root: &Path, skip_hook: bool) -> Result<(Vec<Step>, &'static str)> {
    let mut steps = Vec::new();
    if !skip_hook && beneath(root, Path::new("scripts/verify.sh"))?.try_exists()? {
        open_regular(root, Path::new("scripts/verify.sh"))?;
        return Ok((
            vec![Step::new(root, "bash", &["scripts/verify.sh"])],
            "repo-hook",
        ));
    }
    if root.join("Cargo.toml").try_exists()? {
        let mut toml = String::new();
        open_regular(root, Path::new("Cargo.toml"))?.read_to_string(&mut toml)?;
        let workspace = toml.lines().any(|l| {
            l.split('#')
                .next()
                .is_some_and(|s| s.trim() == "[workspace]")
        });
        steps.push(Step::new(
            root,
            "cargo",
            if workspace {
                &["fmt", "--all", "--check"]
            } else {
                &["fmt", "--check"]
            },
        ));
        for action in ["clippy", "test"] {
            let mut args = vec![action];
            if workspace {
                args.push("--workspace");
            }
            if action == "clippy" {
                args.extend(["--all-targets", "--", "-D", "warnings"]);
            }
            steps.push(Step::new(root, "cargo", &args));
        }
    }
    for sub in NODE_DIRS {
        let relative = Path::new(sub).join("package.json");
        if !beneath(root, &relative)?.try_exists()? {
            continue;
        }
        let pkg: serde_json::Value = serde_json::from_reader(open_regular(root, &relative)?)?;
        let dir = root.join(sub);
        let declared = pkg["packageManager"]
            .as_str()
            .and_then(|v| v.split('@').next());
        let pm = if let Some(pm @ ("pnpm" | "yarn" | "npm")) = declared {
            pm
        } else if dir.join("pnpm-lock.yaml").is_file() || root.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if dir.join("yarn.lock").is_file() || root.join("yarn.lock").is_file() {
            "yarn"
        } else {
            "npm"
        };
        let script = |name: &str| {
            pkg["scripts"][name]
                .as_str()
                .filter(|v| !v.trim().is_empty())
        };
        for name in ["typecheck", "lint", "test", "build"] {
            let Some(value) = script(name) else { continue };
            if name == "test"
                && value
                    .trim_start()
                    .starts_with("echo \"Error: no test specified\"")
                || name == "build" && script("typecheck").is_some()
            {
                continue;
            }
            steps.push(Step::new(&dir, pm, &["run", name]));
        }
    }
    let dirs = [root.to_owned(), beneath(root, Path::new("backend"))?];
    let mut python: Vec<_> = dirs
        .iter()
        .filter(|d| d.join("pyproject.toml").is_file())
        .collect();
    if python.is_empty() {
        python.extend(dirs.iter().find(|d| d.join("pytest.ini").is_file()));
    }
    for dir in python {
        for tool in ["ruff", "pytest"] {
            let env_bin = if cfg!(windows) {
                format!(".venv/Scripts/{tool}.exe")
            } else {
                format!(".venv/bin/{tool}")
            };
            let mut args = Vec::new();
            let program = if available("uv") {
                args.extend(["run", "--no-sync", tool]);
                "uv"
            } else if dir.join(&env_bin).is_file() {
                &env_bin
            } else {
                tool
            };
            if tool == "ruff" {
                args.extend(["check", "."]);
            }
            steps.push(Step::new(dir, program, &args));
        }
    }
    let mode = if steps.is_empty() {
        "none"
    } else {
        "auto-stack"
    };
    Ok((steps, mode))
}

pub async fn run_stack_checks(
    worktree_dir: &Path,
    opts: &StackCheckOptions,
    sandbox: Option<(&dyn SandboxBackend, &SandboxSpec)>,
) -> Result<StackCheckResult> {
    let root = worktree_dir.canonicalize()?;
    if let Some((_, spec)) = sandbox
        && spec.worktree.canonicalize()? != root
    {
        return Err(VerifyError::Invalid("sandbox worktree mismatch".into()));
    }
    let (steps, mode) = plan(&root, opts.skip_repo_hook)?;
    let mut results = Vec::new();
    let mut ok = !steps.is_empty();
    for step in steps {
        let start = Instant::now();
        let mut env = clean_env();
        if opts.secrets_already_verified {
            env.insert("FACTORY_SECRETS_VERIFIED".into(), "1".into());
        }
        let name = format!("{} {}", step.program, step.args.join(" "));
        let output = if let Some((backend, spec)) = sandbox {
            backend
                .run(
                    spec,
                    SandboxedCommand {
                        program: step.program.into(),
                        args: step.args,
                        cwd: step.dir,
                        env,
                        stdin: None,
                        timeout: opts.timeout,
                    },
                )
                .await?
        } else {
            let mut cmd = tokio::process::Command::new(step.program);
            cmd.current_dir(step.dir)
                .args(step.args)
                .env_clear()
                .envs(env);
            run(&mut cmd, None, opts.timeout, 65536).await?
        };
        ok = output.status.success();
        let tail =
            |b: &[u8]| String::from_utf8_lossy(&b[b.len().saturating_sub(65536)..]).into_owned();
        results.push(StackStepResult {
            summary: StepSummary {
                name,
                ok,
                duration_ms: start.elapsed().as_millis() as u64,
                exit_code: output.status.code(),
            },
            stdout: tail(&output.stdout),
            stderr: tail(&output.stderr),
        });
        if !ok {
            break;
        }
    }
    Ok(StackCheckResult {
        ok,
        mode: mode.into(),
        steps: results,
    })
}
