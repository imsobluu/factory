use crate::{Result, VerifyError, git::git, paths::open_regular};
use factory_core::{SandboxBackend, SandboxNetwork, SandboxSpec, SandboxedCommand};
use serde::Deserialize;
use std::{io::Read, path::Path, time::Duration};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mutation {
    pub id: String,
    pub path: String,
    pub from: String,
    pub to: String,
    pub command: TestCommand,
}
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestCommand {
    Cargo,
    Pytest,
    Node,
}

#[derive(Debug, PartialEq)]
pub enum MutationResult {
    Killed,
    Survived,
    Invalid,
}

impl Mutation {
    pub fn gate(&self) -> String {
        format!("mutation/{}", self.id)
    }
    fn apply(&self, dir: &Path) -> Result<()> {
        let mut input = String::new();
        open_regular(dir, Path::new(&self.path))?
            .take(4_194_305)
            .read_to_string(&mut input)?;
        if input.len() > 4_194_304
            || self.from.is_empty()
            || self.from == self.to
            || input.matches(&self.from).count() != 1
        {
            return Err(VerifyError::Invalid(format!(
                "ambiguous mutation {}",
                self.id
            )));
        }
        let file = dir.join(&self.path);
        std::fs::remove_file(&file)?;
        std::fs::write(file, input.replacen(&self.from, &self.to, 1))?;
        Ok(())
    }

    pub async fn check(
        &self,
        tree: &str,
        backend: &dyn SandboxBackend,
        base: &SandboxSpec,
        timeout: Duration,
    ) -> Result<MutationResult> {
        let (program, args) = match self.command {
            TestCommand::Cargo => ("cargo", vec!["test", "--offline"]),
            TestCommand::Pytest => ("python", vec!["-m", "pytest"]),
            TestCommand::Node => ("node", vec!["--test"]),
        };
        for mutated in [false, true] {
            let tmp = tempfile::tempdir()?;
            let dir = tmp.path().canonicalize()?;
            let src = base
                .worktree
                .to_str()
                .ok_or_else(|| VerifyError::Invalid("invalid mutation source path".into()))?;
            git(
                &dir,
                &["clone", "--shared", "--no-checkout", "--", src, "."],
            )?;
            git(&dir, &["read-tree", "--reset", "-u", tree])?;
            if mutated {
                self.apply(&dir)?;
            }
            let mut spec = base.clone();
            spec.policy.writable.retain(|p| p != &base.worktree);
            spec.policy
                .deny_write
                .extend([base.worktree.clone(), dir.join(".git")]);
            spec.policy.network = SandboxNetwork::Denied;
            spec.worktree = dir.clone();
            let output = backend
                .run(
                    &spec,
                    SandboxedCommand {
                        program: program.into(),
                        args: args.iter().map(|s| s.to_string()).collect(),
                        cwd: dir,
                        env: crate::process::clean_env(),
                        stdin: None,
                        timeout,
                    },
                )
                .await?;
            if !mutated && !output.status.success() {
                return Ok(MutationResult::Invalid);
            }
            if mutated {
                if output.status.success() {
                    return Ok(MutationResult::Survived);
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                let killed = match self.command {
                    TestCommand::Cargo => {
                        output.status.code() == Some(101) && stdout.contains("test result: FAILED")
                    }
                    TestCommand::Pytest => {
                        output.status.code() == Some(1) && stdout.contains(" failed")
                    }
                    TestCommand::Node => {
                        output.status.code() == Some(1)
                            && (stdout.contains("ERR_ASSERTION")
                                || stdout.contains("AssertionError"))
                    }
                };
                return Ok(if killed {
                    MutationResult::Killed
                } else {
                    MutationResult::Invalid
                });
            }
        }
        Ok(MutationResult::Invalid)
    }
}
