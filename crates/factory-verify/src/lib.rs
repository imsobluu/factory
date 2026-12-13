//! Host-side verification and explicit, SHA-pinned landing.
pub mod git;
pub mod holdout;
pub mod init;
pub mod issues;
pub mod land;
mod mutation;
pub use mutation::*;
mod paths;
mod policy;
mod process;
pub use policy::*;
pub mod review_gate;
pub mod secrets;
pub mod stacks;
pub mod tamper;

pub use git::*;
pub use holdout::*;
pub use init::*;
pub use issues::*;
pub use land::*;
pub use review_gate::*;
pub use secrets::*;
pub use stacks::*;
pub use tamper::*;

#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    #[error("verification I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{program} failed (exit {code:?})")]
    Command { program: String, code: Option<i32> },
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] factory_store::StoreError),
    #[error(transparent)]
    Sandbox(#[from] factory_core::SandboxError),
    #[error(transparent)]
    Review(#[from] factory_core::ReviewError),
    #[error("verification command timed out")]
    Timeout,
    #[error("provider quota or rate limit exhausted")]
    QuotaLimited,
}
type Result<T> = std::result::Result<T, VerifyError>;

#[cfg(test)]
mod tests;
