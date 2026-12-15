use crate::domain::auth::reject_caller_authority_fields;
use crate::{
    core::Result,
    domain::{
        App,
        app_releases::{self, Platform, RegisterInput},
        apple_releases::{AppleRelease, AppleReleaseSource, IosChannel},
    },
    presentation::auth::AdminUser,
};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path, State},
    http::{Method, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};

pub fn routes() -> Router<App> {
    routes_with_source(AppleReleaseSource::from_env())
}
pub fn routes_with_source(source: AppleReleaseSource) -> Router<App> {
    Router::new()
        .route("/downloads/{platform}", get(metadata))
        .route("/downloads/android/apk", get(android).head(android))
        .route("/downloads/linux-x64/tar.gz", get(linux).head(linux))
        .route(
            "/downloads/macos-arm64/zip",
            get(apple_bytes).head(apple_bytes),
        )
        .route(
            "/downloads/macos-x64/zip",
            get(apple_bytes).head(apple_bytes),
        )
        .layer(Extension(source))
        .route("/admin/downloads/{platform}", post(register))
        .route("/admin/downloads/{platform}/{id}/activate", post(activate))
}
async fn metadata(
    State(app): State<App>,
    Extension(source): Extension<AppleReleaseSource>,
    Path(platform): Path<String>,
) -> Result<Json<Value>> {
    if matches!(platform.as_str(), "macos-arm64" | "macos-x64" | "ios") {
        return apple_metadata(&source, &platform);
    }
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

fn apple_metadata(source: &AppleReleaseSource, platform: &str) -> Result<Json<Value>> {
    let Some(release) = source.release(platform)? else {
        return Ok(Json(json!({"available":false,"platform":platform})));
    };
    Ok(Json(match release {
        AppleRelease::MacosArm64(mac) | AppleRelease::MacosX64(mac) => json!({
            "available":true,"platform":platform,"version":mac.version,"build_number":mac.build_number,
            "filename":mac.filename,"size_bytes":mac.size_bytes,"sha256":mac.sha256,
            "architectures":mac.architectures,"minimum_os_version":mac.minimum_os_version,
            "distribution":"developer_id_notarized","download_path":format!("/apps/certifications/v1/downloads/{platform}/zip")}),
        AppleRelease::Ios(ios) => json!({"available":true,"platform":"ios","version":ios.version,
            "build_number":ios.build_number,"distribution":match ios.channel {IosChannel::AppStore=>"app_store",IosChannel::Testflight=>"testflight"},"install_url":ios.install_url}),
    }))
}
async fn apple_bytes(
    State(app): State<App>,
    Extension(source): Extension<AppleReleaseSource>,
    request: axum::extract::Request,
) -> Result<Response> {
    let platform = request
        .uri()
        .path()
        .rsplit('/')
        .nth(1)
        .ok_or_else(crate::core::Error::missing)?;
    let release = source
        .release(platform)?
        .ok_or_else(crate::core::Error::missing)?;
    let mac = match release {
        AppleRelease::MacosArm64(mac) | AppleRelease::MacosX64(mac) => mac,
        _ => return Err(crate::core::Error::missing()),
    };
    let release = mac.artifact(platform);
    let stream = app_releases::checked_stream(&app.store, &release).await?;
    let body = if request.method() == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(stream)
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_LENGTH, release.metadata.size_bytes)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", release.metadata.filename),
        )
        .header(header::ETAG, format!("\"{}\"", release.metadata.sha256))
        .header("x-content-type-options", "nosniff")
        .body(body)
        .expect("validated Apple release headers"))
}
