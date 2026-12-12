use crate::domain::auth::reject_caller_authority_fields;
use crate::{
    core::Result,
    domain::{
        App,
        app_releases::{self, Platform, RegisterInput},
    },
    presentation::auth::AdminUser,
};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{Method, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};

pub fn routes() -> Router<App> {
    Router::new()
        .route("/downloads/{platform}", get(metadata))
        .route("/downloads/android/apk", get(android).head(android))
        .route("/downloads/linux-x64/tar.gz", get(linux).head(linux))
        .route("/admin/downloads/{platform}", post(register))
        .route("/admin/downloads/{platform}/{id}/activate", post(activate))
}
async fn metadata(State(app): State<App>, Path(platform): Path<String>) -> Result<Json<Value>> {
    Ok(Json(json!(
        app_releases::active(&app.store, Platform::parse(&platform)?)
            .await?
            .metadata
    )))
}
async fn android(State(app): State<App>, method: Method) -> Result<Response> {
    download(&app, Platform::Android, method).await
}
async fn linux(State(app): State<App>, method: Method) -> Result<Response> {
    download(&app, Platform::LinuxX64, method).await
}
async fn download(app: &App, platform: Platform, method: Method) -> Result<Response> {
    let release = app_releases::active(&app.store, platform).await?;
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(app_releases::checked_stream(&app.store, &release).await?)
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, platform.mime())
        .header(header::CONTENT_LENGTH, release.metadata.size_bytes)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", platform.filename()),
        )
        .header(header::ETAG, format!("\"{}\"", release.metadata.sha256))
        .header("x-content-type-options", "nosniff")
        .body(body)
        .expect("validated static release headers"))
}
async fn register(
    State(app): State<App>,
    _: AdminUser,
    Path(platform): Path<String>,
    Json(raw): Json<Value>,
) -> Result<(StatusCode, Json<Value>)> {
    reject_caller_authority_fields(&raw)?;
    let input: RegisterInput = serde_json::from_value(raw).map_err(|_| {
        crate::core::Error::unprocessable("invalid_release: Invalid release metadata")
    })?;
    let release = app_releases::register(&app.store, Platform::parse(&platform)?, input).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"id":release.id,"active":false,"metadata":release.metadata})),
    ))
}
async fn activate(
    State(app): State<App>,
    _: AdminUser,
    Path((platform, id)): Path<(String, String)>,
) -> Result<Json<Value>> {
    let release = app_releases::activate(&app.store, Platform::parse(&platform)?, &id).await?;
    Ok(Json(
        json!({"id":release.id,"active":true,"metadata":release.metadata}),
    ))
}
