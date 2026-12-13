use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use certifications_api::dal::fsm::sha256_hex;
use certifications_api::dal::reports::{
    BoxFuture, ReadableReportDataset, RenderedVisual, ReportDatasetMaterial, ReportPickerItem,
    ReportsClient,
};
use certifications_api::{
    core::Settings,
    dal::{Store, fsm::MemoryFsm},
    domain::{
        App,
        quotas::{QuotaCache, QuotaConfig},
    },
    presentation,
};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

#[tokio::test]
async fn study_history_is_owner_scoped_stably_paginated_and_filterable() {
    let mut store = Store::fixture().await;
    store.fsm = MemoryFsm::new();
    sqlx::query(
        "INSERT INTO tags(id, slug, label, created_at) VALUES('tag-1', 'biology', 'Biology', 1)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    for (owner, prefix, count) in [("u1", "mine", 55), ("u2", "other", 2)] {
        for n in 0..count {
            let study_id = format!("{prefix}-{n:02}");
            let created_at = 1_700_000_000 + n;
            sqlx::query(
                "INSERT INTO studies(id, owner_id, title, description, created_at, updated_at,
                                    source_origin, status, quiz_id, expires_at)
                 VALUES($1, $2, $3, $4, $5, $6, 'direct', 'active', $7, NULL)",
            )
            .bind(&study_id)
            .bind(owner)
            .bind(format!("Biology study {n:02}"))
            .bind("history fixture")
            .bind(created_at)
            .bind(created_at)
            .bind(if n == 0 { "quiz-1" } else { "" })
            .execute(&store.db)
            .await
            .unwrap();
        }
    }
    sqlx::query(
        "INSERT INTO quizzes(id, owner_id, study_id, visibility, lifecycle_status, active_version_id, created_at, updated_at)
         VALUES('quiz-1', 'u1', 'mine-00', 'private', 'active', 'version-1', 1, 1)",
    )
    .execute(&store.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO quiz_versions(id, quiz_id, version_num, title, created_at)
         VALUES('version-1', 'quiz-1', 1, 'Cell Biology Quiz', 1)",
    )
    .execute(&store.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO quiz_tags(quiz_id, tag_id) VALUES('quiz-1', 'tag-1')")
        .execute(&store.db)
        .await
        .unwrap();

    let app = presentation::router(App {
        store,
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let (status, first) = call(&app, "GET", "/studies?limit=10", Some("u1"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["total"], 55);
    assert_eq!(first["limit"], 10);
    assert_eq!(first["offset"], 0);
    assert_eq!(first["items"].as_array().unwrap().len(), 10);
    assert_eq!(first["items"][0]["id"], "mine-54");
    assert_eq!(first["available_tags"][0]["slug"], "biology");

    let (status, second) = call(&app, "GET", "/studies?limit=10&offset=50", Some("u1"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second["total"], 55);
    assert_eq!(second["offset"], 50);
    assert_eq!(second["items"].as_array().unwrap().len(), 5);
    assert!(
        second["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["id"] != "other-00")
    );

    let (status, filtered) = call(
        &app,
        "GET",
        "/studies?q=cell%20biology&created_from=1700000000&created_to=1700000000&status=active&quiz_id=quiz-1&tag=biology",
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["items"][0]["id"], "mine-00");
    assert_eq!(filtered["available_tags"][0]["slug"], "biology");

    let (status, invalid_range) = call(
        &app,
        "GET",
        "/studies?created_from=1700000001&created_to=1700000000",
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        invalid_range["error"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid_date_range")
    );
}

fn test_settings() -> Settings {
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

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    user: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(u) = user {
        req = req.header("x-uuid", u);
    }
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let resp = app
        .clone()
        .oneshot(
            req.body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn quota_enforces_limits_and_releases_failed_uploads() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();

    let quotas = QuotaCache::default();
    quotas
        .update_in_db(
            &store,
            QuotaConfig {
                max_file_bytes: 70,
                max_study_bytes: 80,
                max_account_bytes: 80,
            },
            "admin-1",
        )
        .await
        .unwrap();
    let refreshed = QuotaCache::default();
    let loaded = refreshed.refresh_from_db(&store).await.unwrap();
    assert_eq!(loaded.max_file_bytes, 70);

    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: refreshed,
        signatures: Default::default(),
    });

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "Quota Study"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap();

    // Failed upload (EICAR) is rejected (422) and releases its byte reservation.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(json!({
            "filename": "bad.txt",
            "mime_type": "text/plain",
            "content_text": "X5O!P%@AP[4\\PZX54(P^)7CC)7}$EICAR-STANDARD-ANTIVIRUS-TEST-FILE!$H+H*"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Valid upload of 45 bytes succeeds.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(json!({
            "filename": "notes.txt",
            "mime_type": "text/plain",
            "content_text": "123456789012345678901234567890123456789012345"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Second upload of 40 bytes exceeds 80-byte account/study quota (413).
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(json!({
            "filename": "notes2.txt",
            "mime_type": "text/plain",
            "content_text": "1234567890123456789012345678901234567890"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);

    let (st, detail) = call(&app, "GET", &format!("/studies/{sid}"), Some("u1"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["quota"]["used_bytes"], 45);
    assert_eq!(detail["quota"]["reserved_bytes"], 0);
    assert_eq!(detail["quota"]["remaining_account_bytes"], 35);
}

async fn call_with_service_key(
    app: &Router,
    method: &str,
    uri: &str,
    user: Option<&str>,
    service_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(u) = user {
        req = req.header("x-uuid", u);
    }
    if let Some(k) = service_key {
        req = req.header("x-service-key", k);
    }
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let resp = app
        .clone()
        .oneshot(
            req.body(Body::from(body.map(|v| v.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn selections_survive_refresh_and_prepared_studies_reuse_fsm_without_upload() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    fsm.seed("annotations/u1/file-1", b"Cell respiration uses ATP.");
    store.fsm = fsm.clone() as Arc<dyn certifications_api::dal::fsm::FsmClient>;

    let mut settings = test_settings();
    settings.certifications_service_key = "ann-svc-key".into();
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    // Prepared study from Annotations arrives filled and reuses stored FSM refs without putting bytes.
    let (st, prepared) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Biology Prep",
            "sources": [{
                "filename": "bio.txt",
                "mime_type": "text/plain",
                "size_bytes": 26,
                "fsm_ref": "annotations/u1/file-1",
                "selection_kind": "passages",
                "selection_spec": "p1:0-25"
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(fsm.put_count(), 0);
    assert_eq!(prepared["sources"][0]["external_ref"], "");
    let sid = prepared["study"]["id"].as_str().unwrap();
    let src_id = prepared["sources"][0]["id"].as_str().unwrap();

    // Cross-user access fails with 403.
    let (st, _) = call(&app, "GET", &format!("/studies/{sid}"), Some("u2"), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Update text passages and verify the selection survives refresh.
    let (st, _) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/sources/{src_id}/selection"),
        Some("u1"),
        Some(json!({"kind": "passages", "spec": "p1:0-10,p1:15-25"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, refreshed) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{src_id}"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(refreshed["selection_kind"], "passages");
    assert_eq!(refreshed["selection_spec"], "p1:0-10,p1:15-25");

    // Analysis summary reflects sources.
    let (st, analysis) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/analysis"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(analysis["total_sources"], 1);
    assert_eq!(analysis["ready_sources"], 1);

    // Expired abandoned draft returns 410 Gone.
    sqlx::query("UPDATE studies SET expires_at = 1 WHERE id = $1")
        .bind(sid)
        .execute(&store.db)
        .await
        .unwrap();
    let (st, _) = call(&app, "GET", &format!("/studies/{sid}"), Some("u1"), None).await;
    assert_eq!(st, StatusCode::GONE);
}

#[tokio::test]
async fn prepared_study_config_persists_durably_and_rejects_invalid_or_cross_owner() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    fsm.seed(
        "annotations/u1/file-1",
        b"Biology lesson content for quiz generation",
    );
    store.fsm = fsm.clone() as Arc<dyn certifications_api::dal::fsm::FsmClient>;

    let mut settings = test_settings();
    settings.certifications_service_key = "ann-svc-key".into();
    let app = presentation::router(App {
        store: store.clone(),
        settings: settings.clone(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    // 1. Invalid configs reject with 422 before any database side effects.
    let count_studies_before: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM studies")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let count_configs_before: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM study_configs")
        .fetch_one(&store.db)
        .await
        .unwrap();

    // Invalid language
    let (st, err) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Invalid Lang Prep",
            "sources": [{
                "filename": "bio.txt",
                "mime_type": "text/plain",
                "size_bytes": 42,
                "fsm_ref": "annotations/u1/file-1"
            }],
            "config": {
                "language": "es",
                "count": 10
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err["error"].as_str().unwrap().contains("invalid_config"));

    // Invalid count > 20
    let (st, err) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Invalid Count Prep",
            "sources": [{
                "filename": "bio.txt",
                "mime_type": "text/plain",
                "size_bytes": 42,
                "fsm_ref": "annotations/u1/file-1"
            }],
            "config": {
                "language": "th",
                "count": 25
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err["error"].as_str().unwrap().contains("invalid_config"));

    // Invalid count < 1
    let (st, err) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Invalid Zero Count Prep",
            "sources": [{
                "filename": "bio.txt",
                "mime_type": "text/plain",
                "size_bytes": 42,
                "fsm_ref": "annotations/u1/file-1"
            }],
            "config": {
                "language": "pt-BR",
                "count": 0
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(err["error"].as_str().unwrap().contains("invalid_config"));

    // Unknown field rejected
    let (st, _) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Unknown Field Prep",
            "sources": [{
                "filename": "bio.txt",
                "mime_type": "text/plain",
                "size_bytes": 42,
                "fsm_ref": "annotations/u1/file-1"
            }],
            "config": {
                "language": "en",
                "count": 10,
                "unexpected": true
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Verify zero database side-effects after failures.
    let count_studies_after: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM studies")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let count_configs_after: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM study_configs")
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(count_studies_before.0, count_studies_after.0);
    assert_eq!(count_configs_before.0, count_configs_after.0);

    // 2. Successful creation with non-default config (Thai, count 15).
    let (st, prepared) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Thai Biology Study",
            "description": "Prepared with Thai and 15 questions",
            "sources": [{
                "filename": "bio.txt",
                "mime_type": "text/plain",
                "size_bytes": 42,
                "fsm_ref": "annotations/u1/file-1",
                "selection_kind": "all",
                "selection_spec": ""
            }],
            "config": {
                "language": "th",
                "count": 15
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(prepared["config"]["language"], "th");
    assert_eq!(prepared["config"]["count"], 15);
    let sid = prepared["study"]["id"].as_str().unwrap();

    // 3. Fresh GET /studies/{id} on the live service returns the durable config.
    let (st, detail) = call(&app, "GET", &format!("/studies/{sid}"), Some("u1"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["config"]["language"], "th");
    assert_eq!(detail["config"]["count"], 15);

    // 4. Server restart simulation: fresh app router on the same store.
    let restarted_app = presentation::router(App {
        store: store.clone(),
        settings: settings.clone(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (st, restarted_detail) = call(
        &restarted_app,
        "GET",
        &format!("/studies/{sid}"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(restarted_detail["config"]["language"], "th");
    assert_eq!(restarted_detail["config"]["count"], 15);

    // 5. Cross-owner denial: another user cannot read this study or its config.
    let (st, _) = call(
        &restarted_app,
        "GET",
        &format!("/studies/{sid}"),
        Some("u2"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 6. List studies succeeds and retains study summary.
    let (st, list) = call(&restarted_app, "GET", "/studies", Some("u1"), None).await;
    assert_eq!(st, StatusCode::OK);
    let items = list["items"].as_array().unwrap();
    assert!(items.iter().any(|item| item["id"] == sid));

    // 7. Prepared study without config defaults to None/null.
    let (st, prep_no_cfg) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "No Config Prep",
            "sources": [{
                "filename": "bio.txt",
                "mime_type": "text/plain",
                "size_bytes": 42,
                "fsm_ref": "annotations/u1/file-1"
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert!(prep_no_cfg.get("config").is_none() || prep_no_cfg["config"].is_null());
    let sid_no_cfg = prep_no_cfg["study"]["id"].as_str().unwrap();

    let (st, detail_no_cfg) = call(
        &app,
        "GET",
        &format!("/studies/{sid_no_cfg}"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(detail_no_cfg.get("config").is_none() || detail_no_cfg["config"].is_null());
}

#[tokio::test]
async fn reports_picker_and_report_source_enforce_permissions_and_unconfigured_503() {
    use certifications_api::{
        core::{Error as CoreError, Result as CoreResult},
        dal::reports::{
            BoxFuture, ReadableReportDataset, ReportDatasetMaterial, ReportInputRef, ReportLineage,
            ReportPickerItem, ReportWatermark, ReportsClient,
        },
    };

    struct MockReports;
    impl ReportsClient for MockReports {
        fn list_readable_reports<'a>(
            &'a self,
            user_id: &'a str,
            _project: Option<&'a str>,
        ) -> BoxFuture<'a, CoreResult<Vec<ReportPickerItem>>> {
            Box::pin(async move {
                if user_id == "u1" {
                    Ok(vec![ReportPickerItem {
                        project: "proj1".into(),
                        report: "rep1".into(),
                        title: "Q4 Metrics".into(),
                        is_restricted: true,
                    }])
                } else {
                    Ok(vec![])
                }
            })
        }
        fn check_report_access<'a>(
            &'a self,
            user_id: &'a str,
            project: &'a str,
            report: &'a str,
        ) -> BoxFuture<'a, CoreResult<ReportPickerItem>> {
            Box::pin(async move {
                if user_id == "u1" && project == "proj1" && report == "rep1" {
                    Ok(ReportPickerItem {
                        project: "proj1".into(),
                        report: "rep1".into(),
                        title: "Q4 Metrics".into(),
                        is_restricted: true,
                    })
                } else {
                    Err(CoreError::forbidden(
                        "report_access_denied: Caller lacks read permission for this report",
                    ))
                }
            })
        }
        fn list_readable_datasets<'a>(
            &'a self,
            user_id: &'a str,
            project: &'a str,
            report: &'a str,
        ) -> BoxFuture<'a, CoreResult<Vec<ReadableReportDataset>>> {
            Box::pin(async move {
                if user_id == "u1" && project == "proj1" && report == "rep1" {
                    Ok(vec![ReadableReportDataset {
                        project: project.into(),
                        report: report.into(),
                        dataset: json!({
                            "dataset_id": "data1",
                            "title": "Counts",
                            "description": "",
                            "equation": null,
                            "data_tier": "public",
                            "fields": [],
                            "filters": [],
                            "can_view": true,
                            "visibility": "public",
                            "meta": null
                        }),
                    }])
                } else if user_id == "u1" && report == "missing" {
                    Err(CoreError::missing())
                } else if user_id == "u2" {
                    Ok(Vec::new())
                } else {
                    Err(CoreError::forbidden(
                        "report_access_denied: Caller lacks read permission for this report",
                    ))
                }
            })
        }
        fn fetch_report_dataset<'a>(
            &'a self,
            user_id: &'a str,
            project: &'a str,
            report: &'a str,
            dataset: &'a str,
        ) -> BoxFuture<'a, CoreResult<ReportDatasetMaterial>> {
            Box::pin(async move {
                if user_id == "u1" && project == "proj1" && report == "rep1" && dataset == "data1" {
                    Ok(ReportDatasetMaterial {
                        visual_context: None,
                        bytes: br#"[{"count":2,"name":"one"}]"#.to_vec(),
                        is_restricted: true,
                        row_count: 1,
                        lineage_sha256: "b".repeat(64),
                        lineage: ReportLineage {
                            calculation_id: "calc1".into(),
                            calculation_version: 1,
                            inputs: vec![ReportInputRef {
                                schema: "items".into(),
                                version: 1,
                            }],
                            source_watermark: [(
                                "items".into(),
                                ReportWatermark {
                                    records: 2,
                                    last_received_at: None,
                                },
                            )]
                            .into(),
                            filters: json!({}),
                            calculated_at: "2026-11-24T00:00:00Z".into(),
                        },
                    })
                } else {
                    Err(CoreError::forbidden(
                        "report_access_denied: Caller lacks read permission for this dataset",
                    ))
                }
            })
        }
        fn render_question_visual<'a>(
            &'a self,
            _user_id: &'a str,
            _prompt: &'a str,
            _visual_spec: &'a Value,
        ) -> BoxFuture<'a, CoreResult<certifications_api::dal::reports::RenderedVisual>> {
            Box::pin(async { Err(CoreError::unavailable()) })
        }
    }

    // Unconfigured Reports returns 503 instead of a stubbed empty list.
    let disabled_store = Store::fixture().await;
    let disabled_app = presentation::router(App {
        store: disabled_store,
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (st, _) = call(&disabled_app, "GET", "/reports/picker", Some("u1"), None).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

    // Configured Reports returns readable reports and enforces read permission on source attach.
    let mut store = Store::fixture().await;
    store.reports = Arc::new(MockReports);
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let (st, picker) = call(&app, "GET", "/reports/picker", Some("u1"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(picker["items"].as_array().unwrap().len(), 1);
    assert_eq!(picker["items"][0]["report"], "rep1");
    assert!(picker["items"][0]["dataset"].is_null());

    // Existing picker can fetch caller-readable dataset descriptors for one explicit report.
    let (st, datasets) = call(
        &app,
        "GET",
        "/reports/picker?project=proj1&report=rep1",
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(datasets["items"].as_array().unwrap().len(), 1);
    assert_eq!(datasets["items"][0]["dataset"]["dataset_id"], "data1");
    assert_eq!(datasets["items"][0]["project"], "proj1");
    assert_eq!(datasets["items"][0]["report"], "rep1");

    let (st, no_datasets) = call(
        &app,
        "GET",
        "/reports/picker?project=proj1&report=rep1",
        Some("u2"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(no_datasets["items"].as_array().unwrap().len(), 0);

    let (st, _) = call(
        &app,
        "GET",
        "/reports/picker?project=proj1&report=missing",
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call(
        &app,
        "GET",
        "/reports/picker?project=proj1&report=rep1",
        Some("u3"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = call(&app, "GET", "/reports/picker?report=rep1", Some("u1"), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(
        &app,
        "GET",
        "/reports/picker?project=proj1&report=../rep1",
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (_, s1) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "U1 Study"})),
    )
    .await;
    let sid1 = s1["id"].as_str().unwrap();
    let (st, src) = call(
        &app,
        "POST",
        &format!("/studies/{sid1}/sources"),
        Some("u1"),
        Some(json!({
            "kind": "report",
            "filename": "Q4 Metrics",
            "external_ref": "proj1/rep1/data1",
            "is_restricted": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(src["source_kind"], "report");
    assert_eq!(src["selection_kind"], "all");
    assert_eq!(src["selection_spec"], "");
    assert_eq!(src["is_restricted"], true);
    assert_eq!(
        src["size_bytes"],
        br#"[{"count":2,"name":"one"}]"#.len() as i64
    );
    assert!(!src["sha256"].as_str().unwrap().is_empty());

    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid1}/sources"),
        Some("u1"),
        Some(json!({
            "kind": "report",
            "filename": "Invalid",
            "external_ref": "proj1/../data1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid1}/sources"),
        Some("u1"),
        Some(json!({
            "kind": "report",
            "filename": "Invalid",
            "external_ref": "proj1/rep1/data1",
            "fsm_ref": "foreign/blob"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, s2) = call(
        &app,
        "POST",
        "/studies",
        Some("u2"),
        Some(json!({"title": "U2 Study"})),
    )
    .await;
    let sid2 = s2["id"].as_str().unwrap();
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid2}/sources"),
        Some("u2"),
        Some(json!({
            "kind": "report",
            "filename": "Q4 Metrics",
            "external_ref": "proj1/rep1/data1"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

fn multipart_body(boundary: &str, filename: &str, mime: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    out.extend_from_slice(data);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

fn minimal_wav(duration_secs: u32) -> Vec<u8> {
    let sample_rate: u32 = 8000;
    let channels: u16 = 1;
    let bits_per_sample: u16 = 8;
    let byte_rate: u32 = sample_rate * (channels as u32) * (bits_per_sample as u32 / 8);
    let data_len: u32 = byte_rate * duration_secs;
    let riff_len: u32 = 36 + data_len;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_len.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // block align
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(44 + data_len as usize, 0x80);
    wav
}

async fn call_raw(
    app: &Router,
    method: &str,
    uri: &str,
    user: Option<&str>,
    content_type: Option<&str>,
    range: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(u) = user {
        req = req.header("x-uuid", u);
    }
    if let Some(ct) = content_type {
        req = req.header("content-type", ct);
    }
    if let Some(r) = range {
        req = req.header("range", r);
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, headers, bytes)
}

#[tokio::test]
async fn multipart_pdf_and_wav_uploads_stream_with_range_preview_metadata_and_quota() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();
    let quotas = QuotaCache::default();
    quotas
        .update_in_db(
            &store,
            QuotaConfig {
                max_file_bytes: 32_768,
                max_study_bytes: 65_536,
                max_account_bytes: 131_072,
            },
            "admin-1",
        )
        .await
        .unwrap();
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas,
        signatures: Default::default(),
    });

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "Binary Sources"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap();

    // 0. A form field that names the caller identity is refused before any upload.
    let spoof_boundary = "----asodyaspoofboundary";
    for field in ["owner_id", "user_id", "user_uuid_id"] {
        let mut spoof = format!(
            "--{spoof_boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\nu2\r\n"
        )
        .into_bytes();
        spoof.extend(multipart_body(
            spoof_boundary,
            "slides.pdf",
            "application/pdf",
            b"%PDF-1.4\n%%EOF",
        ));
        let (st, _, raw) = call_raw(
            &app,
            "POST",
            &format!("/studies/{sid}/sources"),
            Some("u1"),
            Some(&format!("multipart/form-data; boundary={spoof_boundary}")),
            None,
            spoof,
        )
        .await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
        assert!(
            String::from_utf8_lossy(&raw).contains("authority_field_forbidden"),
            "{field}"
        );
    }
    assert_eq!(fsm.put_count(), 0);

    // 1. Multipart PDF upload: valid 1-page PDF with `% /Type /Page` comment & `/Type /Page` in stream -> page_count == 1
    let pdf_bytes = b"%PDF-1.4\n% /Type /Page\n1 0 obj<</Type /Catalog /Pages 2 0 R>>endobj\n2 0 obj<</Type /Pages /Count 1 /Kids[3 0 R]>>endobj\n3 0 obj<</Type /Page /Contents 4 0 R>>endobj\n4 0 obj<</Length 15>>stream\n/Type /Page\nendstream\nendobj\ntrailer<</Root 1 0 R>>\n%%EOF".to_vec();
    let boundary = "----asodya35boundary";
    let body = multipart_body(boundary, "slides.pdf", "application/pdf", &pdf_bytes);
    let (st, _, raw) = call_raw(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        body,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let pdf_src: Value = serde_json::from_slice(&raw).unwrap();
    let pdf_id = pdf_src["id"].as_str().unwrap();
    assert_eq!(pdf_src["mime_type"], "application/pdf");
    assert_eq!(pdf_src["size_bytes"], pdf_bytes.len() as i64);
    assert_eq!(fsm.put_count(), 1);

    // Preview returns cheap PDF page_count + content_url + supports_range
    let (st, preview) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{pdf_id}/preview"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(preview["page_count"], 1);
    assert_eq!(preview["supports_range"], true);
    assert_eq!(
        preview["content_url"],
        format!("/studies/{sid}/sources/{pdf_id}/content")
    );
    assert!(preview["duration_seconds"].is_null());

    // Full content + Range 206 + invalid Range 416 + cross-user 403
    let (st, hdrs, bytes) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{pdf_id}/content"),
        Some("u1"),
        None,
        None,
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs.get("accept-ranges").unwrap(), "bytes");
    assert_eq!(hdrs.get("cache-control").unwrap(), "no-store");
    assert_eq!(hdrs.get("content-type").unwrap(), "application/pdf");
    assert_eq!(bytes, pdf_bytes);

    let (st, hdrs, slice) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{pdf_id}/content"),
        Some("u1"),
        None,
        Some("bytes=0-4"),
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(hdrs.get("cache-control").unwrap(), "no-store");
    assert_eq!(
        hdrs.get("content-range").unwrap().to_str().unwrap(),
        format!("bytes 0-4/{}", pdf_bytes.len())
    );
    assert_eq!(slice, b"%PDF-");

    let (st, hdrs, _) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{pdf_id}/content"),
        Some("u1"),
        None,
        Some("bytes=99999-100000"),
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(hdrs.get("cache-control").unwrap(), "no-store");

    let (st, _, _) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{pdf_id}/content"),
        Some("u2"),
        None,
        None,
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 2. Multipart WAV audio upload + duration_seconds metadata + interval selection
    let wav_bytes = minimal_wav(2);
    let wav_body = multipart_body(boundary, "lecture.wav", "audio/wav", &wav_bytes);
    let (st, _, raw) = call_raw(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        wav_body,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let wav_src: Value = serde_json::from_slice(&raw).unwrap();
    let wav_id = wav_src["id"].as_str().unwrap();

    let (st, wav_preview) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{wav_id}/preview"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!((wav_preview["duration_seconds"].as_f64().unwrap() - 2.0).abs() < 0.01);
    assert!(wav_preview["page_count"].is_null());

    // 3. Invalid magic bytes rejected without consuming FSM or quota
    let bad_pdf = multipart_body(boundary, "evil.pdf", "application/pdf", b"not-a-pdf-header");
    let (st, _, _) = call_raw(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        bad_pdf,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(fsm.put_count(), 2);

    let (st, detail) = call(&app, "GET", &format!("/studies/{sid}"), Some("u1"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        detail["quota"]["used_bytes"],
        (pdf_bytes.len() + wav_bytes.len()) as i64
    );
    assert_eq!(detail["quota"]["reserved_bytes"], 0);
}

#[tokio::test]
async fn prepared_study_fsm_ref_streams_content_and_link_returns_404() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    let pdf_bytes = b"%PDF-1.4\n1 0 obj<</Type /Catalog /Pages 2 0 R>>endobj\n2 0 obj<</Type /Pages /Count 1 /Kids[3 0 R]>>endobj\n3 0 obj<</Type /Page>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF".to_vec();
    fsm.seed("shared/ann-1/doc.pdf", &pdf_bytes);
    store.fsm = fsm.clone();
    let mut settings = test_settings();
    settings.certifications_service_key = "ann-svc-key".into();
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let (st, study) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Prepared Study",
            "sources": [
                {
                    "filename": "doc.pdf",
                    "mime_type": "application/pdf",
                    "fsm_ref": "shared/ann-1/doc.pdf",
                    "size_bytes": pdf_bytes.len(),
                    "selection_kind": "pages",
                    "selection_spec": "1"
                }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(fsm.put_count(), 0);
    let sid = study["study"]["id"].as_str().unwrap();
    let fsm_src_id = study["sources"][0]["id"].as_str().unwrap();

    let (st, link_src) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(json!({
            "kind": "link",
            "filename": "notes.html",
            "mime_type": "text/html",
            "external_ref": "https://example.org/notes"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let link_src_id = link_src["id"].as_str().unwrap();

    let (st, _, bytes) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{fsm_src_id}/content"),
        Some("u1"),
        None,
        Some("bytes=0-4"),
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, b"%PDF-");

    let (st, _, _) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/sources/{link_src_id}/content"),
        Some("u1"),
        None,
        None,
        vec![],
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn cross_owner_fsm_ref_rejected_with_zero_fsm_reads_and_bounds_enforced() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();
    let quotas = QuotaCache::default();
    quotas
        .update_in_db(
            &store,
            QuotaConfig {
                max_file_bytes: 1024,
                max_study_bytes: 4096,
                max_account_bytes: 8192,
            },
            "admin-1",
        )
        .await
        .unwrap();
    let mut settings = test_settings();
    settings.certifications_service_key = "ann-svc-key".into();
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas,
        signatures: Default::default(),
    });

    // Owner B uploads a private PDF.
    let (_, b_study) = call(
        &app,
        "POST",
        "/studies",
        Some("owner-b"),
        Some(json!({"title": "B Private"})),
    )
    .await;
    let b_sid = b_study["id"].as_str().unwrap();
    let pdf_b = b"%PDF-1.4\n1 0 obj<</Type /Catalog /Pages 2 0 R>>endobj\n2 0 obj<</Type /Pages /Count 1>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF";
    let boundary = "----secboundary35";
    let (st, _, raw_b) = call_raw(
        &app,
        "POST",
        &format!("/studies/{b_sid}/sources"),
        Some("owner-b"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        multipart_body(boundary, "secret.pdf", "application/pdf", pdf_b),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let b_src: Value = serde_json::from_slice(&raw_b).unwrap();
    let b_fsm_ref = b_src["fsm_ref"].as_str().unwrap();

    // Owner A creates a study and tries to reference Owner B's fsm_ref via POST /sources AND /studies/prepared.
    let (_, a_study) = call(
        &app,
        "POST",
        "/studies",
        Some("owner-a"),
        Some(json!({"title": "A Study"})),
    )
    .await;
    let a_sid = a_study["id"].as_str().unwrap();

    let gets_before = fsm.get_count();
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{a_sid}/sources"),
        Some("owner-a"),
        Some(json!({
            "kind": "fsm_ref",
            "filename": "stolen.pdf",
            "mime_type": "application/pdf",
            "fsm_ref": b_fsm_ref,
            "size_bytes": 100
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(fsm.get_count(), gets_before);

    // Untrusted /studies/prepared without service key fails closed even for arbitrary fsm_ref.
    let (st, _) = call(
        &app,
        "POST",
        "/studies/prepared",
        Some("owner-a"),
        Some(json!({
            "title": "Fake Prep",
            "sources": [{
                "filename": "stolen.pdf",
                "mime_type": "application/pdf",
                "fsm_ref": b_fsm_ref,
                "size_bytes": 100
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(fsm.get_count(), gets_before);

    // Even with service key, referencing Owner B's owned blob for Owner A fails closed!
    let (st, _) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("owner-a"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Cross-owner Prep",
            "sources": [{
                "filename": "stolen.pdf",
                "mime_type": "application/pdf",
                "fsm_ref": b_fsm_ref,
                "size_bytes": 100
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(fsm.get_count(), gets_before);

    // Multipart duplicate file part, authority field, and oversized metadata fail without FSM writes or quota leaks.
    let puts_before = fsm.put_count();
    let dup_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhi\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"b.txt\"\r\nContent-Type: text/plain\r\n\r\nhi2\r\n--{boundary}--\r\n"
    );
    let (st, _, _) = call_raw(
        &app,
        "POST",
        &format!("/studies/{a_sid}/sources"),
        Some("owner-a"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        dup_body.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let auth_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"owner_id\"\r\n\r\nowner-b\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhi\r\n--{boundary}--\r\n"
    );
    let (st, _, _) = call_raw(
        &app,
        "POST",
        &format!("/studies/{a_sid}/sources"),
        Some("owner-a"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        auth_body.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let big_name = "x".repeat(600);
    let meta_body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"filename\"\r\n\r\n{big_name}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhi\r\n--{boundary}--\r\n"
    );
    let (st, _, _) = call_raw(
        &app,
        "POST",
        &format!("/studies/{a_sid}/sources"),
        Some("owner-a"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        meta_body.into_bytes(),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Oversized multipart body (> max_file_bytes + 64 KiB) fails with 413.
    let too_big = vec![b'a'; 70_000];
    let (st, _, _) = call_raw(
        &app,
        "POST",
        &format!("/studies/{a_sid}/sources"),
        Some("owner-a"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        multipart_body(boundary, "big.txt", "text/plain", &too_big),
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(fsm.put_count(), puts_before);

    let (_, detail_a) = call(
        &app,
        "GET",
        &format!("/studies/{a_sid}"),
        Some("owner-a"),
        None,
    )
    .await;
    assert_eq!(detail_a["quota"]["used_bytes"], 0);
    assert_eq!(detail_a["quota"]["reserved_bytes"], 0);

    // Encrypted/compressed PDF returns null page_count honestly instead of guessing.
    let enc_pdf = b"%PDF-1.4\n1 0 obj<</Type /Catalog /Pages 2 0 R>>endobj\n2 0 obj<</Type /Pages /Count 5>>endobj\n3 0 obj<</Encrypt 4 0 R>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF";
    let (st, _, raw_enc) = call_raw(
        &app,
        "POST",
        &format!("/studies/{a_sid}/sources"),
        Some("owner-a"),
        Some(&format!("multipart/form-data; boundary={boundary}")),
        None,
        multipart_body(boundary, "enc.pdf", "application/pdf", enc_pdf),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let enc_src: Value = serde_json::from_slice(&raw_enc).unwrap();
    let enc_id = enc_src["id"].as_str().unwrap();
    let (st, enc_prev) = call(
        &app,
        "GET",
        &format!("/studies/{a_sid}/sources/{enc_id}/preview"),
        Some("owner-a"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(enc_prev["page_count"].is_null());

    // Historical/raw unproven fsm_ref row in a non-prepared study fails closed with zero FSM reads.
    let raw_src_id = "legacy-raw-src";
    let raw_fsm = "legacy/unproven/blob.pdf";
    certifications_api::dal::fsm::FsmClient::put_bytes(&*fsm, raw_fsm, b"%PDF-1.4\n%%EOF")
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO sources(id, owner_id, study_id, filename, mime_type, size_bytes, sha256, fsm_ref, source_kind, status, selection_kind, selection_spec, is_restricted, external_ref, created_at, updated_at)
         VALUES($1, 'owner-a', $2, 'legacy.pdf', 'application/pdf', 15, '', $3, 'fsm_ref', 'ready', 'all', '', 0, '', 1, 1)",
    )
    .bind(raw_src_id)
    .bind(a_sid)
    .bind(raw_fsm)
    .execute(&store.db)
    .await
    .unwrap();
    let gets_before_legacy = fsm.get_count();
    let (st, _) = call(
        &app,
        "GET",
        &format!("/studies/{a_sid}/sources/{raw_src_id}/content"),
        Some("owner-a"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(fsm.get_count(), gets_before_legacy);

    // Cross-reference /ObjStm PDF stays unknown (null page_count).
    let objstm_pdf = b"%PDF-1.5\n1 0 obj<</Type /Catalog /Pages 2 0 R>>endobj\n2 0 obj<</Type /Pages /Count 7>>endobj\n3 0 obj<</Type /ObjStm /N 1 /First 5>>stream\nabc\nendstream endobj\ntrailer<</Root 1 0 R>>\n%%EOF";
    assert!(certifications_api::domain::studies::extract_pdf_page_count(objstm_pdf).is_none());
}

#[tokio::test]
async fn legacy_annotations_prepared_row_with_unknown_provenance_fails_closed_with_zero_fsm_reads()
{
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();
    let mut settings = test_settings();
    settings.certifications_service_key = "ann-svc-key".into();
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    // Historical study with source_origin = 'annotations' and a raw fsm_ref row whose
    // source_provenance defaulted to 'unknown' (migration 010) MUST fail closed with zero FSM reads.
    let legacy_sid = "legacy-prep-study";
    let legacy_src = "legacy-prep-src";
    let legacy_fsm = "annotations/legacy/raw.pdf";
    certifications_api::dal::fsm::FsmClient::put_bytes(&*fsm, legacy_fsm, b"%PDF-1.4\n%%EOF")
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO studies(id, owner_id, title, description, source_origin, status, quiz_id, expires_at, created_at, updated_at)
         VALUES($1, 'owner-a', 'Legacy Prep', '', 'annotations', 'draft', '', 9999999999, 1, 1)",
    )
    .bind(legacy_sid)
    .execute(&store.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sources(id, owner_id, study_id, filename, mime_type, size_bytes, sha256, fsm_ref, source_kind, status, selection_kind, selection_spec, is_restricted, external_ref, created_at, updated_at)
         VALUES($1, 'owner-a', $2, 'legacy.pdf', 'application/pdf', 15, '', $3, 'fsm_ref', 'ready', 'all', '', 0, '', 1, 1)",
    )
    .bind(legacy_src)
    .bind(legacy_sid)
    .bind(legacy_fsm)
    .execute(&store.db)
    .await
    .unwrap();

    let gets_before = fsm.get_count();
    let (st, _) = call(
        &app,
        "GET",
        &format!("/studies/{legacy_sid}/sources/{legacy_src}/content"),
        Some("owner-a"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(fsm.get_count(), gets_before);

    // Verified service-key prepared study (source_provenance = 'prepared_service') still reads.
    let (st, prep) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("owner-a"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Verified Prep",
            "sources": [{
                "filename": "good.pdf",
                "mime_type": "application/pdf",
                "fsm_ref": legacy_fsm,
                "size_bytes": 15
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let new_sid = prep["study"]["id"].as_str().unwrap();
    let new_src = prep["sources"][0]["id"].as_str().unwrap();
    let (st_ok, _, body) = call_raw(
        &app,
        "GET",
        &format!("/studies/{new_sid}/sources/{new_src}/content"),
        Some("owner-a"),
        None,
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(body, b"%PDF-1.4\n%%EOF");
}

#[tokio::test]
async fn streamed_analysis_reports_nullable_measurements_and_stops_reading_when_dropped() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    let fixtures: [(&str, &str, &str, &[u8]); 4] = [
        (
            "src-text",
            "private-name.txt",
            "text/plain",
            b"Secret lesson text",
        ),
        (
            "src-pdf",
            "private-name.pdf",
            "application/pdf",
            b"not a parseable PDF",
        ),
        (
            "src-wav",
            "private-name.wav",
            "audio/wav",
            b"not a parseable WAV",
        ),
        (
            "src-second",
            "second.txt",
            "text/plain",
            b"Second source must not be read after disconnect",
        ),
    ];
    sqlx::query(
        "INSERT INTO studies(id, owner_id, title, description, source_origin, status, quiz_id, expires_at, created_at, updated_at)
         VALUES('analysis-stream-study', 'owner-a', 'Analysis', '', 'direct', 'active', '', NULL, 1, 1)",
    )
    .execute(&store.db)
    .await
    .unwrap();
    for (id, filename, mime, bytes) in fixtures {
        let fsm_ref = format!("certifications/owner-a/{id}");
        fsm.seed(&fsm_ref, bytes);
        sqlx::query(
            "INSERT INTO sources(id, owner_id, study_id, filename, mime_type, size_bytes, sha256, fsm_ref, source_kind, status, selection_kind, selection_spec, is_restricted, external_ref, source_provenance, created_at, updated_at)
             VALUES($1, 'owner-a', 'analysis-stream-study', $2, $3, $4, $5, $6, 'upload', 'ready', 'all', '', 0, '', 'upload', 1, 1)",
        )
        .bind(id)
        .bind(filename)
        .bind(mime)
        .bind(bytes.len() as i64)
        .bind(sha256_hex(bytes))
        .bind(fsm_ref)
        .execute(&store.db)
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE sources SET selection_kind = 'passages', selection_spec = 'p1:0-6' WHERE id = 'src-text'",
    )
    .execute(&store.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sources(id, owner_id, study_id, filename, mime_type, size_bytes, sha256, fsm_ref, source_kind, status, selection_kind, selection_spec, is_restricted, external_ref, source_provenance, report_calculation_id, report_calculation_version, report_row_count, report_lineage_sha256, created_at, updated_at)
         VALUES('src-report', 'owner-a', 'analysis-stream-study', 'private-report-name', 'text/plain', 12, 'private-digest', '', 'report', 'ready', 'all', '', 0, 'private-project/private-report/private-dataset', 'unknown', 'calc', 1, 1, 'private-lineage', 2, 2)",
    )
    .execute(&store.db)
    .await
    .unwrap();
    store.fsm = fsm.clone();
    let reports = Arc::new(DeniedAnalysisReports::default());
    store.reports = reports.clone();
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/studies/analysis-stream-study/analysis/stream")
                .header("x-uuid", "other-owner")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(fsm.get_count(), 0, "owner denial must precede source reads");

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/studies/analysis-stream-study/analysis/stream")
                .header("x-uuid", "owner-a")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let payload = String::from_utf8(body.to_vec()).unwrap();
    assert!(payload.contains("event: stage"));
    assert!(payload.contains("event: source_inspected"));
    assert!(payload.contains("event: complete"));
    assert!(payload.contains("\"inspected_sources\":4"));
    assert!(payload.contains("\"text_char_count\":6"));
    assert!(payload.contains("\"page_count\":null"));
    assert!(payload.contains("\"duration_seconds\":null"));
    assert!(payload.contains("\"code\":\"source_access_denied\""));
    assert_eq!(reports.access_checks.load(Ordering::SeqCst), 1);
    assert_eq!(reports.dataset_fetches.load(Ordering::SeqCst), 0);
    assert!(!payload.contains("private-name"));
    assert!(!payload.contains("private-report-name"));
    assert!(!payload.contains("private-project/private-report/private-dataset"));
    assert!(!payload.contains("Secret lesson text"));

    let before_cancel = fsm.get_count();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/studies/analysis-stream-study/analysis/stream")
                .header("x-uuid", "owner-a")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut chunks = response.into_body().into_data_stream();
    let mut received = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !received.contains("event: source_inspected") {
            let chunk = chunks
                .next()
                .await
                .expect("stream ended before first source")
                .unwrap();
            received.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    })
    .await
    .expect("first source event should be bounded");
    drop(chunks);
    assert_eq!(
        fsm.get_count(),
        before_cancel + 1,
        "disconnect must prevent reading the next source"
    );

    // The synchronous analysis summary route remains available and unchanged.
    let (status, summary) = call(
        &app,
        "POST",
        "/studies/analysis-stream-study/analysis",
        Some("owner-a"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["total_sources"], 5);
    assert_eq!(summary["ready_sources"], 5);

    let caller = certifications_api::domain::auth::CallerIdentity {
        user_id: "owner-a".into(),
        access_level: 0,
        display_name: None,
    };
    let prepared = certifications_api::domain::studies::prepare_analysis_inspection(
        &store,
        &caller,
        "analysis-stream-study",
    )
    .await
    .unwrap();
    let stale_source = prepared
        .sources
        .iter()
        .find(|source| source.id == "src-second")
        .unwrap();
    sqlx::query("UPDATE sources SET sha256 = 'changed-after-preflight' WHERE id = 'src-second'")
        .execute(&store.db)
        .await
        .unwrap();
    let gets_before_stale = fsm.get_count();
    let stale_event = certifications_api::domain::studies::inspect_analysis_source(
        &store,
        &caller,
        "analysis-stream-study",
        stale_source,
    )
    .await;
    assert_eq!(stale_event.event, "error");
    assert_eq!(stale_event.data["code"], "source_integrity_failed");
    assert_eq!(
        fsm.get_count(),
        gets_before_stale,
        "stale source metadata must be rechecked before reading bytes"
    );

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/studies/analysis-stream-study/analysis/stream")
                .header("x-uuid", "owner-a")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut chunks = response.into_body().into_data_stream();
    let first = chunks.next().await.unwrap().unwrap();
    assert!(
        std::str::from_utf8(&first)
            .unwrap()
            .contains("event: stage")
    );
    let reads_before_expiry = fsm.get_count();
    sqlx::query(
        "UPDATE studies SET status = 'draft', expires_at = $1 WHERE id = 'analysis-stream-study'",
    )
    .bind(chrono::Utc::now().timestamp() - 1)
    .execute(&store.db)
    .await
    .unwrap();
    let mut expired_payload = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while let Some(chunk) = chunks.next().await {
            expired_payload.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        }
    })
    .await
    .unwrap();
    assert!(
        !expired_payload.contains("event: source_inspected"),
        "a draft that expired after stream preflight must not be inspected"
    );
    assert_eq!(
        fsm.get_count(),
        reads_before_expiry,
        "draft expiry must be checked again before source access"
    );
}

#[derive(Default)]
struct DeniedAnalysisReports {
    access_checks: AtomicUsize,
    dataset_fetches: AtomicUsize,
}

impl ReportsClient for DeniedAnalysisReports {
    fn list_readable_reports<'a>(
        &'a self,
        _user_id: &'a str,
        _project: Option<&'a str>,
    ) -> BoxFuture<'a, certifications_api::core::Result<Vec<ReportPickerItem>>> {
        Box::pin(async { Err(certifications_api::core::Error::unavailable()) })
    }

    fn check_report_access<'a>(
        &'a self,
        _user_id: &'a str,
        _project: &'a str,
        _report: &'a str,
    ) -> BoxFuture<'a, certifications_api::core::Result<ReportPickerItem>> {
        Box::pin(async move {
            self.access_checks.fetch_add(1, Ordering::SeqCst);
            Err(certifications_api::core::Error::forbidden(
                "private fixture detail",
            ))
        })
    }

    fn list_readable_datasets<'a>(
        &'a self,
        _user_id: &'a str,
        _project: &'a str,
        _report: &'a str,
    ) -> BoxFuture<'a, certifications_api::core::Result<Vec<ReadableReportDataset>>> {
        Box::pin(async { Err(certifications_api::core::Error::unavailable()) })
    }

    fn fetch_report_dataset<'a>(
        &'a self,
        _user_id: &'a str,
        _project: &'a str,
        _report: &'a str,
        _dataset: &'a str,
    ) -> BoxFuture<'a, certifications_api::core::Result<ReportDatasetMaterial>> {
        Box::pin(async move {
            self.dataset_fetches.fetch_add(1, Ordering::SeqCst);
            Err(certifications_api::core::Error::unavailable())
        })
    }

    fn render_question_visual<'a>(
        &'a self,
        _user_id: &'a str,
        _prompt: &'a str,
        _visual_spec: &'a Value,
    ) -> BoxFuture<'a, certifications_api::core::Result<RenderedVisual>> {
        Box::pin(async { Err(certifications_api::core::Error::unavailable()) })
    }
}

#[test]
fn selection_grammar_validates_pages_passages_and_ms_intervals() {
    use certifications_api::domain::studies::canonicalize_selection;

    // Pages
    assert_eq!(
        canonicalize_selection("pages", "1-3, 5", Some("application/pdf"), Some(10), None).unwrap(),
        "1-3,5"
    );
    assert!(canonicalize_selection("pages", "0-2", Some("application/pdf"), None, None).is_err());
    assert!(canonicalize_selection("pages", "3,1", Some("application/pdf"), None, None).is_err());
    assert!(
        canonicalize_selection("pages", "1-5", Some("application/pdf"), Some(4), None).is_err()
    );
    assert!(canonicalize_selection("pages", "1-2", Some("audio/wav"), None, None).is_err());

    // Passages
    assert_eq!(
        canonicalize_selection(
            "passages",
            "p1:0-25, p1:25-40",
            Some("text/plain"),
            None,
            None
        )
        .unwrap(),
        "p1:0-25,p1:25-40"
    );
    assert!(canonicalize_selection("passages", "0-25", Some("text/plain"), None, None).is_err());
    assert!(
        canonicalize_selection("passages", "p1:10-10", Some("text/plain"), None, None).is_err()
    );

    // Audio intervals (ms:start-end, adjacent normalized, overlaps/floats/exponents/bounds rejected)
    assert_eq!(
        canonicalize_selection(
            "intervals",
            "ms:0-12500,30000-45000",
            Some("audio/wav"),
            None,
            Some(60_000)
        )
        .unwrap(),
        "ms:0-12500,30000-45000"
    );
    assert_eq!(
        canonicalize_selection(
            "intervals",
            "ms:0-1000,1000-2000",
            Some("audio/wav"),
            None,
            Some(5000)
        )
        .unwrap(),
        "ms:0-2000"
    );
    assert!(canonicalize_selection("intervals", "0-1000", Some("audio/wav"), None, None).is_err());
    assert!(
        canonicalize_selection("intervals", "ms:1e2-500", Some("audio/wav"), None, None).is_err()
    );
    assert!(
        canonicalize_selection(
            "intervals",
            "ms:0-5000,4000-6000",
            Some("audio/wav"),
            None,
            None
        )
        .is_err()
    );
    assert!(
        canonicalize_selection(
            "intervals",
            "ms:0-5000",
            Some("audio/wav"),
            None,
            Some(4000)
        )
        .is_err()
    );
    assert!(
        canonicalize_selection(
            "intervals",
            "ms:0-5000",
            Some("application/pdf"),
            None,
            None
        )
        .is_err()
    );

    // Cross-service Cortex#136 alignment:
    // 1. Canonical noncontiguous multi-audio fixture (`ms:0-100,200-300`)
    assert_eq!(
        canonicalize_selection(
            "intervals",
            "ms:0-100, 200-300",
            Some("audio/wav; rate=16000"),
            None,
            None
        )
        .unwrap(),
        "ms:0-100,200-300"
    );
    assert!(
        canonicalize_selection(
            "intervals",
            "ms:0-100,ms:200-300",
            Some("audio/wav"),
            None,
            None
        )
        .is_err()
    );
    // 2. PDF total selected pages <= 100 (single & multi-range boundary + overflow) and MIME parameter normalization
    assert_eq!(
        canonicalize_selection(
            "pages",
            "1-50,51-100",
            Some("application/pdf; charset=binary"),
            None,
            None
        )
        .unwrap(),
        "1-50,51-100"
    );
    assert!(canonicalize_selection("pages", "1-101", Some("application/pdf"), None, None).is_err());
    assert!(
        canonicalize_selection("pages", "1-50,51-101", Some("application/pdf"), None, None)
            .is_err()
    );
    assert!(
        canonicalize_selection("pages", "1-5,5-10", Some("application/pdf"), None, None).is_err()
    );
    // 3. Passages requires text/* (with optional MIME params); DOCX allows `all` only, not `passages`
    assert_eq!(
        canonicalize_selection(
            "passages",
            "p1:0-10,p1:10-20",
            Some("text/plain; charset=utf-8"),
            None,
            None
        )
        .unwrap(),
        "p1:0-10,p1:10-20"
    );
    assert!(
        canonicalize_selection(
            "passages",
            "p1:0-10,p1:5-15",
            Some("text/plain"),
            None,
            None
        )
        .is_err()
    );
    assert!(
        canonicalize_selection(
            "passages",
            "p1:0-10",
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            None,
            None
        )
        .is_err()
    );
    assert_eq!(
        canonicalize_selection(
            "all",
            "",
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            None,
            None
        )
        .unwrap(),
        ""
    );
}

#[tokio::test]
async fn prepared_study_preserves_external_ref_and_rejects_oversized() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    fsm.seed(
        "annotations/u1/file-ext",
        b"sample content for external ref test",
    );
    store.fsm = fsm.clone() as Arc<dyn certifications_api::dal::fsm::FsmClient>;

    let mut settings = test_settings();
    settings.certifications_service_key = "ann-svc-key".into();
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    // Valid external_ref round-trips
    let canonical_ref =
        "annotations:note:018f9210e7b47000832049e29a990001:typed:018f9210e7b47000832049e29a990002";
    let (st, prepared) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Origin Provenance Study",
            "sources": [{
                "filename": "note-typed.txt",
                "mime_type": "text/plain",
                "size_bytes": 38,
                "fsm_ref": "annotations/u1/file-ext",
                "external_ref": canonical_ref
            }]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(prepared["sources"][0]["external_ref"], canonical_ref);

    let sid = prepared["study"]["id"].as_str().unwrap();
    let (st, fetched) = call(&app, "GET", &format!("/studies/{sid}"), Some("u1"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(fetched["sources"][0]["external_ref"], canonical_ref);

    // Oversized external_ref (> 255 chars) is rejected with 422
    let oversized_ref = "a".repeat(256);
    let (st_err, body) = call_with_service_key(
        &app,
        "POST",
        "/studies/prepared",
        Some("u1"),
        Some("ann-svc-key"),
        Some(json!({
            "title": "Oversized Study",
            "sources": [{
                "filename": "note-typed.txt",
                "mime_type": "text/plain",
                "size_bytes": 38,
                "fsm_ref": "annotations/u1/file-ext",
                "external_ref": oversized_ref
            }]
        })),
    )
    .await;
    assert_eq!(st_err, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(body["error"].as_str().unwrap().contains("invalid_source"));
}

#[tokio::test]
async fn studies_status_filter_matches_quiz_lifecycle_and_returns_batched_card_stats() {
    let mut store = Store::fixture().await;
    store.fsm = MemoryFsm::new();

    // 1. Pre-generation study draft (s.status = 'draft', no quiz yet) with 1 ready + 1 deleted source.
    // 2. Study with a Draft quiz (s.status = 'active', q.lifecycle_status = 'draft') with 2 ready sources,
    //    2 AI questions + 1 creator question, 0 attempts.
    // 3. Study with a Finalized Active quiz (s.status = 'active', q.lifecycle_status = 'active') with
    //    1 ready source, 1 AI question + 2 creator questions, 2 caller attempts + 1 other-user attempt.
    let ts = certifications_api::core::now();
    sqlx::query(
        "INSERT INTO schema_versions(schema_name, version, status, description, created_at, published_at)
         VALUES('question-v2', 2, 'published', 'test', 1, 1)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO studies(id, owner_id, title, description, source_origin, status, quiz_id, expires_at, created_at, updated_at)
         VALUES
           ('st-pre-draft', 'u-stats', 'Pre-gen draft', '', 'direct', 'draft', '', $1, 100, 100),
           ('st-quiz-draft', 'u-stats', 'Quiz draft study', '', 'direct', 'active', 'qz-draft', NULL, 200, 200),
           ('st-quiz-active', 'u-stats', 'Finalized active study', '', 'direct', 'active', 'qz-active', NULL, 300, 300)",
    )
    .bind(ts + 3600)
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO sources(id, owner_id, study_id, filename, mime_type, size_bytes, status, created_at, updated_at)
         VALUES
           ('src-pre-1', 'u-stats', 'st-pre-draft', 'a.txt', 'text/plain', 10, 'ready', 1, 1),
           ('src-pre-del', 'u-stats', 'st-pre-draft', 'b.txt', 'text/plain', 10, 'deleted', 1, 1),
           ('src-qd-1', 'u-stats', 'st-quiz-draft', 'c.csv', 'text/csv', 20, 'ready', 1, 1),
           ('src-qd-2', 'u-stats', 'st-quiz-draft', 'd.md', 'text/markdown', 30, 'ready', 1, 1),
           ('src-qd-fail', 'u-stats', 'st-quiz-draft', 'e.txt', 'text/plain', 10, 'failed', 1, 1),
           ('src-qa-1', 'u-stats', 'st-quiz-active', 'f.pdf', 'application/pdf', 40, 'ready', 1, 1)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO quizzes(id, owner_id, study_id, visibility, origin, lifecycle_status, active_version_id, created_at, updated_at)
         VALUES
           ('qz-draft', 'u-stats', 'st-quiz-draft', 'private', 'generated_with_cortex', 'draft', 'qv-draft-1', 200, 200),
           ('qz-active', 'u-stats', 'st-quiz-active', 'public', 'generated_with_cortex', 'active', 'qv-active-1', 300, 300)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO quiz_versions(id, quiz_id, version_num, title, created_at)
         VALUES
           ('qv-draft-1', 'qz-draft', 1, 'Draft Quiz v1', 200),
           ('qv-active-1', 'qz-active', 1, 'Active Quiz v1', 300)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO questions(id, owner_id, origin, created_at)
         VALUES
           ('q-ai-1', 'u-stats', 'generated_with_cortex', 1),
           ('q-ai-2', 'u-stats', 'generated_with_cortex', 2),
           ('q-cr-1', 'u-stats', 'supplied_by_creator', 3),
           ('q-ai-3', 'u-stats', 'generated_with_cortex', 4),
           ('q-cr-2', 'u-stats', 'supplied_by_creator', 5),
           ('q-cr-3', 'u-stats', 'supplied_by_creator', 6)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO question_versions(id, question_id, version_num, language, schema_name, schema_version, couch_doc_id, created_at)
         VALUES
           ('qver-1', 'q-ai-1', 1, 'en', 'question-v2', 2, 'doc-1', 1),
           ('qver-2', 'q-ai-2', 1, 'en', 'question-v2', 2, 'doc-2', 2),
           ('qver-3', 'q-cr-1', 1, 'en', 'question-v2', 2, 'doc-3', 3),
           ('qver-4', 'q-ai-3', 1, 'en', 'question-v2', 2, 'doc-4', 4),
           ('qver-5', 'q-cr-2', 1, 'en', 'question-v2', 2, 'doc-5', 5),
           ('qver-6', 'q-cr-3', 1, 'en', 'question-v2', 2, 'doc-6', 6)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO quiz_version_questions(quiz_version_id, position, question_version_id, source_scope)
         VALUES
           ('qv-draft-1', 0, 'qver-1', 'generated_from_current_selected_sources'),
           ('qv-draft-1', 1, 'qver-2', 'generated_from_current_selected_sources'),
           ('qv-draft-1', 2, 'qver-3', 'unclassified'),
           ('qv-active-1', 0, 'qver-4', 'generated_from_current_selected_sources'),
           ('qv-active-1', 1, 'qver-5', 'unclassified'),
           ('qv-active-1', 2, 'qver-6', 'reused_public_question_version')",
    )
    .execute(&store.db)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO attempts(id, owner_id, quiz_id, quiz_version_id, status, score_correct, score_total, started_at)
         VALUES
           ('att-1', 'u-stats', 'qz-active', 'qv-active-1', 'completed', 2, 3, 310),
           ('att-2', 'u-stats', 'qz-active', 'qv-active-1', 'in_progress', 0, 3, 320),
           ('att-other', 'other-user', 'qz-active', 'qv-active-1', 'completed', 3, 3, 330)",
    )
    .execute(&store.db)
    .await
    .unwrap();

    let app = presentation::router(App {
        store,
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    // ?status=draft returns BOTH pre-gen study draft AND active study whose quiz is in draft.
    let (st, drafts) = call(&app, "GET", "/studies?status=draft", Some("u-stats"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(drafts["total"], 2);
    let draft_items = drafts["items"].as_array().unwrap();
    assert_eq!(draft_items.len(), 2);
    assert_eq!(draft_items[0]["id"], "st-quiz-draft");
    assert_eq!(draft_items[0]["source_count"], 2);
    assert_eq!(draft_items[0]["question_count"], 3);
    assert_eq!(draft_items[0]["ai_question_count"], 2);
    assert_eq!(draft_items[0]["creator_question_count"], 1);
    assert_eq!(draft_items[0]["attempt_count"], 0);
    assert_eq!(draft_items[1]["id"], "st-pre-draft");
    assert_eq!(draft_items[1]["source_count"], 1);
    assert_eq!(draft_items[1]["question_count"], 0);
    assert_eq!(draft_items[1]["ai_question_count"], 0);
    assert_eq!(draft_items[1]["creator_question_count"], 0);
    assert_eq!(draft_items[1]["attempt_count"], 0);

    // ?status=active returns ONLY the study with a finalized active quiz.
    let (st, actives) = call(&app, "GET", "/studies?status=active", Some("u-stats"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(actives["total"], 1);
    let active_items = actives["items"].as_array().unwrap();
    assert_eq!(active_items.len(), 1);
    assert_eq!(active_items[0]["id"], "st-quiz-active");
    assert_eq!(active_items[0]["source_count"], 1);
    assert_eq!(active_items[0]["question_count"], 3);
    assert_eq!(active_items[0]["ai_question_count"], 1);
    assert_eq!(active_items[0]["creator_question_count"], 2);
    assert_eq!(active_items[0]["attempt_count"], 2);

    // GET /studies/{id} also populates all 5 stats cleanly.
    let (st, detail) = call(&app, "GET", "/studies/st-quiz-active", Some("u-stats"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["study"]["source_count"], 1);
    assert_eq!(detail["study"]["question_count"], 3);
    assert_eq!(detail["study"]["ai_question_count"], 1);
    assert_eq!(detail["study"]["creator_question_count"], 2);
    assert_eq!(detail["study"]["attempt_count"], 2);
}
