use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::OnceLock};

pub const DEFAULT_BUILD_ID: &str = env!("CARGO_PKG_VERSION");

static BUILD_ID_OVERRIDE: OnceLock<&'static str> = OnceLock::new();

/// Set the process-wide build identifier (called once at `factory-cli` startup).
///
/// Keeping `option_env!("FACTORY_BUILD_ID")` out of `factory-core` prevents
/// per-commit release SHAs from invalidating the entire workspace crate graph.
pub fn set_build_id(id: &'static str) {
    let _ = BUILD_ID_OVERRIDE.set(id);
}

/// Active build identifier for the running binary (defaults to the crate version).
pub fn build_id() -> &'static str {
    BUILD_ID_OVERRIDE.get().copied().unwrap_or(DEFAULT_BUILD_ID)
}

pub const RELEASE_ASSETS: [&str; 4] = [
    "factory-aarch64-apple-darwin",
    "factory-x86_64-unknown-linux-gnu",
    "factory-aarch64-unknown-linux-gnu",
    "factory-x86_64-pc-windows-msvc.exe",
];

pub const MAX_RELEASE_ASSET_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub target_version: String,
    pub sha256: BTreeMap<String, String>,
}

pub fn valid_release_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && version.as_bytes()[0].is_ascii_alphanumeric()
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}
