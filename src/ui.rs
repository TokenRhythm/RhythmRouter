use axum::{
    body::Body,
    http::{header, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json,
};
use rust_embed::RustEmbed;
use serde_json::json;

#[derive(RustEmbed)]
#[folder = "web/dist/"]
struct WebAssets;

pub async fn index_handler() -> Response {
    serve_asset("index.html")
}

pub async fn static_or_spa_handler(uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');

    // Never shadow API or gateway endpoints with SPA HTML
    if raw_path.starts_with("api/")
        || raw_path.starts_with("a/")
        || raw_path.starts_with("v1/")
        || raw_path == "api"
        || raw_path == "v1"
    {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("endpoint not found: /{}", raw_path) })),
        )
            .into_response();
    }

    let candidate = raw_path
        .strip_prefix("ui/")
        .unwrap_or(raw_path)
        .trim_start_matches('/');

    if !candidate.is_empty() && WebAssets::get(candidate).is_some() {
        return serve_asset(candidate);
    }

    serve_asset("index.html")
}

fn serve_asset(path: &str) -> Response {
    match WebAssets::get(path) {
        Some(file) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            let cache_ctrl = if path.starts_with("assets/") {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.as_ref())
                .header(header::CACHE_CONTROL, cache_ctrl)
                .body(Body::from(file.data.into_owned()))
                .unwrap()
        }
        None => (
            StatusCode::NOT_FOUND,
            "RhythmRouter UI assets missing; run `pnpm build` in web/",
        )
            .into_response(),
    }
}
