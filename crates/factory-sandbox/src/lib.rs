//! Fail-closed OS sandboxing, credential scrubbing, process-group reaping, and CoW hydration.
mod backend;
mod bwrap;
mod env;
mod hydrate;
mod proc;
mod seatbelt;
mod windows;

pub use backend::{DisabledBackend, default_backend, find_on_path, is_native_sandbox_available};
pub use bwrap::{LinuxBwrapBackend, bwrap_args};
pub use env::{
    ANTIGRAVITY_SYNTHETIC_SSH_CONNECTION, ManagedOAuthSandboxConfig, build_default_policy,
    configure_antigravity, configure_managed_antigravity, configure_managed_claude,
    configure_managed_codex, configure_managed_oauth, is_sensitive_env_key, sanitize_env,
    sanitized_host_env,
};
pub use hydrate::{
    BuildSemaphore, HydrateResult, HydrateSandbox, build_tool_env, hydrate_worktree,
};
pub use proc::{
    DEFAULT_MAX_OUTPUT_BYTES, SandboxedChild, run_process_group, spawn_sandboxed_process,
};
pub use seatbelt::{MacOsSeatbeltBackend, SANDBOX_EXEC, seatbelt_profile};
pub use windows::WindowsRestrictedBackend;
