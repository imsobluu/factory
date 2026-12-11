use crate::{ApiError, AppState};
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use factory_core::{
    MAX_RELEASE_ASSET_BYTES, RELEASE_ASSETS, ReleaseManifest, build_id, sha256,
    valid_release_version,
};
use std::{collections::BTreeMap, fs, io, path::PathBuf};
use tokio::io::AsyncReadExt;

pub(crate) struct Release {
    dir: PathBuf,
    pub(crate) manifest: ReleaseManifest,
}

impl Release {
    pub(crate) fn load(dir: PathBuf) -> io::Result<Self> {
        let malformed = || io::Error::new(io::ErrorKind::InvalidData, "invalid release SHA256SUMS");
        let mut checksums = BTreeMap::new();
        if !valid_release_version(build_id()) {
            return Err(malformed());
        }
        for line in fs::read_to_string(dir.join("SHA256SUMS"))?.lines() {
            let (hash, name) = line.split_once("  ").ok_or_else(malformed)?;
            if !RELEASE_ASSETS.contains(&name)
                || hash.len() != 64
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                || checksums
                    .insert(name.to_owned(), hash.to_ascii_lowercase())
                    .is_some()
            {
                return Err(malformed());
            }
            let meta = fs::symlink_metadata(dir.join(name))?;
            if !meta.is_file()
                || meta.len() == 0
                || meta.len() > MAX_RELEASE_ASSET_BYTES as u64
                || !sha256(&fs::read(dir.join(name))?).eq_ignore_ascii_case(hash)
            {
                return Err(malformed());
            }
        }
        if checksums.len() != RELEASE_ASSETS.len() {
            return Err(malformed());
        }
        Ok(Self {
            dir,
            manifest: ReleaseManifest {
                target_version: build_id().into(),
                sha256: checksums,
            },
        })
    }
}

pub(crate) async fn manifest(State(state): State<AppState>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(state.advertised_release().cloned()),
    )
        .into_response()
}

pub(crate) async fn asset(
    State(state): State<AppState>,
    Path((version, name)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let not_found = || ApiError::not_found("release asset unavailable");
    let release = state.release.as_ref().ok_or_else(not_found)?;
    if state.is_draining()
        || version != release.manifest.target_version
        || !release.manifest.sha256.contains_key(&name)
    {
        return Err(not_found());
    }
    let file = tokio::fs::File::open(release.dir.join(name))
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "opening release asset");
            ApiError::internal()
        })?;
    let body = Body::from_stream(futures_util::stream::try_unfold(file, |mut file| async {
        let mut buffer = vec![0; 64 * 1024];
        let read = file.read(&mut buffer).await?;
        buffer.truncate(read);
        Ok::<_, io::Error>((read != 0).then(|| (Bytes::from(buffer), file)))
    }));
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response())
}
