use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use certifications_api::{
    core::Settings,
    dal::{
        Store,
        fsm::{MemoryFsm, sha256_hex},
    },
    domain::App,
    presentation,
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn fixture_settings() -> Settings {
    Settings {
        host: "127.0.0.1".into(),
        port: 0,
        development: false,
        database_url: String::new(),
        redis_url: String::new(),
        redis_namespace: "certifications_api:".into(),
        couch_url: String::new(),
        couch_database: "certifications".into(),
        couch_user: String::new(),
        couch_password: String::new(),
        fsm_url: String::new(),
        fsm_key: String::new(),
        fsm_app_name: "certifications".into(),
        annotations_url: String::new(),
        cortex_url: String::new(),
        reports_url: String::new(),
        gateway_url: String::new(),
        certifications_service_key: String::new(),
        clamav: Default::default(),
    }
}

async fn fixture() -> (Router, std::sync::Arc<MemoryFsm>) {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();
    let app = presentation::router(App {
        store,
        settings: fixture_settings(),
        quotas: Default::default(),
        signatures: Default::default(),
    });
    (app, fsm)
}
async fn call(
    app: &Router,
    method: &str,
    path: &str,
    input: Option<Value>,
    admin: bool,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(path);
    if admin {
        req = req.header("x-access-level", "1").header("x-uuid", "admin");
    }
    if input.is_some() {
        req = req.header("content-type", "application/json");
    }
    let res = app
        .clone()
        .oneshot(
            req.body(
                input
                    .map(|v| Body::from(v.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    (
        status,
        headers,
        to_bytes(res.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
}
#[tokio::test]
async fn staged_verified_release_needs_explicit_activation_and_serves_exact_bytes() {
    let (app, fsm) = fixture().await;
    assert_eq!(
        call(&app, "GET", "/downloads/android", None, false).await.0,
        StatusCode::NOT_FOUND
    );
    let bytes = b"signed release fixture";
    fsm.seed("releases/android/one", bytes);
    let input = json!({"version":"2.0.0","build_number":12,"sha256":sha256_hex(bytes),"size_bytes":bytes.len(),"fsm_ref":"releases/android/one"});
    assert_eq!(
        call(
            &app,
            "POST",
            "/admin/downloads/android",
            Some(input.clone()),
            false
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, _, body) = call(&app, "POST", "/admin/downloads/android", Some(input), true).await;
    assert_eq!(status, StatusCode::CREATED);
    let staged: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        call(&app, "GET", "/downloads/android", None, false).await.0,
        StatusCode::NOT_FOUND
    );
    let path = format!(
        "/admin/downloads/android/{}/activate",
        staged["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&app, "POST", &path, None, true).await.0,
        StatusCode::OK
    );
    let (_, _, body) = call(&app, "GET", "/downloads/android", None, false).await;
    let meta: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        meta["download_url"],
        "/apps/certifications/v1/downloads/android/apk"
    );
    assert_eq!(meta["filename"], "certifications-android.apk");
    assert!(meta.get("fsm_ref").is_none());
    let (status, headers, body) = call(&app, "GET", "/downloads/android/apk", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    assert_eq!(
        headers["content-type"],
        "application/vnd.android.package-archive"
    );
    assert_eq!(headers["etag"], format!("\"{}\"", sha256_hex(bytes)));
    let (_, headers, body) = call(&app, "HEAD", "/downloads/android/apk", None, false).await;
    assert!(body.is_empty());
    assert_eq!(headers["content-length"], bytes.len().to_string());
    // Failed activation leaves the last verified release active.
    fsm.seed("releases/android/two", b"second");
    let input = json!({"version":"2.0.1","build_number":13,"sha256":sha256_hex(b"second"),"size_bytes":6,"fsm_ref":"releases/android/two"});
    let (_, _, body) = call(&app, "POST", "/admin/downloads/android", Some(input), true).await;
    let second: Value = serde_json::from_slice(&body).unwrap();
    fsm.seed("releases/android/two", b"broken");
    let path = format!(
        "/admin/downloads/android/{}/activate",
        second["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&app, "POST", &path, None, true).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        call(&app, "GET", "/downloads/android/apk", None, false)
            .await
            .2,
        bytes
    );
}
#[tokio::test]
async fn linux_metadata_is_private_until_verified_and_active() {
    let (app, fsm) = fixture().await;
    let bytes = b"linux archive fixture";
    fsm.seed("releases/linux/one", bytes);
    let mut input = json!({"version":"2.0.0","build_number":12,"sha256":sha256_hex(bytes),"size_bytes":bytes.len(),"fsm_ref":"releases/linux/one"});
    input["sha256"] = json!("0".repeat(64));
    assert_eq!(
        call(
            &app,
            "POST",
            "/admin/downloads/linux-x64",
            Some(input.clone()),
            true
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    input["sha256"] = json!(sha256_hex(bytes));
    let (_, _, body) = call(
        &app,
        "POST",
        "/admin/downloads/linux-x64",
        Some(input),
        true,
    )
    .await;
    let staged: Value = serde_json::from_slice(&body).unwrap();
    let path = format!(
        "/admin/downloads/linux-x64/{}/activate",
        staged["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&app, "POST", &path, None, true).await.0,
        StatusCode::OK
    );
    let (status, headers, body) =
        call(&app, "GET", "/downloads/linux-x64/tar.gz", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    assert_eq!(headers["content-type"], "application/gzip");
    assert_eq!(
        call(&app, "GET", "/downloads/windows", None, false).await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn exact_size_corrupt_terminal_bytes_are_never_emitted() {
    use certifications_api::domain::app_releases::{self, Platform, RegisterInput};
    use futures_util::StreamExt;
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();
    fsm.seed("release", b"trusted");
    let release = app_releases::register(
        &store,
        Platform::Android,
        RegisterInput {
            version: "2.0.0".into(),
            build_number: 1,
            sha256: sha256_hex(b"trusted"),
            size_bytes: 7,
            fsm_ref: "release".into(),
        },
    )
    .await
    .unwrap();
    // An existing release pointer protects this Media item from other cleanup.
    certifications_api::domain::cleanup::delete_fsm_or_queue(&store, "release")
        .await
        .unwrap();
    assert!(fsm.has_blob("release"));
    fsm.seed("release", b"corrupt");
    let mut stream = app_releases::checked_stream(&store, &release)
        .await
        .unwrap();
    assert!(stream.next().await.unwrap().is_err());
}

#[tokio::test]
async fn apple_channels_fail_closed_and_verified_release_streams_exact_bytes() {
    use certifications_api::domain::apple_releases::{AppleReleaseManifest, AppleReleaseSource};
    let bytes = b"synthetic signed-package byte fixture, not an Apple application";
    let manifest = json!({"schema_version":1,"releases":[{
        "platform":"macos-arm64","version":"2.4.0","build_number":18,
        "filename":"certifications-macos-universal.zip","size_bytes":bytes.len(),"sha256":sha256_hex(bytes),
        "fsm_key":"certifications/releases/apple-fixture","architectures":["arm64","x86_64"],
        "signing_team_id":"QA12345678","signing_identity_sha256":"a".repeat(64),
        "notarization_id":"00000000-0000-4000-8000-000000000079",
        "readiness_receipt_sha256":"b".repeat(64),"minimum_os_version":"10.15"
    },{"platform":"ios","version":"2.4.0","build_number":18,
        "install_url":"https://testflight.apple.com/join/AbCd1234","channel":"testflight",
        "readiness_receipt_sha256":"c".repeat(64),"verified_at":"2026-01-01T00:00:00Z"}]});
    let source = AppleReleaseSource::Configured(
        serde_json::from_value::<AppleReleaseManifest>(manifest.clone())
            .unwrap()
            .validate()
            .unwrap(),
    );
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    fsm.seed("certifications/releases/apple-fixture", bytes);
    store.fsm = fsm.clone();
    let app = presentation::app_downloads::routes_with_source(source).with_state(App {
        store,
        settings: fixture_settings(),
        quotas: Default::default(),
        signatures: Default::default(),
    });
    let (status, _, body) = call(&app, "GET", "/downloads/macos-arm64", None, false).await;
    assert_eq!(status, StatusCode::OK);
    let meta: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(meta["available"], true);
    assert_eq!(
        meta["download_path"],
        "/apps/certifications/v1/downloads/macos-arm64/zip"
    );
    assert!(!String::from_utf8(body).unwrap().contains("fsm_key"));
    let (status, headers, body) =
        call(&app, "GET", "/downloads/macos-arm64/zip", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    assert_eq!(headers["content-type"], "application/zip");
    let (status, _, body) = call(&app, "HEAD", "/downloads/macos-arm64/zip", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
    let (status, _, body) = call(&app, "GET", "/downloads/ios", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["distribution"],
        "testflight"
    );
    let (status, _, _) = call(&app, "GET", "/downloads/ios/ipa", None, false).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let mut bad = manifest.clone();
    bad["releases"][1]["install_url"] = json!("https://untrusted.example/app");
    assert!(
        serde_json::from_value::<AppleReleaseManifest>(bad)
            .unwrap()
            .validate()
            .is_none()
    );
    let mut bad = manifest;
    bad["releases"][0]["fsm_key"] = json!("https://untrusted.example/app.zip");
    assert!(
        serde_json::from_value::<AppleReleaseManifest>(bad)
            .unwrap()
            .validate()
            .is_none()
    );
}

#[tokio::test]
async fn apple_unconfigured_and_invalid_sources_have_distinct_safe_states() {
    use certifications_api::domain::apple_releases::AppleReleaseSource;
    for (source, expected) in [
        (AppleReleaseSource::Unconfigured, StatusCode::OK),
        (AppleReleaseSource::Invalid, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let app = presentation::app_downloads::routes_with_source(source).with_state(App {
            store: Store::fixture().await,
            settings: fixture_settings(),
            quotas: Default::default(),
            signatures: Default::default(),
        });
        for platform in ["macos-arm64", "macos-x64", "ios"] {
            let (status, _, body) =
                call(&app, "GET", &format!("/downloads/{platform}"), None, false).await;
            assert_eq!(status, expected);
            if status == StatusCode::OK {
                assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap(),
                    json!({"available":false,"platform":platform})
                );
            }
        }
    }
}
