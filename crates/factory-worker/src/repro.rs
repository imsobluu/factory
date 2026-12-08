use crate::{Result, WorkerError, runner::git};
use factory_core::*;
use factory_verify::{
    StackCheckOptions, StackStepResult, WorktreeMeta, compute_worktree_tree_sha, run_stack_checks,
};
use std::{path::Path, time::Duration};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ReproGateResult {
    pub proof: ReproProof,
    /// Git tree containing the test-only edits, used to pin their contents through commit.
    pub test_tree: String,
    pub test_files: Vec<String>,
}

fn test_file(path: &str) -> bool {
    let p = Path::new(path);
    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let stem = p.file_stem().and_then(|n| n.to_str()).unwrap_or("");
    let in_tests = p.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("test" | "tests" | "__tests__" | "spec" | "specs")
        )
    });
    let source = matches!(
        p.extension().and_then(|n| n.to_str()),
        Some(
            "rs" | "py"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
                | "go"
                | "rb"
                | "java"
                | "kt"
                | "sh"
                | "c"
                | "cpp"
                | "cs"
                | "swift"
        )
    );
    source
        && (in_tests
            || name.starts_with("test_")
            || stem.ends_with("_test")
            || stem.ends_with(".test")
            || stem.ends_with(".spec")
            || stem.ends_with("Test"))
}

pub(crate) async fn assertion(
    command: Option<&str>,
    backend: &dyn SandboxBackend,
    spec: &SandboxSpec,
    timeout: Duration,
) -> Result<(bool, bool, String)> {
    let mut spec = spec.clone();
    spec.policy.network = SandboxNetwork::loopback_only();
    if let Some(cmd) = command {
        let argv = match cmd {
            "cargo test" => vec!["cargo", "test"],
            "python -m pytest" => vec!["python", "-m", "pytest"],
            _ => return Ok((false, false, "Unsupported regression command".into())),
        };
        let output = backend
            .run(
                &spec,
                SandboxedCommand {
                    program: argv[0].into(),
                    args: argv[1..].iter().map(|s| s.to_string()).collect(),
                    cwd: spec.worktree.clone(),
                    env: crate::builder::base_env(),
                    stdin: None,
                    timeout,
                },
            )
            .await?;
        // pytest distinguishes ordinary test failure (1) from collection, usage, and infra errors.
        let failed = match cmd {
            "python -m pytest" => output.status.code() == Some(1),
            _ => {
                output.status.code() == Some(101)
                    && String::from_utf8_lossy(&output.stdout).contains("test result: FAILED")
            }
        };
        return Ok((
            output.status.success(),
            failed,
            format!("{cmd}: {}", output.status),
        ));
    }
    let result = Box::pin(run_stack_checks(
        &spec.worktree,
        &StackCheckOptions {
            timeout,
            ..Default::default()
        },
        Some((backend, &spec)),
    ))
    .await?;
    let failed = result.steps.last().is_some_and(|s| {
        let code = s.summary.exit_code;
        if s.summary.name.starts_with("cargo test") {
            code == Some(101) && s.stdout.contains("test result: FAILED")
        } else {
            (s.summary.name.contains("pytest")
                || s.summary.name.ends_with("run test")
                || result.mode == "repo-hook")
                && (code == Some(1)
                    || code == Some(101) && s.stdout.contains("test result: FAILED"))
        }
    });
    Ok((
        result.ok,
        failed,
        result
            .steps
            .last()
            .map(step_detail)
            .unwrap_or_else(|| "no deterministic test".into()),
    ))
}

const STEP_EXCERPT_LIMIT: usize = 320;

fn step_detail(step: &StackStepResult) -> String {
    let header = format!("{}: exit {:?}", step.summary.name, step.summary.exit_code);
    if step.summary.ok {
        return header;
    }
    let Some(excerpt) = failure_excerpt(&step.stdout, &step.stderr) else {
        return header;
    };
    format!("{header} — {excerpt}")
}

fn failure_excerpt(stdout: &str, stderr: &str) -> Option<String> {
    fn non_empty_lines(text: &str) -> Vec<&str> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect()
    }
    let out_lines = non_empty_lines(stdout);
    let err_lines = non_empty_lines(stderr);
    let signal = |l: &&str| {
        l.contains("FAILED")
            || l.contains("panicked at")
            || l.contains("Error:")
            || l.contains("error:")
            || l.contains("error[")
            || l.contains("TypeError:")
            || l.contains("AssertionError")
            || l.contains("Caused by:")
            || l.contains("Error code ")
    };
    let mut picked: Vec<&str> = out_lines
        .iter()
        .chain(err_lines.iter())
        .copied()
        .filter(|l| signal(l))
        .take(3)
        .collect();
    if picked.is_empty() {
        let fallback = if !err_lines.is_empty() {
            &err_lines
        } else {
            &out_lines
        };
        picked = fallback.iter().rev().take(3).rev().copied().collect();
    }
    if picked.is_empty() {
        return None;
    }
    let joined = picked
        .join(" | ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.len() <= STEP_EXCERPT_LIMIT {
        Some(joined)
    } else {
        let mut end = STEP_EXCERPT_LIMIT;
        while !joined.is_char_boundary(end) {
            end -= 1;
        }
        Some(format!("{}...", &joined[..end]))
    }
}

