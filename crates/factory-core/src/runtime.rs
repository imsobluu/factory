use crate::SandboxMode;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap, future::Future, net::SocketAddr, path::PathBuf, pin::Pin,
    process::Output, time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxPlatform {
    MacOsSeatbelt,
    LinuxBwrap,
    WindowsRestrictedJob,
    Disabled,
}

#[derive(Debug, Clone)]
pub enum SandboxNetwork {
    Denied,
    LoopbackOnly { unix_socket_dirs: Vec<PathBuf> },
    ProxyOnly(SocketAddr),
    AllowOutbound,
}

impl SandboxNetwork {
    pub fn loopback_only() -> Self {
        Self::LoopbackOnly {
            unix_socket_dirs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SandboxPolicy {
    pub mode: SandboxMode,
    /// Read exceptions beneath otherwise hidden roots (for example, one repository's holdouts).
    pub readable: Vec<PathBuf>,
    pub writable: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    pub network: SandboxNetwork,
}

#[derive(Debug, Clone)]
pub struct SandboxSpec {
    pub worktree: PathBuf,
    pub policy: SandboxPolicy,
}

pub struct SandboxedCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Explicit environment after host-side filtering.
    pub env: BTreeMap<String, String>,
    pub stdin: Option<Vec<u8>>,
    pub timeout: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("requested isolation unavailable: {0}")]
    Unavailable(String),
    #[error("invalid sandbox policy: {0}")]
    Policy(String),
    #[error("sandbox execution timed out")]
    Timeout,
    #[error("sandbox I/O: {0}")]
    Io(#[from] std::io::Error),
}

impl SandboxMode {
    /// Resolve configured isolation and the explicit per-run CLI opt-out.
    pub fn for_run(self, unsafe_no_sandbox: bool) -> Result<Self, SandboxError> {
        match (self, unsafe_no_sandbox) {
            (_, true) => Ok(Self::Disabled),
            (Self::Strict, false) => Ok(Self::Strict),
            (Self::Disabled, false) => Err(SandboxError::Policy(
                "disabled sandbox requires an explicit per-run opt-out".into(),
            )),
        }
    }
}

pub trait SandboxBackend: Send + Sync {
    fn platform(&self) -> SandboxPlatform;
    /// Implementations must reject unsupported policy before spawning the command.
    fn run<'a>(
        &'a self,
        spec: &'a SandboxSpec,
        command: SandboxedCommand,
    ) -> Pin<Box<dyn Future<Output = Result<Output, SandboxError>> + Send + 'a>>;
}

#[derive(Clone)]
pub struct ProxyHandle {
    pub listen_addr: SocketAddr,
    pub nonce: String,
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageMetrics {
    pub cost_usd: f64,
    /// Total input, including cache reads and writes.
    pub input_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetPolicy {
    pub max_budget_usd: Option<f64>,
}

impl BudgetPolicy {
    /// Cap for a fresh meter sharing this run's budget.
    pub fn remaining(self, spent_usd: f64) -> Self {
        Self {
            max_budget_usd: self.max_budget_usd.map(|cap| cap - spent_usd),
        }
    }

    /// Called before starting another turn. Invalid accounting fails closed.
    pub fn allows_turn(&self, spent_usd: f64) -> bool {
        spent_usd.is_finite()
            && spent_usd >= 0.0
            && self
                .max_budget_usd
                .is_none_or(|cap| cap.is_finite() && spent_usd < cap)
    }
}

pub fn automation_marker(root: &std::path::Path) -> PathBuf {
    root.join("state/automation.paused")
}

pub fn automation_paused(root: &std::path::Path) -> bool {
    !matches!(std::fs::symlink_metadata(automation_marker(root)), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}
