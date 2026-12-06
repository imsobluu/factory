use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const BUILD_ID: &str = match option_env!("FACTORY_BUILD_ID") {
    Some(id) => id,
    None => env!("CARGO_PKG_VERSION"),
};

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
