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
    let app = presentation::app_downloads::routes_with_source(
        certifications_api::domain::apple_releases::AppleReleaseSource::Unconfigured,
    )
    .layer(axum::middleware::from_fn(presentation::auth::admin_guard))
    .with_state(App {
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

#[tokio::test]
async fn macos_and_ios_register_activate_and_stream_via_app_releases() {
    let (app, fsm) = fixture().await;
    let cases = [
        (
            "macos",
            "releases/macos/one",
            b"macos-zip-fixture-bytes".as_slice(),
            "/apps/certifications/v1/downloads/macos/development.zip",
            "/downloads/macos/development.zip",
            "application/zip",
            "certifications-macos-universal-development.zip",
        ),
        (
            "ios",
            "releases/ios/one",
            b"ios-ipa-fixture-bytes".as_slice(),
            "/apps/certifications/v1/downloads/ios/manual.ipa",
            "/downloads/ios/manual.ipa",
            "application/octet-stream",
            "certifications-ios-universal-manual.ipa",
        ),
    ];

    for (platform, fsm_ref, bytes, expected_url, local_path, expected_mime, expected_name) in cases
    {
        fsm.seed(fsm_ref, bytes);
        let input = json!({
            "version": "2.6.0",
            "build_number": 42,
            "sha256": sha256_hex(bytes),
            "size_bytes": bytes.len(),
            "fsm_ref": fsm_ref
        });
        let (st, _, body) = call(
            &app,
            "POST",
            &format!("/admin/downloads/{platform}"),
            Some(input),
            true,
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let staged: Value = serde_json::from_slice(&body).unwrap();
        let activate_path = format!(
            "/admin/downloads/{platform}/{}/activate",
            staged["id"].as_str().unwrap()
        );
        assert_eq!(
            call(&app, "POST", &activate_path, None, true).await.0,
            StatusCode::OK
        );

        let (st, _, body) = call(&app, "GET", &format!("/downloads/{platform}"), None, false).await;
        assert_eq!(st, StatusCode::OK);
        let meta: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(meta["available"], true);
        assert_eq!(meta["source"], "fsm");
        assert_eq!(meta["platform"], platform);
        assert_eq!(meta["version"], "2.6.0");
        assert_eq!(meta["build_number"], 42);
        assert_eq!(meta["download_url"], expected_url);
        assert_eq!(meta["filename"], expected_name);
        assert_eq!(meta["sha256"], sha256_hex(bytes));

        let (st, headers, body) = call(&app, "GET", local_path, None, false).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body, bytes);
        assert_eq!(headers["content-type"], expected_mime);
        assert_eq!(headers["etag"], format!("\"{}\"", sha256_hex(bytes)));

        let (st, headers, body) = call(&app, "HEAD", local_path, None, false).await;
        assert_eq!(st, StatusCode::OK);
        assert!(body.is_empty());
        assert_eq!(headers["content-length"], bytes.len().to_string());
    }
}

#[tokio::test]
async fn github_fallback_resolves_caches_streams_and_supports_range() {
    use axum::{http::HeaderMap, response::Response, routing::get};
    use certifications_api::domain::{
        app_releases::GithubReleaseFallback, apple_releases::AppleReleaseSource,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let mac_bytes = b"0123456789abcdef-macos".to_vec();
    let ios_bytes = b"0123456789abcdef-ios".to_vec();
    let mac_sha = sha256_hex(&mac_bytes);
    let ios_sha = sha256_hex(&ios_bytes);
    let api_hits = Arc::new(AtomicUsize::new(0));
    let api_hits_srv = api_hits.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let base_srv = base.clone();
    let mac_bytes_srv = mac_bytes.clone();
    let ios_bytes_srv = ios_bytes.clone();
    let mac_sha_srv = mac_sha.clone();

    let mock_gh = Router::new()
        .route(
            "/releases",
            get(move || {
                let api_hits_srv = api_hits_srv.clone();
                let base_srv = base_srv.clone();
                let mac_sha_srv = mac_sha_srv.clone();
                let mac_len = mac_bytes_srv.len();
                let ios_len = ios_bytes_srv.len();
                async move {
                    api_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let sums_url = format!("{base_srv}/dl/SHA256SUMS");
                    let payload = json!([
                        {
                            "tag_name": "v9.9.9-draft",
                            "draft": true,
                            "prerelease": false,
                            "assets": [{
                                "name": "certifications-9.9.9-macos-universal-development.zip",
                                "size": mac_len,
                                "browser_download_url": format!("{base_srv}/dl/mac.zip"),
                                "digest": format!("sha256:{mac_sha_srv}")
                            }]
                        },
                        {
                            "tag_name": "v2.5.1-rc1",
                            "draft": false,
                            "prerelease": true,
                            "assets": [{
                                "name": "certifications-2.5.1-rc1-macos-universal-development.zip",
                                "size": mac_len,
                                "browser_download_url": format!("{base_srv}/dl/mac.zip"),
                                "digest": format!("sha256:{mac_sha_srv}")
                            }]
                        },
                        {
                            "tag_name": "v2.4.0",
                            "draft": false,
                            "prerelease": false,
                            "assets": [
                                {
                                    "name": "certifications-2.4.0-macos-universal-development.zip",
                                    "size": mac_len,
                                    "browser_download_url": format!("{base_srv}/dl/mac.zip"),
                                    "digest": format!("sha256:{mac_sha_srv}")
                                },
                                {
                                    "name": "certifications-2.4.0-ios-universal-manual.ipa",
                                    "size": ios_len,
                                    "browser_download_url": format!("{base_srv}/dl/ios.ipa")
                                },
                                {
                                    "name": "SHA256SUMS",
                                    "size": 120,
                                    "browser_download_url": sums_url
                                }
                            ]
                        }
                    ]);
                    (StatusCode::OK, axum::Json(payload))
                }
            }),
        )
        .route(
            "/dl/SHA256SUMS",
            get({
                let ios_sha = ios_sha.clone();
                move || {
                    let body =
                        format!("{ios_sha}  certifications-2.4.0-ios-universal-manual.ipa\n");
                    async move { (StatusCode::OK, body) }
                }
            }),
        )
        .route(
            "/dl/mac.zip",
            get({
                let mac_bytes = mac_bytes.clone();
                move |headers: HeaderMap| {
                    let mac_bytes = mac_bytes.clone();
                    async move {
                        if let Some(range) = headers.get("range").and_then(|v| v.to_str().ok())
                            && range == "bytes=0-3"
                        {
                            return Response::builder()
                                .status(StatusCode::PARTIAL_CONTENT)
                                .header("content-length", "4")
                                .header("content-range", format!("bytes 0-3/{}", mac_bytes.len()))
                                .body(Body::from(mac_bytes[0..4].to_vec()))
                                .unwrap();
                        }
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-length", mac_bytes.len().to_string())
                            .body(Body::from(mac_bytes))
                            .unwrap()
                    }
                }
            }),
        )
        .route(
            "/dl/ios.ipa",
            get({
                let ios_bytes = ios_bytes.clone();
                move || {
                    let ios_bytes = ios_bytes.clone();
                    async move {
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-length", ios_bytes.len().to_string())
                            .body(Body::from(ios_bytes))
                            .unwrap()
                    }
                }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, mock_gh).await.unwrap() });

    let github = GithubReleaseFallback::for_mock(format!("{base}/releases"));
    let app =
        presentation::app_downloads::routes_with_sources(AppleReleaseSource::Unconfigured, github)
            .with_state(App {
                store: Store::fixture().await,
                settings: fixture_settings(),
                quotas: Default::default(),
                signatures: Default::default(),
            });

    // Stable v2.4.0 is preferred over draft v9.9.9 and prerelease v2.5.1-rc1.
    let (st, _, body) = call(&app, "GET", "/downloads/macos", None, false).await;
    assert_eq!(st, StatusCode::OK);
    let mac_meta: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(mac_meta["available"], true);
    assert_eq!(mac_meta["source"], "github");
    assert_eq!(mac_meta["version"], "2.4.0");
    assert!(mac_meta["build_number"].is_null());
    assert_eq!(mac_meta["sha256"], mac_sha);
    assert_eq!(
        mac_meta["filename"],
        "certifications-2.4.0-macos-universal-development.zip"
    );

    // iOS resolves SHA-256 from SHA256SUMS asset and hits cache (api_hits stays 1!).
    let (st, _, body) = call(&app, "GET", "/downloads/ios", None, false).await;
    assert_eq!(st, StatusCode::OK);
    let ios_meta: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(ios_meta["source"], "github");
    assert_eq!(ios_meta["version"], "2.4.0");
    assert_eq!(ios_meta["sha256"], ios_sha);
    assert_eq!(api_hits.load(Ordering::SeqCst), 1);

    // HEAD, full GET, and Range GET all work.
    let (st, headers, body) = call(
        &app,
        "HEAD",
        "/downloads/macos/development.zip",
        None,
        false,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.is_empty());
    assert_eq!(headers["content-length"], mac_bytes.len().to_string());
    assert_eq!(headers["accept-ranges"], "bytes");

    let (st, _, body) = call(&app, "GET", "/downloads/macos/development.zip", None, false).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, mac_bytes);

    let req = Request::builder()
        .method("GET")
        .uri("/downloads/macos/development.zip")
        .header("range", "bytes=0-3")
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        res.headers()["content-range"],
        format!("bytes 0-3/{}", mac_bytes.len())
    );
    let chunk = to_bytes(res.into_body(), 1024).await.unwrap();
    assert_eq!(&chunk[..], b"0123");

    let (st, _, body) = call(&app, "GET", "/downloads/ios/manual.ipa", None, false).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body, ios_bytes);

    server.abort();
}

