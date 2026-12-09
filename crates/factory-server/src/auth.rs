use crate::{ApiError, AppState};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use factory_proxy::constant_time_eq;
use std::net::SocketAddr;

/// Paths a browser must load before it can prompt for the bearer token.
const PUBLIC: [&str; 4] = [
    "/",
    "/assets/styles.css",
    "/assets/app.js",
    "/api/v1/health",
];

/// `ui/app.js` needs `'self'` scripts/styles/fetch and `https:`/`blob:`/`data:` images (forge avatars & evidence thumbnails).
/// Its `node.style[...]` writes are CSSOM and need no `'unsafe-inline'`.
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' https: blob: data:; \
    connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// Fail-closed bearer check (everything outside `PUBLIC` needs the token) plus security headers.
pub(crate) async fn guard(State(s): State<AppState>, req: Request, next: Next) -> Response {
    let public =
        matches!(*req.method(), Method::GET | Method::HEAD) && PUBLIC.contains(&req.uri().path());
    let mut resp = match &s.server_token {
        Some(token) if !public && !authorized(req.headers(), token) => {
            let mut r = ApiError::new(StatusCode::UNAUTHORIZED, "missing or invalid bearer token")
                .into_response();
            r.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            r
        }
        _ => next.run(req).await,
    };
    let h = resp.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    resp
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|t| constant_time_eq(t.trim().as_bytes(), token.as_bytes()))
}

/// Returns true (and warns loudly) when the API is reachable off-host without a token.
pub fn warn_if_exposed(addr: SocketAddr, has_token: bool) -> bool {
    let exposed = !addr.ip().is_loopback() && !has_token;
    if exposed {
        tracing::warn!(
            %addr,
            "factory coordinator bound to a non-loopback address WITHOUT FACTORY_SERVER_TOKEN: \
             anyone on this network can enqueue, claim and cancel runs"
        );
    }
    exposed
}
