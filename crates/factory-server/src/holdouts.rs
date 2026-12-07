use crate::{ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use factory_core::{FactoryConfig, holdout_bundle, sha256};

pub(crate) async fn load(
    config: &FactoryConfig,
    repo: String,
) -> Result<Option<Vec<u8>>, ApiError> {
    if !holdout_bundle::valid_component(&repo) || !config.repos.contains_key(&repo) {
        return Ok(None);
    }
    let root = config.factory.holdouts_dir.clone();
    tokio::task::spawn_blocking(move || holdout_bundle::load(&root, &repo))
        .await
        .map_err(|_| ApiError::internal())?
        .map_err(|_| {
            ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "holdout bundle unavailable",
            )
        })
}

pub(crate) async fn get(
    State(state): State<AppState>,
    Path(repo): Path<String>,
) -> Result<Response, ApiError> {
    if state.server_token.is_none() {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "worker authentication required",
        ));
    }
    let body = load(&state.config(), repo)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "holdout bundle not found"))?;
    let digest = sha256(&body);
    Ok((
        [
            (
                header::CONTENT_TYPE.as_str(),
                "application/octet-stream".into(),
            ),
            (header::CACHE_CONTROL.as_str(), "no-store".into()),
            (header::ETAG.as_str(), format!("\"{digest}\"")),
            (holdout_bundle::DIGEST_HEADER, digest),
        ],
        body,
    )
        .into_response())
}
