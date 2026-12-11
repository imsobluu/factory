//! Local and pull-based execution of Factory blueprints.
mod accounts;
pub mod builder;
mod cli_auth_worker;
pub mod coordinator_auth;
mod gc;
mod health;
#[cfg(unix)]
mod holdouts;
mod issues;
mod plan_limits;
pub mod providers;
pub mod remote;
pub mod repro;
mod resources;
pub mod runner;
pub mod token_broker;
mod upgrade;

pub use accounts::mask_provider_profiles;
pub use builder::*;
pub use coordinator_auth::{
    COORDINATOR_QUOTA_COOLDOWN_SEC, HttpLeaseCredentialProvider, LeaseCredentialProvider,
    join_coordinator_relay,
};
pub use remote::*;
pub use repro::*;
pub use runner::*;
pub use token_broker::{ManagedTokenBrokerGuard, codex_managed_cli_args};
pub use upgrade::upgrade;

pub type WorkerStore = dyn factory_core::StateStore<Error = factory_store::StoreError>;
pub type Result<T> = std::result::Result<T, WorkerError>;

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Store(#[from] factory_store::StoreError),
    #[error(transparent)]
    Sandbox(#[from] factory_core::SandboxError),
    #[error(transparent)]
    Verify(#[from] factory_verify::VerifyError),
    #[error(transparent)]
    Proxy(#[from] factory_proxy::ProxyError),
    #[error(transparent)]
    Scope(#[from] factory_proxy::ScopeError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
    #[error("{0}")]
    Invalid(String),
    #[error("run stopped: {0:?}")]
    Stopped(factory_core::RunStatus),
    #[error("run deferred for quota reset at {retry_after}: {reason}")]
    QuotaDeferred { retry_after: i64, reason: String },
}

pub(crate) fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .ok_or_else(|| WorkerError::Invalid("missing output directory".into()))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests;