#[test]
fn trusted_github_download_url_validation_rejects_untrusted_hosts() {
    use certifications_api::domain::app_releases::{
        is_safe_byte_range, is_trusted_github_download_url,
    };
    use reqwest::Url;

    let allowed = [
        "https://github.com/wilsonborba/certifications/releases/download/v2.4.0/certifications-2.4.0-ios-universal-manual.ipa",
        "https://objects.githubusercontent.com/github-production-release-asset-123/abc",
        "https://release-assets.githubusercontent.com/asset.zip",
    ];
    for raw in allowed {
        assert!(
            is_trusted_github_download_url(&Url::parse(raw).unwrap()),
            "expected trusted URL: {raw}"
        );
    }

    let rejected = [
        "http://github.com/wilsonborba/certifications/releases/download/v2.4.0/a.ipa",
        "https://github.com/otheruser/certifications/releases/download/v2.4.0/a.ipa",
        "https://github.com/wilsonborba/certifications/archive/main.zip",
        "https://evil.example/certifications.ipa",
        "https://githubusercontent.com/evil",
        "https://evil.githubusercontent.com.attacker.com/a",
        "https://user:pass@objects.githubusercontent.com/a",
        "https://objects.githubusercontent.com:8443/a",
    ];
    for raw in rejected {
        assert!(
            !is_trusted_github_download_url(&Url::parse(raw).unwrap()),
            "expected rejected URL: {raw}"
        );
    }

    assert!(is_safe_byte_range("bytes=0-1023"));
    assert!(is_safe_byte_range("bytes=100-"));
    assert!(!is_safe_byte_range("items=0-10"));
    assert!(!is_safe_byte_range("bytes=0-10\r\nX-Injected: 1"));
}
