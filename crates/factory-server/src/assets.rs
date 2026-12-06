use axum::{http::header, response::IntoResponse};

const INDEX_HTML: &str = include_str!(env!("FACTORY_UI_INDEX"));
const STYLES_CSS: &str = include_str!(env!("FACTORY_UI_STYLES"));
const APP_JS: &str = include_str!(env!("FACTORY_UI_APP"));

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
}

pub(crate) async fn index() -> impl IntoResponse {
    asset("text/html; charset=utf-8", INDEX_HTML)
}

pub(crate) async fn styles() -> impl IntoResponse {
    asset("text/css; charset=utf-8", STYLES_CSS)
}

pub(crate) async fn app_js() -> impl IntoResponse {
    asset("application/javascript; charset=utf-8", APP_JS)
}