pub struct ReproCheckOptions<'a> {
    pub meta: &'a WorktreeMeta,
    pub repo: &'a RepoConfig,
    pub spec: &'a SandboxSpec,
    pub hydrate: bool,
    pub timeout: Duration,
}
impl ReproCheckOptions<'_> {
    /// Rebuild only the sealed Git contents. Ignored builder output cannot establish red or green.
    pub(crate) async fn check_tree(
        &self,
        tree: &str,
        command: Option<&str>,
        backend: &dyn SandboxBackend,
    ) -> Result<(bool, bool, String)> {
        let scratch = tempfile::tempdir()?;
        let dir = scratch.path().canonicalize()?;
        let source = self
            .meta
            .repo_dir
            .to_str()
            .ok_or_else(|| WorkerError::Invalid("non UTF-8 repository".into()))?;
        git(
            &dir,
            &["clone", "--shared", "--no-checkout", "--", source, "."],
        )?;
        git(&dir, &["checkout", "--detach", &self.meta.base_sha])?;
        let mut spec = self.spec.clone();
        spec.policy.writable.retain(|p| p != &spec.worktree);
        spec.policy.deny_write.push(spec.worktree);
        spec.worktree = dir.clone();
        spec.policy.deny_write.push(dir.join(".git"));
        spec.policy.network = SandboxNetwork::Denied;
        factory_sandbox::hydrate_worktree(
            &self.meta.repo_dir,
            &dir,
            self.repo,
            self.hydrate,
            Some((backend, &spec)),
        )
        .await;
        git(&dir, &["read-tree", "--reset", "-u", tree])?;
        let result = assertion(command, backend, &spec, self.timeout).await?;
        if compute_worktree_tree_sha(&dir)? != tree {
            return Err(WorkerError::Stopped(RunStatus::FailTreeMutated));
        }
        Ok(result)
    }
}
pub async fn verify_repro_fails_on_base(
    opts: &ReproCheckOptions<'_>,
    last_message: &str,
    backend: &dyn SandboxBackend,
) -> Result<ReproGateResult> {
    let meta = opts.meta;
    let spec = opts.spec;
    if spec.worktree.canonicalize()? != meta.worktree_dir.canonicalize()? {
        return Err(WorkerError::Invalid(
            "regression sandbox worktree mismatch".into(),
        ));
    }
    if git(&meta.worktree_dir, &["rev-parse", "HEAD"])? != meta.base_sha
        || git(&meta.worktree_dir, &["rev-parse", "--abbrev-ref", "HEAD"])? != meta.branch
    {
        return Err(WorkerError::Stopped(RunStatus::FailBranchDrift));
    }
    let tree = compute_worktree_tree_sha(&meta.worktree_dir)?;
    let files = git(
        &meta.worktree_dir,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &meta.base_sha,
            &tree,
            "--",
        ],
    )?;
    let files: Vec<String> = files.split_terminator('\0').map(str::to_owned).collect();
    let cmd = last_message
        .lines()
        .find_map(|l| l.trim().strip_prefix("FACTORY_REPRO_CMD:"))
        .map(str::trim);
    let eligible = !files.is_empty()
        && files.iter().all(|f| {
            test_file(f)
                && meta
                    .worktree_dir
                    .join(f)
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
        });
    let (failed, excerpt) = if eligible {
        let (_, failed, excerpt) = opts.check_tree(&tree, cmd, backend).await?;
        if tree != compute_worktree_tree_sha(&meta.worktree_dir)? {
            return Err(WorkerError::Stopped(RunStatus::FailTreeMutated));
        }
        (failed, excerpt)
    } else {
        (
            false,
            "Expected changes confined to dedicated regression test files".into(),
        )
    };
    Ok(ReproGateResult {
        proof: ReproProof {
            required: true,
            base_failed: Some(failed),
            patched_passed: None,
            test_command: Some(cmd.unwrap_or("repository stack checks").into()),
            excerpt: Some(excerpt),
        },
        test_tree: tree,
        test_files: files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(
        name: &str,
        ok: bool,
        code: Option<i32>,
        stdout: &str,
        stderr: &str,
    ) -> StackStepResult {
        StackStepResult {
            summary: StepSummary {
                name: name.into(),
                ok,
                duration_ms: 10,
                exit_code: code,
            },
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn step_detail_extracts_failure_lines_and_bounds_length() {
        let ok = step("cargo test --workspace", true, Some(0), "ok", "");
        assert_eq!(step_detail(&ok), "cargo test --workspace: exit Some(0)");

        let failed = step(
            "cargo test --workspace",
            false,
            Some(101),
            "running 14 tests\nslow_verification --- FAILED\nError: unable to open database file\nCaused by:\n    Error code 14: Unable to open the database file\n",
            "",
        );
        let detail = step_detail(&failed);
        assert!(detail.starts_with("cargo test --workspace: exit Some(101) — "));
        assert!(detail.contains("slow_verification --- FAILED"));
        assert!(detail.contains("Error: unable to open database file"));

        let long = step(
            "npm run test",
            false,
            Some(1),
            "",
            &format!("TypeError: {}", "x".repeat(500)),
        );
        let bounded = step_detail(&long);
        assert!(bounded.ends_with("..."));
        assert!(bounded.len() <= "npm run test: exit Some(1) — ".len() + STEP_EXCERPT_LIMIT + 3);
    }
}
