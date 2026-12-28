use crate::domain::auth::reject_caller_authority_fields;
use crate::{
    core::{Error, Result},
    domain::{
        App,
        app_releases::{self, GithubReleaseFallback, Platform, RegisterInput, UnifiedMetadata},
        apple_releases::{AppleRelease, AppleReleaseSource, IosChannel},
    },
    presentation::auth::AdminUser,
};
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};

pub fn routes() -> Router<App> {
    routes_with_sources(
        AppleReleaseSource::from_env(),
        GithubReleaseFallback::from_env(),
    )
}

pub fn routes_with_source(source: AppleReleaseSource) -> Router<App> {
    routes_with_sources(source, GithubReleaseFallback::disabled())
}

pub fn routes_with_sources(
    source: AppleReleaseSource,
    github: GithubReleaseFallback,
) -> Router<App> {
    Router::new()
        .route("/downloads/{platform}", get(metadata))
        .route("/downloads/macos/installer", get(macos_installer_metadata))
        .route(
            "/downloads/macos/installer.dmg",
            get(macos_installer).head(macos_installer),
        )
        .route("/downloads/android/apk", get(android).head(android))
        .route("/downloads/linux-x64/tar.gz", get(linux).head(linux))
        .route("/downloads/macos/development.zip", get(macos).head(macos))
        .route("/downloads/ios/manual.ipa", get(ios).head(ios))
        .route(
            "/downloads/macos-arm64/zip",
            get(apple_bytes).head(apple_bytes),
        )
        .route(
            "/downloads/macos-x64/zip",
            get(apple_bytes).head(apple_bytes),
        )
        .layer(Extension(source))
        .layer(Extension(github))
        .route("/admin/downloads/{platform}", post(register))
        .route("/admin/downloads/{platform}/{id}/activate", post(activate))
}

async fn metadata(
    State(app): State<App>,
    Extension(source): Extension<AppleReleaseSource>,
    Extension(github): Extension<GithubReleaseFallback>,
    Path(platform): Path<String>,
) -> Result<Json<Value>> {
    if matches!(platform.as_str(), "macos-arm64" | "macos-x64") {
        return apple_metadata(&source, &platform);
    }

    let parsed = Platform::parse(&platform)?;

    // 1. Primary: active verified row in app_releases (FSM bytes).
    match app_releases::active(&app.store, parsed).await {
        Ok(release) => {
            return Ok(Json(json!(UnifiedMetadata::from_fsm(
                parsed,
                &release.metadata
            ))));
        }
        Err(err) if err.0 == StatusCode::NOT_FOUND => {}
        Err(err) => return Err(err),
    }

    // 2. Dynamic GitHub Releases fallback (zero hardcoded versions/sizes/hashes).
    if github.is_enabled()
        && let Ok(Some(asset)) = github.resolve(parsed).await
    {
        return Ok(Json(json!(UnifiedMetadata::from_github(&asset))));
    }

    // 3. For iOS only, fall back to AppleReleaseSource if configured or invalid.
    if parsed == Platform::Ios {
        return apple_metadata(&source, "ios");
    }

    Err(Error::missing())
}

async fn android(
    State(app): State<App>,
    Extension(github): Extension<GithubReleaseFallback>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response> {
    download(&app, &github, Platform::Android, method, &headers).await
}

async fn linux(
    State(app): State<App>,
    Extension(github): Extension<GithubReleaseFallback>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response> {
    download(&app, &github, Platform::LinuxX64, method, &headers).await
}

async fn macos(
    State(app): State<App>,
    Extension(github): Extension<GithubReleaseFallback>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response> {
    download(&app, &github, Platform::Macos, method, &headers).await
}

async fn macos_installer_metadata(
    State(app): State<App>,
    Extension(github): Extension<GithubReleaseFallback>,
) -> Result<Json<Value>> {
    match app_releases::active(&app.store, Platform::MacosInstaller).await {
        Ok(release) => {
            return Ok(Json(json!(UnifiedMetadata::from_fsm(
                Platform::MacosInstaller,
                &release.metadata
            ))));
        }
        Err(err) if err.0 == StatusCode::NOT_FOUND => {}
        Err(err) => return Err(err),
    }
    if github.is_enabled()
        && let Ok(Some(asset)) = github.resolve(Platform::MacosInstaller).await
    {
        return Ok(Json(json!(UnifiedMetadata::from_github(&asset))));
    }
    Err(Error::missing())
}

async fn macos_installer(
    State(app): State<App>,
    Extension(github): Extension<GithubReleaseFallback>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response> {
    download(&app, &github, Platform::MacosInstaller, method, &headers).await
}

async fn ios(
    State(app): State<App>,
    Extension(github): Extension<GithubReleaseFallback>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response> {
    download(&app, &github, Platform::Ios, method, &headers).await
}

async fn download(
    app: &App,
    github: &GithubReleaseFallback,
    platform: Platform,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response> {
    // 1. Primary: active FSM release verified by SHA-256 and exact byte length.
    if let Ok(release) = app_releases::active(&app.store, platform).await {
        let stream_result = if method == Method::HEAD {
            Ok(None)
        } else {
            app_releases::checked_stream(&app.store, &release)
                .await
                .map(Some)
        };
        if let Ok(maybe_stream) = stream_result {
            let body = match maybe_stream {
                Some(stream) => Body::from_stream(stream),
                None => Body::empty(),
            };
            return Ok(Response::builder()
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
                .expect("validated static release headers"));
        }
    }

    // 2. Fallback: dynamic GitHub Releases asset streamed through trusted redirects.
    if github.is_enabled()
        && let Some(asset) = github.resolve(platform).await?
    {
        let head_only = method == Method::HEAD;
        let expected_etag = format!("\"{}\"", asset.sha256);
        let if_range_matches = headers
            .get(header::IF_RANGE)
            .is_none_or(|v| v.as_bytes() == expected_etag.as_bytes());
        let range = if if_range_matches {
            headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        } else {
            None
        };
        if head_only {
            return Ok(Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, platform.mime())
                .header(header::CONTENT_LENGTH, asset.size_bytes)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}\"", asset.filename),
                )
                .header(header::ETAG, format!("\"{}\"", asset.sha256))
                .header("x-content-type-options", "nosniff")
                .body(Body::empty())
                .expect("validated static release headers"));
        }

        let upstream = github.send_download(&asset, false, range).await?;
        let status = upstream.status();
        if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
            return Err(Error::unavailable());
        }
        let mut builder = Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, platform.mime())
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", asset.filename),
            )
            .header(header::ETAG, format!("\"{}\"", asset.sha256))
            .header("x-content-type-options", "nosniff");
        if let Some(len) = upstream.content_length() {
            builder = builder.header(header::CONTENT_LENGTH, len);
        } else if status == StatusCode::OK {
            builder = builder.header(header::CONTENT_LENGTH, asset.size_bytes);
        }
        if let Some(cr) = upstream.headers().get(header::CONTENT_RANGE) {
            builder = builder.header(header::CONTENT_RANGE, cr.clone());
        }
        let stream = upstream.bytes_stream();
        return Ok(builder
            .body(Body::from_stream(stream))
            .expect("validated static release headers"));
    }

    Err(Error::missing())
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
