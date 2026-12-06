use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub fn compile_globs(
    patterns: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<GlobSet, globset::Error> {
    let mut set = GlobSetBuilder::new();
    for p in patterns {
        set.add(
            GlobBuilder::new(p.as_ref())
                .literal_separator(true)
                .build()?,
        );
    }
    set.build()
}

pub fn sha256(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    Sha256::digest(bytes)
        .into_iter()
        .flat_map(|byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 15)]),
            ]
        })
        .collect()
}

pub fn expand_home(path: &Path) -> PathBuf {
    if let Ok(suffix) = path.strip_prefix("~")
        && let Some(home) = std::env::home_dir()
    {
        return home.join(suffix);
    }
    path.to_owned()
}

pub fn parse_duration_secs(input: &str, fallback: u64) -> u64 {
    let input = input.trim();
    let (digits, multiplier) = match input.as_bytes().last().map(u8::to_ascii_lowercase) {
        Some(unit @ (b'h' | b'm' | b's')) => (
            &input[..input.len() - 1],
            match unit {
                b'h' => 3600,
                b'm' => 60,
                _ => 1,
            },
        ),
        _ => (input, 1),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return fallback.min(86400);
    }
    let n = digits.parse::<u64>().unwrap_or(u64::MAX);
    if n == 0 {
        fallback.min(86400)
    } else {
        n.saturating_mul(multiplier).min(86400)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureMap {
    pub flows: Vec<FeatureFlow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureFlow {
    pub name: String,
    pub paths: Vec<String>,
    pub checks: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum FeatureMapError {
    #[error("reading feature map: {0}")]
    Io(#[from] io::Error),
    #[error("invalid JSON feature map: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid TOML feature map: {0}")]
    Toml(#[from] toml::de::Error),
    #[error("invalid path glob: {0}")]
    Glob(#[from] globset::Error),
    #[error("expected a .json or .toml feature map")]
    Format,
}
impl FeatureMap {
    pub fn load(path: &Path) -> Result<Self, FeatureMapError> {
        let raw = fs::read_to_string(path)?;
        let map: Self = match path.extension().and_then(|s| s.to_str()) {
            Some("json") => serde_json::from_str(&raw)?,
            Some("toml") => toml::from_str(&raw)?,
            _ => return Err(FeatureMapError::Format),
        };
        for flow in &map.flows {
            compile_globs(&flow.paths)?;
        }
        Ok(map)
    }
}
