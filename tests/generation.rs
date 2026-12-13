use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode},
    routing::put,
};
use certifications_api::{
    core::{Result as CoreResult, Settings},
    dal::{
        Store,
        cortex::{
            BoxFuture, CortexClient, GeneratedAlternative, GeneratedQuestion, GenerationRequest,
            GenerationResult,
        },
        fsm::MemoryFsm,
        reports::{
            BoxFuture as ReportsFuture, ReadableReportDataset, ReportDatasetMaterial,
            ReportInputRef, ReportLineage, ReportPickerItem, ReportWatermark, ReportsClient,
        },
        schemas::{self, DraftSchema, SchemaField},
    },
    domain::{
        App,
        auth::CallerIdentity,
        generations::{self, QUESTION_SCHEMA_NAME, QUESTION_SCHEMA_VERSION},
        quotas::QuotaCache,
    },
    presentation,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::{Row, any::AnyPoolOptions};
use std::collections::HashSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{Barrier, Notify};
use tower::ServiceExt;

#[path = "common/postgres_migrations.rs"]
mod postgres_migrations;

struct CortexGate {
    entered: Notify,
    release: Notify,
}

struct ReportFetchGate {
    entered: Notify,
    release: Notify,
    resumed: Notify,
}

struct MockReportSource {
    visual_context: Mutex<Option<certifications_api::dal::reports::ReportVisualContext>>,
    restricted: AtomicBool,
    accessible: AtomicBool,
    bytes: Mutex<Vec<u8>>,
    fetch_gate: Mutex<Option<Arc<ReportFetchGate>>>,
}

impl ReportsClient for MockReportSource {
    fn list_readable_reports<'a>(
        &'a self,
        _user_id: &'a str,
        _project: Option<&'a str>,
    ) -> ReportsFuture<'a, CoreResult<Vec<ReportPickerItem>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn check_report_access<'a>(
        &'a self,
        _user_id: &'a str,
        project: &'a str,
        report: &'a str,
    ) -> ReportsFuture<'a, CoreResult<ReportPickerItem>> {
        Box::pin(async move {
            if self.accessible.load(Ordering::SeqCst) && project == "proj" && report == "rep" {
                Ok(ReportPickerItem {
                    project: project.into(),
                    report: report.into(),
                    title: "Report".into(),
                    is_restricted: self.restricted.load(Ordering::SeqCst),
                })
            } else {
                Err(certifications_api::core::Error::forbidden(
                    "report_access_denied: Caller lacks read permission for this report",
                ))
            }
        })
    }
    fn list_readable_datasets<'a>(
        &'a self,
        _user_id: &'a str,
        _project: &'a str,
        _report: &'a str,
    ) -> ReportsFuture<'a, CoreResult<Vec<ReadableReportDataset>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn fetch_report_dataset<'a>(
        &'a self,
        _user_id: &'a str,
        project: &'a str,
        report: &'a str,
        dataset: &'a str,
    ) -> ReportsFuture<'a, CoreResult<ReportDatasetMaterial>> {
        Box::pin(async move {
            let fetch_gate = self.fetch_gate.lock().unwrap().take();
            if let Some(fetch_gate) = fetch_gate {
                fetch_gate.entered.notify_one();
                fetch_gate.release.notified().await;
                fetch_gate.resumed.notify_one();
            }
            if self.accessible.load(Ordering::SeqCst)
                && project == "proj"
                && report == "rep"
                && dataset == "data"
            {
                let bytes = self.bytes.lock().unwrap().clone();
                let row_count = serde_json::from_slice::<Vec<Value>>(&bytes).unwrap().len() as i64;
                let mut material = ReportDatasetMaterial {
                    visual_context: self.visual_context.lock().unwrap().clone(),
                    bytes,
                    is_restricted: self.restricted.load(Ordering::SeqCst),
                    row_count,
                    lineage_sha256: "a".repeat(64),
                    lineage: ReportLineage {
                        calculation_id: "calc1".into(),
                        calculation_version: 1,
                        inputs: vec![ReportInputRef {
                            schema: "records".into(),
                            version: 2,
                        }],
                        source_watermark: [(
                            "records".into(),
                            ReportWatermark {
                                records: 1,
                                last_received_at: Some("2026-11-24T00:00:00Z".into()),
                            },
                        )]
                        .into(),
                        filters: json!({}),
                        calculated_at: "2026-11-24T00:00:00Z".into(),
                    },
                };
                if let Some(context) = &material.visual_context {
                    material.lineage_sha256 =
                        ReportDatasetMaterial::context_digest(&material.lineage, context)?;
                }
                Ok(material)
            } else {
                Err(certifications_api::core::Error::forbidden(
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
    ) -> ReportsFuture<'a, CoreResult<certifications_api::dal::reports::RenderedVisual>> {
        Box::pin(async { Err(certifications_api::core::Error::unavailable()) })
    }
}

#[derive(Clone, Default)]
struct CouchGate {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    completed: Arc<AtomicBool>,
    documents: Arc<Mutex<std::collections::HashMap<String, Value>>>,
}

async fn couch_put(
    State(gate): State<CouchGate>,
    Path((_database, doc_id)): Path<(String, String)>,
    Json(mut body): Json<Value>,
) -> StatusCode {
    gate.entered.notify_one();
    gate.release.notified().await;
    body["_rev"] = json!("test-revision");
    gate.documents.lock().unwrap().insert(doc_id, body);
    gate.completed.store(true, Ordering::SeqCst);
    StatusCode::CREATED
}

async fn couch_get(
    State(gate): State<CouchGate>,
    Path((_database, doc_id)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    let body = gate.documents.lock().unwrap().get(&doc_id).cloned();
    match body {
        Some(body) => (StatusCode::OK, Json(body)),
        None => (StatusCode::NOT_FOUND, Json(Value::Null)),
    }
}

async fn couch_delete(
    State(gate): State<CouchGate>,
    Path((_database, doc_id)): Path<(String, String)>,
) -> StatusCode {
    gate.documents.lock().unwrap().remove(&doc_id);
    StatusCode::OK
}

async fn immutable_conflict_put() -> StatusCode {
    StatusCode::CONFLICT
}

async fn immutable_conflict_get(
    State(document): State<Value>,
    Path((_database, doc_id)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    let mut document = document;
    if doc_id == "extra-metadata" {
        document["_id"] = json!(doc_id);
        document["_extra"] = json!(true);
    }
    (StatusCode::OK, Json(document))
}

#[tokio::test]
async fn remote_immutable_put_accepts_couch_metadata_but_rejects_changed_content() {
    let document = json!({"_id":"stable-question","_rev":"2-abc","prompt":"same"});
    let couch = Router::new()
        .route(
            "/{database}/{doc_id}",
            put(immutable_conflict_put).get(immutable_conflict_get),
        )
        .with_state(document);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, couch).await.unwrap() });
    let mut settings = test_settings();
    settings.couch_url = format!("http://{address}");
    let docs =
        certifications_api::dal::documents::Documents::remote(&settings, reqwest::Client::new());
    assert!(
        docs.put_immutable("stable-question", &json!({"prompt":"same"}))
            .await
            .is_ok()
    );
    assert!(
        docs.put_immutable("stable-question", &json!({"prompt":"changed"}))
            .await
            .is_err()
    );
    assert!(
        docs.put_immutable("other-id", &json!({"prompt":"same"}))
            .await
            .is_err()
    );
    assert!(
        docs.put_immutable("extra-metadata", &json!({"prompt":"same"}))
            .await
            .is_err()
    );
    server.abort();
}

struct MockCortex {
    calls: AtomicUsize,
    emit_cjk_first: AtomicBool,
    emit_bad_citation: AtomicBool,
    source_text: Mutex<String>,
    source_file: Mutex<Option<certifications_api::dal::cortex::GenerationSource>>,
    prompt_suffix: Mutex<String>,
    gate: Mutex<Option<Arc<CortexGate>>>,
}

impl MockCortex {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            emit_cjk_first: AtomicBool::new(false),
            emit_bad_citation: AtomicBool::new(false),
            source_text: Mutex::new(String::new()),
            source_file: Mutex::new(None),
            prompt_suffix: Mutex::new(String::new()),
            gate: Mutex::new(None),
        })
    }
}

impl CortexClient for MockCortex {
    fn is_configured(&self) -> bool {
        true
    }
    fn generate_questions<'a>(
        &'a self,
        req: &'a GenerationRequest,
    ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            *self.source_text.lock().unwrap() = req
                .sources
                .first()
                .map(|source| String::from_utf8_lossy(&source.bytes).into_owned())
                .unwrap_or_default();
            *self.source_file.lock().unwrap() = req.sources.first().cloned();
            let src = if self.emit_bad_citation.load(Ordering::SeqCst) {
                "fabricated-source".to_string()
            } else {
                req.source_ids[0].clone()
            };
            let base_prompt = if self.emit_cjk_first.load(Ordering::SeqCst) {
                "อะไรคือ ATP 细胞".to_string()
            } else if req.language == "th" {
                "อะไรคือ ATP".to_string()
            } else {
                "What is ATP?".to_string()
            };
            let prompt = format!("{base_prompt}{}", self.prompt_suffix.lock().unwrap());
            Ok(GenerationResult {
                output_error: None,
                questions: vec![GeneratedQuestion {
                    visual_refs: Vec::new(),
                    visual_spec: None,
                    prompt,
                    alternatives: vec![
                        GeneratedAlternative {
                            id: "a".into(),
                            text: if req.language == "th" {
                                "พลังงาน".into()
                            } else {
                                "Energy currency".into()
                            },
                        },
                        GeneratedAlternative {
                            id: "b".into(),
                            text: if req.language == "th" {
                                "น้ำ".into()
                            } else {
                                "Water".into()
                            },
                        },
                    ],
                    correct_id: "a".into(),
                    explanation: if req.language == "th" {
                        "ใช้ในเซลล์".into()
                    } else {
                        "Used in cells".into()
                    },
                    source_id: src,
                    citation_ref: "p.1".into(),
                }],
                session_id: "temporary-session".into(),
                output_id: "temporary-output".into(),
                status: "done".into(),
            })
        })
    }
    fn correct_language<'a>(
        &'a self,
        _owner_id: &'a str,
        _language: &'a str,
        questions: &'a [GeneratedQuestion],
    ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
        Box::pin(async move {
            Ok(GenerationResult {
                output_error: None,
                session_id: "correction-session".into(),
                output_id: "correction-output".into(),
                status: "done".into(),
                questions: questions
                    .iter()
                    .map(|q| GeneratedQuestion {
                        visual_refs: q.visual_refs.clone(),
                        visual_spec: q.visual_spec.clone(),
                        prompt: q.prompt.replace("细胞", "").trim().to_string(),
                        alternatives: q.alternatives.clone(),
                        correct_id: q.correct_id.clone(),
                        explanation: q.explanation.clone(),
                        source_id: q.source_id.clone(),
                        citation_ref: q.citation_ref.clone(),
                    })
                    .collect(),
            })
        })
    }
    fn fetch_timing_averages<'a>(
        &'a self,
    ) -> BoxFuture<'a, CoreResult<Vec<certifications_api::dal::cortex::TimingAverage>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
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

async fn publish_question_schema(store: &Store) {
    if schemas::get_published(&store.db, QUESTION_SCHEMA_NAME, QUESTION_SCHEMA_VERSION)
        .await
        .is_ok()
    {
        return;
    }
    let draft = DraftSchema {
        schema_name: QUESTION_SCHEMA_NAME.into(),
        version: QUESTION_SCHEMA_VERSION,
        description: "Question v2".into(),
        fields: vec![
            SchemaField {
                field_path: "prompt".into(),
                field_type: "string".into(),
                is_required: true,
                description: "".into(),
            },
            SchemaField {
                field_path: "alternatives".into(),
                field_type: "array".into(),
                is_required: true,
                description: "".into(),
            },
            SchemaField {
                field_path: "correct_id".into(),
                field_type: "string".into(),
                is_required: true,
                description: "".into(),
            },
            SchemaField {
                field_path: "explanation".into(),
                field_type: "string".into(),
                is_required: true,
                description: "".into(),
            },
            SchemaField {
                field_path: "citation_ref".into(),
                field_type: "string".into(),
                is_required: true,
                description: "".into(),
            },
            SchemaField {
                field_path: "visual_ids".into(),
                field_type: "array".into(),
                is_required: true,
                description: "Canonical visual references".into(),
            },
        ],
    };
    schemas::save_draft(&store.db, &draft).await.unwrap();
    schemas::publish(&store.db, QUESTION_SCHEMA_NAME, QUESTION_SCHEMA_VERSION)
        .await
        .unwrap();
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

fn multipart_source(boundary: &str, filename: &str, mime: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

async fn call_multipart_source(
    app: &Router,
    uri: &str,
    user: &str,
    boundary: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post(uri)
                .header("x-uuid", user)
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(multipart_source(
                    boundary, filename, mime, bytes,
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn wait_for_job_status(app: &Router, job_id: &str, expected: &str) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            let (_, job) = call(
                app,
                "GET",
                &format!("/generations/{job_id}"),
                Some("u1"),
                None,
            )
            .await;
            if job["status"] == expected {
                return job;
            }
            if matches!(
                job["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            ) {
                panic!("job reached unexpected terminal status: {job}");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker did not reach the expected job status")
}

async fn queued_report_generation() -> (
    Store,
    Router,
    Arc<MockCortex>,
    Arc<MockReportSource>,
    String,
) {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    let reports = Arc::new(MockReportSource {
        visual_context: Mutex::new(None),
        restricted: AtomicBool::new(false),
        accessible: AtomicBool::new(true),
        bytes: Mutex::new(br#"[{"value":7}]"#.to_vec()),
        fetch_gate: Mutex::new(None),
    });
    store.cortex = cortex.clone();
    store.reports = reports.clone();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "Report study"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap().to_string();
    let (source_status, source) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/sources"),
        Some("u1"),
        Some(json!({
            "kind": "report",
            "filename": "Metrics",
            "external_ref": "proj/rep/data"
        })),
    )
    .await;
    assert_eq!(source_status, StatusCode::CREATED);
    assert_eq!(source["mime_type"], "text/plain");
    assert_eq!(source["fsm_ref"], "");
    assert_eq!(source["size_bytes"], 13);
    assert!(!source["sha256"].as_str().unwrap().is_empty());

    let (job_status, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language": "en", "count": 1, "idempotency_key": "reports-source"})),
    )
    .await;
    assert_eq!(job_status, StatusCode::CREATED);
    let job_id = job["id"].as_str().unwrap().to_string();
    (store, app, cortex, reports, job_id)
}

#[tokio::test]
async fn report_dataset_rows_are_frozen_and_used_without_fsm_reads() {
    let (store, app, cortex, _reports, job_id) = queued_report_generation().await;
    let frozen: (String, String, i64, String, String, String, i64, i64, String) = sqlx::query_as(
        "SELECT external_ref, source_kind, size_bytes, sha256, selection_kind,
                report_calculation_id, report_calculation_version, report_row_count, report_lineage_sha256
         FROM generation_job_sources WHERE job_id = $1",
    )
    .bind(&job_id)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(frozen.0, "proj/rep/data");
    assert_eq!(frozen.1, "report");
    assert_eq!(frozen.2, 13);
    assert!(!frozen.3.is_empty());
    assert_eq!(frozen.4, "all");
    assert_eq!(frozen.5, "calc1");
    assert_eq!(frozen.6, 1);
    assert_eq!(frozen.7, 1);
    assert_eq!(frozen.8, "a".repeat(64));

    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    let done = wait_for_job_status(&app, &job_id, "completed").await;
    assert_eq!(done["status"], "completed");
    assert_eq!(*cortex.source_text.lock().unwrap(), r#"[{"value":7}]"#);
    worker.abort();
}

#[tokio::test]
async fn report_snapshot_survives_stop_resume_and_runs_without_fsm_reads() {
    let (mut store, app, cortex, _reports, original_job_id) = queued_report_generation().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();
    let snapshot: (String, String, i64, String, String, String, i64, i64, String) = sqlx::query_as(
        "SELECT external_ref, source_kind, size_bytes, sha256, selection_kind,
                report_calculation_id, report_calculation_version, report_row_count, report_lineage_sha256
         FROM generation_job_sources WHERE job_id = $1",
    )
    .bind(&original_job_id)
    .fetch_one(&store.db)
    .await
    .unwrap();

    let (stop_status, stopped) = call(
        &app,
        "POST",
        &format!("/generations/{original_job_id}/stop"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(stop_status, StatusCode::OK);
    assert_eq!(stopped["status"], "cancelled");
    let (_, page) = call(&app, "GET", "/studies", Some("u1"), None).await;
    assert_eq!(page["items"][0]["latest_generation"]["id"], original_job_id);
    assert_eq!(page["items"][0]["latest_generation"]["queue_position"], 0);
    let (_, foreign) = call(&app, "GET", "/studies", Some("another-owner"), None).await;
    assert_eq!(foreign["items"], json!([]));

    let (resume_status, resumed) = call(
        &app,
        "POST",
        &format!("/generations/{original_job_id}/resume"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(resume_status, StatusCode::CREATED);
    let resumed_job_id = resumed["id"].as_str().unwrap();
    let resumed_snapshot: (String, String, i64, String, String, String, i64, i64, String) =
        sqlx::query_as(
            "SELECT external_ref, source_kind, size_bytes, sha256, selection_kind,
                    report_calculation_id, report_calculation_version, report_row_count, report_lineage_sha256
             FROM generation_job_sources WHERE job_id = $1",
        )
        .bind(resumed_job_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(resumed_snapshot, snapshot);

    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    let done = wait_for_job_status(&app, resumed_job_id, "completed").await;
    assert_eq!(done["status"], "completed");
    assert_eq!(*cortex.source_text.lock().unwrap(), r#"[{"value":7}]"#);
    assert_eq!(fsm.get_count(), 0);
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn report_dataset_access_is_rechecked_before_any_cortex_call() {
    let (store, app, cortex, reports, job_id) = queued_report_generation().await;
    reports.accessible.store(false, Ordering::SeqCst);

    let worker = tokio::spawn(generations::run_queue_worker(store));
    let failed = wait_for_job_status(&app, &job_id, "failed").await;
    assert_eq!(failed["error_code"], "source_unavailable");
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 0);
    worker.abort();
}

#[tokio::test]
async fn report_dataset_content_changes_fail_the_frozen_hash_check_before_cortex() {
    let (store, app, cortex, reports, job_id) = queued_report_generation().await;
    *reports.bytes.lock().unwrap() = br#"[{"value":8}]"#.to_vec();

    let worker = tokio::spawn(generations::run_queue_worker(store));
    let failed = wait_for_job_status(&app, &job_id, "failed").await;
    assert_eq!(failed["error_code"], "source_integrity_failed");
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 0);
    worker.abort();
}

#[tokio::test]
async fn pdf_selection_reaches_cortex_files_before_extraction() {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::new();
    store.fsm = fsm.clone();
    let cortex = MockCortex::new();
    store.cortex = cortex.clone();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "PDF study"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap();
    let pdf = b"%PDF-1.4\n% /Type /Page\n1 0 obj<</Type /Catalog /Pages 2 0 R>>endobj\n2 0 obj<</Type /Pages /Count 1 /Kids[3 0 R]>>endobj\n3 0 obj<</Type /Page /Contents 4 0 R>>endobj\n4 0 obj<</Length 15>>stream\n/Type /Page\nendstream\nendobj\ntrailer<</Root 1 0 R>>\n%%EOF";
    let (upload_status, source) = call_multipart_source(
        &app,
        &format!("/studies/{study_id}/sources"),
        "u1",
        "PDF-BOUNDARY",
        "slides.pdf",
        "application/pdf",
        pdf,
    )
    .await;
    assert_eq!(upload_status, StatusCode::CREATED);
    let source_id = source["id"].as_str().unwrap();
    let (selection_status, _) = call(
        &app,
        "PATCH",
        &format!("/studies/{study_id}/sources/{source_id}/selection"),
        Some("u1"),
        Some(json!({"kind":"pages", "spec":"1"})),
    )
    .await;
    assert_eq!(selection_status, StatusCode::OK);
    // Selection validation reads the PDF once to check its page bound. The worker
    // must then read it exactly once when preparing the Cortex file request.
    let reads_before_generation = fsm.get_count();
    let (job_status, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1, "idempotency_key":"pdf-selection"})),
    )
    .await;
    assert_eq!(job_status, StatusCode::CREATED);
    let job_id = job["id"].as_str().unwrap();

    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    let done = wait_for_job_status(&app, job_id, "completed").await;
    assert_eq!(done["status"], "completed");
    let prepared = cortex.source_file.lock().unwrap().clone().unwrap();
    assert_eq!(prepared.mime_type, "application/pdf");
    assert_eq!(prepared.selection_kind, "pages");
    assert_eq!(prepared.selection_spec, "1");
    assert_eq!(prepared.bytes, pdf);
    assert_eq!(fsm.get_count(), reads_before_generation + 1);
    worker.abort();
}

#[tokio::test]
async fn refresh_is_idempotent_second_active_job_blocked_and_stop_resume_requeues() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    store.cortex = cortex.clone();
    publish_question_schema(&store).await;

    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "Bio"})),
    )
    .await;
    let sid = study["id"].as_str().unwrap().to_string();
    let (_, source) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(json!({"filename": "bio.txt", "mime_type": "text/plain", "content_text": "ATP is energy."})),
    )
    .await;
    let source_id = source["id"].as_str().unwrap().to_string();
    let (st, _) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/sources/{source_id}/selection"),
        Some("u1"),
        Some(json!({"kind":"passages","spec":"p1:0-3"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Start generation with idempotency_key.
    let (st, job1) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/generations"),
        Some("u1"),
        Some(json!({"language": "en", "count": 1, "idempotency_key": "req-1", "launch_intent":"assessment"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let jid1 = job1["id"].as_str().unwrap().to_string();
    assert_eq!(job1["queue_position"], 1);

    // Refresh with same idempotency_key returns the same job.
    let (st, job_dup) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/generations"),
        Some("u1"),
        Some(json!({"language": "en", "count": 1, "idempotency_key": "req-1", "launch_intent":"assessment"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(job_dup["id"], jid1);
    assert_eq!(job_dup["launch_intent"], "assessment");
    let (_, detail) = call(&app, "GET", &format!("/studies/{sid}"), Some("u1"), None).await;
    assert_eq!(detail["study"]["latest_generation"]["id"], jid1);
    let (status, _) = call(&app, "POST", &format!("/studies/{sid}/generations"), Some("u1"), Some(json!({"language":"en","count":1,"idempotency_key":"req-1","launch_intent":"authoring"}))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, legacy_replay) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/generations"),
        Some("u1"),
        Some(json!({"language":"en","count":1,"idempotency_key":"req-1"})),
    )
    .await;
    assert_eq!(legacy_replay["id"], jid1);
    assert_eq!(legacy_replay["launch_intent"], "assessment");

    // Starting a different job while one is queued/running returns 409.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/generations"),
        Some("u1"),
        Some(json!({"language": "en", "count": 2, "idempotency_key": "req-2"})),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Selection edits after queueing do not change the frozen source snapshot.
    let (st, _) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/sources/{source_id}/selection"),
        Some("u1"),
        Some(json!({"kind":"passages","spec":"p1:7-13"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Stop and resume requeues cleanly.
    let (st, stopped) = call(
        &app,
        "POST",
        &format!("/generations/{jid1}/stop"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stopped["status"], "cancelled");

    let (st, resumed) = call(
        &app,
        "POST",
        &format!("/generations/{jid1}/resume"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let jid2 = resumed["id"].as_str().unwrap().to_string();
    assert_ne!(jid2, jid1);
    assert_eq!(resumed["status"], "queued");
    assert_eq!(resumed["launch_intent"], "assessment");

    // Process the resumed job and verify SSE events + private quiz saved.
    let caller = CallerIdentity {
        user_id: "u1".into(),
        access_level: 3,
        display_name: None,
    };
    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    let _ = wait_for_job_status(&app, &jid2, "completed").await;
    let done = generations::get_job(&store, &caller, &jid2).await.unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(done.saved_count, 1);
    assert_eq!(*cortex.source_text.lock().unwrap(), "ATP");
    let qid = done.quiz_id.unwrap();
    let vis: String = sqlx::query_scalar("SELECT visibility FROM quizzes WHERE id = $1")
        .bind(&qid)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(vis, "private");
    let generated_membership = sqlx::query(
        "SELECT qvq.source_scope, qvq.origin_quiz_id, qvq.origin_quiz_version_id,
                COUNT(qc.id) AS citation_count
         FROM quizzes q
         JOIN quiz_version_questions qvq ON qvq.quiz_version_id = q.active_version_id
         LEFT JOIN question_citations qc ON qc.question_version_id = qvq.question_version_id
         WHERE q.id = $1
         GROUP BY qvq.source_scope, qvq.origin_quiz_id, qvq.origin_quiz_version_id",
    )
    .bind(&qid)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(
        generated_membership.get::<String, _>("source_scope"),
        "generated_from_current_selected_sources"
    );
    assert_eq!(
        generated_membership.get::<Option<String>, _>("origin_quiz_id"),
        None
    );
    assert_eq!(
        generated_membership.get::<Option<String>, _>("origin_quiz_version_id"),
        None
    );
    assert_eq!(generated_membership.get::<i64, _>("citation_count"), 1);

    // A corrupted queued integrity snapshot must fail before Cortex is called.
    let (st, sabotaged) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/generations"),
        Some("u1"),
        Some(json!({"language": "en", "count": 1, "idempotency_key": "req-sabotaged"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sabotaged_id = sabotaged["id"].as_str().unwrap();
    sqlx::query("UPDATE generation_job_sources SET sha256 = 'wrong' WHERE job_id = $1")
        .bind(sabotaged_id)
        .execute(&store.db)
        .await
        .unwrap();
    let _ = wait_for_job_status(&app, sabotaged_id, "failed").await;
    let sabotaged = generations::get_job(&store, &caller, sabotaged_id)
        .await
        .unwrap();
    assert_eq!(sabotaged.status, "failed");
    assert_eq!(sabotaged.error_code, "source_integrity_failed");
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 1);

    worker.abort();
    let _ = worker.await;

    let sse_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/generations/{jid2}/events?after=0"))
                .header("x-uuid", "u1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    assert_eq!(sse_resp.headers()["content-type"], "text/event-stream");
}

#[tokio::test]
async fn wrong_script_is_corrected_and_unverified_citation_is_rejected() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    cortex.emit_cjk_first.store(true, Ordering::SeqCst);
    store.cortex = cortex.clone();
    publish_question_schema(&store).await;

    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "Thai Bio"})),
    )
    .await;
    let sid = study["id"].as_str().unwrap().to_string();
    call(
        &app,
        "POST",
        &format!("/studies/{sid}/sources"),
        Some("u1"),
        Some(json!({"filename": "bio.txt", "mime_type": "text/plain", "content_text": "เซลล์ใช้พลังงาน"})),
    )
    .await;

    let (_, job) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/generations"),
        Some("u1"),
        Some(json!({"language": "th", "count": 1})),
    )
    .await;
    let jid = job["id"].as_str().unwrap().to_string();
    let caller = CallerIdentity {
        user_id: "u1".into(),
        access_level: 3,
        display_name: None,
    };
    let done = generations::process_job(&store, &caller, &jid)
        .await
        .unwrap();
    assert_eq!(done.status, "completed");

    // Unverified citation is rejected.
    cortex.emit_cjk_first.store(false, Ordering::SeqCst);
    cortex.emit_bad_citation.store(true, Ordering::SeqCst);
    let (_, job2) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/generations"),
        Some("u1"),
        Some(json!({"language": "th", "count": 1})),
    )
    .await;
    let jid2 = job2["id"].as_str().unwrap().to_string();
    let err = generations::process_job(&store, &caller, &jid2)
        .await
        .unwrap_err();
    assert_eq!(err.0, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn start_rejects_foreign_other_study_and_public_quiz_targets_and_expired_drafts() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    let fsm = certifications_api::dal::fsm::MemoryFsm::new();
    store.fsm = fsm.clone();
    store.cortex = cortex.clone();
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, first) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "First"})),
    )
    .await;
    let first_id = first["id"].as_str().unwrap();
    let (_, second) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title": "Second"})),
    )
    .await;
    let second_id = second["id"].as_str().unwrap();
    let (_, foreign_study) = call(
        &app,
        "POST",
        "/studies",
        Some("u2"),
        Some(json!({"title": "Foreign"})),
    )
    .await;
    let foreign_study_id = foreign_study["id"].as_str().unwrap();

    for (quiz_id, owner_id, study_id, visibility) in [
        ("other-study", "u1", second_id, "private"),
        ("foreign-owner", "u2", first_id, "private"),
        ("foreign-study", "u2", foreign_study_id, "private"),
        ("public-target", "u1", first_id, "public"),
    ] {
        sqlx::query(
            "INSERT INTO quizzes(id, owner_id, study_id, visibility, origin, active_version_id, created_at, updated_at)
             VALUES($1, $2, $3, $4, 'generated_with_cortex', '', 1, 1)",
        )
        .bind(quiz_id)
        .bind(owner_id)
        .bind(study_id)
        .bind(visibility)
        .execute(&store.db)
        .await
        .unwrap();
        let (status, _) = call(
            &app,
            "POST",
            &format!("/studies/{first_id}/generations"),
            Some("u1"),
            Some(json!({"language":"en", "count":1, "quiz_id":quiz_id})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "target {quiz_id}");
    }

    sqlx::query("UPDATE studies SET expires_at = 0 WHERE id = $1")
        .bind(first_id)
        .execute(&store.db)
        .await
        .unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/studies/{first_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1})),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    let study_status: String = sqlx::query_scalar("SELECT status FROM studies WHERE id = $1")
        .bind(first_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(study_status, "expired");
    let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM generation_jobs")
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 0);
    assert_eq!(fsm.get_count(), 0);
}

#[tokio::test]
async fn worker_checks_server_provenance_before_any_fsm_read() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    let fsm = certifications_api::dal::fsm::MemoryFsm::new();
    store.fsm = fsm.clone();
    store.cortex = cortex.clone();
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Provenance"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap();
    let (_, source) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/sources"),
        Some("u1"),
        Some(json!({"filename":"source.txt", "mime_type":"text/plain", "content_text":"source text"})),
    )
    .await;
    let source_id = source["id"].as_str().unwrap();
    sqlx::query("UPDATE sources SET source_provenance = 'unknown' WHERE id = $1")
        .bind(source_id)
        .execute(&store.db)
        .await
        .unwrap();
    let (status, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let job_id = job["id"].as_str().unwrap();
    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    let failed = wait_for_job_status(&app, job_id, "failed").await;
    assert_eq!(failed["error_code"], "source_unavailable");
    assert_eq!(fsm.get_count(), 0);
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 0);
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn stop_during_cortex_call_saves_the_current_valid_step_then_stops() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    let gate = Arc::new(CortexGate {
        entered: Notify::new(),
        release: Notify::new(),
    });
    *cortex.gate.lock().unwrap() = Some(gate.clone());
    store.cortex = cortex.clone();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Stop boundary"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap();
    call(
        &app,
        "POST",
        &format!("/studies/{study_id}/sources"),
        Some("u1"),
        Some(json!({"filename":"source.txt", "mime_type":"text/plain", "content_text":"source text"})),
    )
    .await;
    let (status, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let job_id = job["id"].as_str().unwrap();
    let docs_before = match &store.docs {
        certifications_api::dal::documents::Documents::Memory(docs) => docs.len(),
        certifications_api::dal::documents::Documents::Remote(_) => unreachable!(),
    };
    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.entered.notified())
        .await
        .expect("worker did not enter Cortex call");
    let (status, stopped) = call(
        &app,
        "POST",
        &format!("/generations/{job_id}/stop"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stopped["status"], "running");
    assert_eq!(stopped["stop_requested"], true);
    gate.release.notify_one();
    let cancelled = wait_for_job_status(&app, job_id, "cancelled").await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["saved_count"], 1);
    let quizzes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quizzes WHERE study_id = $1")
        .bind(study_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(quizzes, 1);
    let doc_id: String = sqlx::query_scalar(
        "SELECT qv.couch_doc_id FROM quizzes q JOIN quiz_version_questions qvq ON qvq.quiz_version_id = q.active_version_id
         JOIN question_versions qv ON qv.id = qvq.question_version_id WHERE q.study_id = $1",
    )
    .bind(study_id)
    .fetch_one(&store.db)
    .await
    .unwrap();
    match &store.docs {
        certifications_api::dal::documents::Documents::Memory(docs) => {
            assert!(docs.len() > docs_before);
            assert!(docs.contains(&doc_id));
        }
        certifications_api::dal::documents::Documents::Remote(_) => unreachable!(),
    }
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn stop_racing_with_document_save_commits_the_valid_step_as_cancelled() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    store.cortex = cortex;
    publish_question_schema(&store).await;

    let couch_gate = CouchGate::default();
    let couch = Router::new()
        .route(
            "/{database}/{doc_id}",
            put(couch_put).get(couch_get).delete(couch_delete),
        )
        .with_state(couch_gate.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let couch_server = tokio::spawn(async move {
        axum::serve(listener, couch).await.unwrap();
    });
    let mut settings = test_settings();
    settings.couch_url = format!("http://{address}");
    store.docs =
        certifications_api::dal::documents::Documents::remote(&settings, reqwest::Client::new());
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Stop during save"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap();
    call(
        &app,
        "POST",
        &format!("/studies/{study_id}/sources"),
        Some("u1"),
        Some(json!({"filename":"source.txt", "mime_type":"text/plain", "content_text":"source text"})),
    )
    .await;
    let (status, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let job_id = job["id"].as_str().unwrap();
    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        couch_gate.entered.notified(),
    )
    .await
    .expect("worker did not reach the document save boundary");

    let (status, stopped) = call(
        &app,
        "POST",
        &format!("/generations/{job_id}/stop"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stopped["status"], "running");
    assert_eq!(stopped["stop_requested"], true);
    couch_gate.release.notify_one();
    let _ = wait_for_job_status(&app, job_id, "cancelled").await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !couch_gate.completed.load(Ordering::SeqCst)
            || couch_gate.documents.lock().unwrap().is_empty()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker did not commit the in-flight CouchDB question");
    let quizzes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quizzes WHERE study_id = $1")
        .bind(study_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(quizzes, 1);
    worker.abort();
    let _ = worker.await;
    couch_server.abort();
    let _ = couch_server.await;
}

#[tokio::test]
async fn extra_round_keeps_existing_quiz_membership() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    store.cortex = cortex.clone();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Extra round"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap();
    call(
        &app,
        "POST",
        &format!("/studies/{study_id}/sources"),
        Some("u1"),
        Some(json!({"filename":"source.txt", "mime_type":"text/plain", "content_text":"source text"})),
    )
    .await;
    let (_, first_job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1})),
    )
    .await;
    let first_id = first_job["id"].as_str().unwrap();
    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    let first_done = wait_for_job_status(&app, first_id, "completed").await;
    let quiz_id = first_done["quiz_id"].as_str().unwrap();
    let first_version: String =
        sqlx::query_scalar("SELECT active_version_id FROM quizzes WHERE id = $1")
            .bind(quiz_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let first_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_version_questions WHERE quiz_version_id = $1",
    )
    .bind(&first_version)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(first_count, 1);

    *cortex.prompt_suffix.lock().unwrap() = " Next".into();
    let (status, second_job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1, "quiz_id":quiz_id})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let second_id = second_job["id"].as_str().unwrap();
    let second_done = wait_for_job_status(&app, second_id, "completed").await;
    assert_eq!(second_done["saved_count"], 1);
    let active_version: String =
        sqlx::query_scalar("SELECT active_version_id FROM quizzes WHERE id = $1")
            .bind(quiz_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_version_questions WHERE quiz_version_id = $1",
    )
    .bind(&active_version)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(active_count, 2);
    let preserved_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_version_questions WHERE quiz_version_id = $1",
    )
    .bind(&first_version)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(preserved_count, 1);
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn worker_marks_guardrail_failure_terminal_instead_of_leaving_running_job() {
    let mut store = Store::fixture().await;
    let cortex = MockCortex::new();
    store.cortex = cortex.clone();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Worker failure"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap();
    call(
        &app,
        "POST",
        &format!("/studies/{study_id}/sources"),
        Some("u1"),
        Some(json!({"filename":"source.txt", "mime_type":"text/plain", "content_text":"source text"})),
    )
    .await;
    let (_, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1})),
    )
    .await;
    let job_id = job["id"].as_str().unwrap();
    sqlx::query("DELETE FROM schema_versions WHERE schema_name = $1 AND version = $2")
        .bind(QUESTION_SCHEMA_NAME)
        .bind(QUESTION_SCHEMA_VERSION)
        .execute(&store.db)
        .await
        .unwrap();

    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    let failed = wait_for_job_status(&app, job_id, "failed").await;
    assert_eq!(failed["error_code"], "cortex_outcome_unknown");
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 1);
    let caller = CallerIdentity {
        user_id: "u1".into(),
        access_level: 3,
        display_name: None,
    };
    let error = generations::resume_generation(&store, &caller, job_id)
        .await
        .unwrap_err();
    assert_eq!(error.0, StatusCode::CONFLICT);
    let quiz_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quizzes WHERE study_id = $1")
        .bind(study_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(quiz_count, 0);
    worker.abort();
    let _ = worker.await;
}

#[tokio::test]
async fn active_queue_positions_follow_remaining_fifo_jobs() {
    let mut store = Store::fixture().await;
    store.cortex = MockCortex::new();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let mut jobs = Vec::new();
    for (user_id, title) in [("u1", "Queue one"), ("u2", "Queue two")] {
        let (_, study) = call(
            &app,
            "POST",
            "/studies",
            Some(user_id),
            Some(json!({"title": title})),
        )
        .await;
        let study_id = study["id"].as_str().unwrap().to_owned();
        let (source_status, _) = call(
            &app,
            "POST",
            &format!("/studies/{study_id}/sources"),
            Some(user_id),
            Some(json!({"filename":"source.txt", "mime_type":"text/plain", "content_text":"ATP source"})),
        )
        .await;
        assert_eq!(source_status, StatusCode::CREATED);
        let (job_status, job) = call(
            &app,
            "POST",
            &format!("/studies/{study_id}/generations"),
            Some(user_id),
            Some(json!({"language":"en", "count":1, "idempotency_key":format!("queue-{user_id}")})),
        )
        .await;
        assert_eq!(job_status, StatusCode::CREATED);
        jobs.push((user_id, job["id"].as_str().unwrap().to_owned(), 0));
    }
    // Re-read both jobs after the second insertion: an earlier response cannot
    // predict the rank of jobs that arrive later.
    for job in &mut jobs {
        let (_, current) = call(
            &app,
            "GET",
            &format!("/generations/{}", job.1),
            Some(job.0),
            None,
        )
        .await;
        job.2 = current["queue_position"].as_i64().unwrap();
    }
    assert_eq!(
        jobs.iter().map(|job| job.2).collect::<HashSet<_>>(),
        HashSet::from([1, 2]),
        "queue entries: {jobs:?}"
    );

    let (front_user, front_id, _) = jobs.iter().find(|job| job.2 == 1).unwrap();
    let (next_user, next_id, _) = jobs.iter().find(|job| job.2 == 2).unwrap();
    let (stop_status, stopped) = call(
        &app,
        "POST",
        &format!("/generations/{front_id}/stop"),
        Some(front_user),
        None,
    )
    .await;
    assert_eq!(stop_status, StatusCode::OK);
    assert_eq!(stopped["status"], "cancelled");
    let (_, next) = call(
        &app,
        "GET",
        &format!("/generations/{next_id}"),
        Some(next_user),
        None,
    )
    .await;
    assert_eq!(next["queue_position"], 1);

    let (_, stopped) = call(
        &app,
        "POST",
        &format!("/generations/{next_id}/stop"),
        Some(next_user),
        None,
    )
    .await;
    assert_eq!(stopped["status"], "cancelled");
    let (_, terminal) = call(
        &app,
        "GET",
        &format!("/generations/{next_id}"),
        Some(next_user),
        None,
    )
    .await;
    assert_eq!(terminal["queue_position"], 0);
}

#[tokio::test]
async fn sqlite_rejects_a_second_active_generation_for_the_same_owner() {
    let (store, _app, _cortex, _reports, job_id) = queued_report_generation().await;
    let (owner_id, study_id): (String, String) =
        sqlx::query_as("SELECT owner_id, study_id FROM generation_jobs WHERE id = $1")
            .bind(&job_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let error = sqlx::query(
        "INSERT INTO generation_jobs(id, owner_id, study_id, status, language, requested_count, queued_at)
         VALUES('second-active', $1, $2, 'queued', 'en', 1, 9999999999)",
    )
    .bind(owner_id)
    .bind(study_id)
    .execute(&store.db)
    .await
    .unwrap_err();
    assert!(matches!(error, sqlx::Error::Database(database) if database.is_unique_violation()));
}

#[tokio::test]
async fn sqlite_idempotency_key_stays_unique_after_terminal_and_is_scoped() {
    let (store, app, _cortex, _reports, job_id) = queued_report_generation().await;
    let (owner_id, study_id): (String, String) =
        sqlx::query_as("SELECT owner_id, study_id FROM generation_jobs WHERE id = $1")
            .bind(&job_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    sqlx::query("UPDATE generation_jobs SET status = 'cancelled', finished_at = 10 WHERE id = $1")
        .bind(&job_id)
        .execute(&store.db)
        .await
        .unwrap();

    let duplicate = sqlx::query(
        "INSERT INTO generation_jobs(id, owner_id, study_id, status, language, requested_count, idempotency_key, queued_at)
         VALUES('terminal-duplicate', $1, $2, 'cancelled', 'en', 1, 'reports-source', 20)",
    )
    .bind(&owner_id)
    .bind(&study_id)
    .execute(&store.db)
    .await
    .unwrap_err();
    assert!(matches!(duplicate, sqlx::Error::Database(database) if database.is_unique_violation()));

    // The same key remains available to another owner or another study.
    sqlx::query(
        "INSERT INTO generation_jobs(id, owner_id, study_id, status, language, requested_count, idempotency_key, queued_at)
         VALUES('other-owner-key', 'u2', $1, 'cancelled', 'en', 1, 'reports-source', 21)",
    )
    .bind(&study_id)
    .execute(&store.db)
    .await
    .unwrap();
    let (_, other_study) = call(
        &app,
        "POST",
        "/studies",
        Some(&owner_id),
        Some(json!({"title":"Other idempotency scope"})),
    )
    .await;
    sqlx::query(
        "INSERT INTO generation_jobs(id, owner_id, study_id, status, language, requested_count, idempotency_key, queued_at)
         VALUES('other-study-key', $1, $2, 'cancelled', 'en', 1, 'reports-source', 22)",
    )
    .bind(&owner_id)
    .bind(other_study["id"].as_str().unwrap())
    .execute(&store.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn sqlite_worker_recovery_requeues_pre_cortex_and_fails_uncertain_calls() {
    let (mut store, app, cortex, reports, pre_call_job) = queued_report_generation().await;
    let (_, other_study) = call(
        &app,
        "POST",
        "/studies",
        Some("u2"),
        Some(json!({"title":"Interrupted generation"})),
    )
    .await;
    let other_study_id = other_study["id"].as_str().unwrap();
    let (source_status, _) = call(
        &app,
        "POST",
        &format!("/studies/{other_study_id}/sources"),
        Some("u2"),
        Some(json!({"kind":"report", "filename":"Metrics", "external_ref":"proj/rep/data"})),
    )
    .await;
    assert_eq!(source_status, StatusCode::CREATED);
    let (job_status, uncertain_job) = call(
        &app,
        "POST",
        &format!("/studies/{other_study_id}/generations"),
        Some("u2"),
        Some(json!({"language":"en", "count":1, "idempotency_key":"uncertain"})),
    )
    .await;
    assert_eq!(job_status, StatusCode::CREATED);
    let uncertain_job_id = uncertain_job["id"].as_str().unwrap();
    sqlx::query(
        "UPDATE generation_jobs SET status = 'running', started_at = 10, error_code = '' WHERE id = $1",
    )
    .bind(&pre_call_job)
    .execute(&store.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE generation_jobs SET status = 'running', started_at = 10, error_code = 'cortex_request_in_flight' WHERE id = $1",
    )
    .bind(uncertain_job_id)
    .execute(&store.db)
    .await
    .unwrap();
    store.reports = reports;
    store.cortex = cortex.clone();

    let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let recovery_state: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id, status, error_code FROM generation_jobs ORDER BY queued_at, id")
            .fetch_all(&store.db)
            .await
            .unwrap();
    assert!(
        cortex.calls.load(Ordering::SeqCst) > 0,
        "worker has not reached Cortex: states={recovery_state:?}"
    );
    let completed = wait_for_job_status(&app, &pre_call_job, "completed").await;
    assert_eq!(completed["status"], "completed");
    let (_, failed) = call(
        &app,
        "GET",
        &format!("/generations/{uncertain_job_id}"),
        Some("u2"),
        None,
    )
    .await;
    assert_eq!(
        failed["status"], "failed",
        "state={failed}, recovered={recovery_state:?}"
    );
    assert_eq!(failed["error_code"], "cortex_outcome_unknown");
    let recovery_event: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM generation_events WHERE job_id = $1 AND event_type = 'queued'
           AND message LIKE '%requeued after recovery before contacting Cortex%'",
    )
    .bind(&pre_call_job)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(recovery_event, 1);
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 1);
    worker.abort();
    let _ = worker.await;

    let (new_status, new_job) = call(
        &app,
        "POST",
        &format!("/studies/{other_study_id}/generations"),
        Some("u2"),
        Some(json!({"language":"en", "count":1, "idempotency_key":"after-unknown"})),
    )
    .await;
    assert_eq!(new_status, StatusCode::CREATED, "{new_job}");
}

#[tokio::test]
#[ignore = "requires the isolated PostgreSQL test fixture"]
async fn postgres_concurrent_starts_enforce_owner_singleton_and_idempotency() {
    let url = std::env::var("CERTIFICATIONS_TEST_DATABASE_URL")
        .expect("CERTIFICATIONS_TEST_DATABASE_URL must point at the isolated fixture");
    let socket_dir = std::env::var("CERTIFICATIONS_TEST_SOCKET_DIR")
        .expect("CERTIFICATIONS_TEST_SOCKET_DIR must name the fixture socket directory");
    let options = url.parse::<sqlx::any::AnyConnectOptions>().unwrap();
    let parsed = &options.database_url;
    assert_eq!(parsed.scheme(), "postgresql");
    assert_eq!(parsed.username(), "certifications_api_app");
    assert!(parsed.password().is_none());
    assert_eq!(parsed.path(), "/certifications_api_test");
    assert_eq!(parsed.host_str(), Some("localhost"));
    let dsn_socket = parsed
        .query_pairs()
        .find(|(key, _)| key == "host")
        .map(|(_, value)| value.into_owned())
        .expect("test DSN must use its private Unix socket");
    assert_eq!(dsn_socket, socket_dir);
    assert!(std::path::Path::new(&socket_dir).is_dir());

    sqlx::any::install_default_drivers();
    let db = AnyPoolOptions::new()
        .max_connections(16)
        .connect(&url)
        .await
        .unwrap();
    for (_name, migration) in postgres_migrations::all() {
        sqlx::raw_sql(&migration).execute(&db).await.unwrap();
    }
    let mut store = Store::fixture().await;
    store.db.close().await;
    store.db = db;
    store.cortex = MockCortex::new();
    store.reports = Arc::new(MockReportSource {
        visual_context: Mutex::new(None),
        restricted: AtomicBool::new(false),
        accessible: AtomicBool::new(true),
        bytes: Mutex::new(br#"[{"value":7}]"#.to_vec()),
        fetch_gate: Mutex::new(None),
    });
    publish_question_schema(&store).await;
    let app = Arc::new(presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    }));
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Concurrent generation"})),
    )
    .await;
    let study_id = study["id"].as_str().unwrap().to_owned();
    let (source_status, source) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/sources"),
        Some("u1"),
        Some(json!({"kind":"report", "filename":"Metrics", "external_ref":"proj/rep/data"})),
    )
    .await;
    assert_eq!(
        source_status,
        StatusCode::CREATED,
        "unexpected source response: {source}"
    );

    let concurrency = 16;
    let barrier = Arc::new(Barrier::new(concurrency));
    let mut tasks = Vec::new();
    for index in 0..concurrency {
        let app = app.clone();
        let barrier = barrier.clone();
        let study_id = study_id.clone();
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            call(
                &app,
                "POST",
                &format!("/studies/{study_id}/generations"),
                Some("u1"),
                Some(
                    json!({"language":"en", "count":1, "idempotency_key":format!("racer-{index}")}),
                ),
            )
            .await
        }));
    }
    let mut created = Vec::new();
    let mut conflicts = 0;
    for task in tasks {
        let (status, body) = task.await.unwrap();
        if status == StatusCode::CREATED {
            created.push(body["id"].as_str().unwrap().to_owned());
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "unexpected response: {body}");
            conflicts += 1;
        }
    }
    assert_eq!(created.len(), 1);
    assert_eq!(conflicts, concurrency - 1);
    let active: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM generation_jobs WHERE owner_id = 'u1' AND status IN ('queued', 'running')",
    )
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(active, 1);

    let (stop_status, stopped) = call(
        &app,
        "POST",
        &format!("/generations/{}/stop", created[0]),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(stop_status, StatusCode::OK);
    assert_eq!(stopped["status"], "cancelled");

    let barrier = Arc::new(Barrier::new(concurrency));
    let mut tasks = Vec::new();
    for _ in 0..concurrency {
        let app = app.clone();
        let barrier = barrier.clone();
        let study_id = study_id.clone();
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            call(
                &app,
                "POST",
                &format!("/studies/{study_id}/generations"),
                Some("u1"),
                Some(json!({"language":"en", "count":1, "idempotency_key":"same-key"})),
            )
            .await
        }));
    }
    let mut same_id = None;
    for task in tasks {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, StatusCode::CREATED, "unexpected response: {body}");
        let id = body["id"].as_str().unwrap();
        assert!(same_id.is_none_or(|expected| expected == id));
        same_id = Some(id.to_owned());
    }
    let active: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM generation_jobs WHERE owner_id = 'u1' AND status IN ('queued', 'running')",
    )
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(active, 1);
    store.db.close().await;
}

#[tokio::test]
#[ignore = "requires the isolated PostgreSQL test fixture"]
async fn postgres_queue_worker_recovery_is_serialized_and_safe() {
    let url = std::env::var("CERTIFICATIONS_TEST_DATABASE_URL")
        .expect("CERTIFICATIONS_TEST_DATABASE_URL must point at the isolated fixture");
    let socket_dir = std::env::var("CERTIFICATIONS_TEST_SOCKET_DIR")
        .expect("CERTIFICATIONS_TEST_SOCKET_DIR must name the fixture socket directory");
    let options = url.parse::<sqlx::any::AnyConnectOptions>().unwrap();
    let parsed = &options.database_url;
    assert_eq!(parsed.scheme(), "postgresql");
    assert_eq!(parsed.username(), "certifications_api_app");
    assert!(parsed.password().is_none());
    assert_eq!(parsed.path(), "/certifications_api_test");
    assert_eq!(parsed.host_str(), Some("localhost"));
    let dsn_socket = parsed
        .query_pairs()
        .find(|(key, _)| key == "host")
        .map(|(_, value)| value.into_owned())
        .expect("test DSN must use its private Unix socket");
    assert_eq!(dsn_socket, socket_dir);
    assert!(std::path::Path::new(&socket_dir).is_dir());

    let mut settings = test_settings();
    settings.database_url = url;
    settings.annotations_url = "http://127.0.0.1:1".into();
    settings.fsm_url = "http://127.0.0.1:1".into();
    settings.fsm_key = "isolated-fixture-only".into();
    // Runtime never migrates. Provision this disposable fixture before connecting.
    sqlx::any::install_default_drivers();
    let provision = AnyPoolOptions::new()
        .max_connections(1)
        .connect(&settings.database_url)
        .await
        .unwrap();
    for (_name, migration) in postgres_migrations::all() {
        sqlx::raw_sql(&migration).execute(&provision).await.unwrap();
    }
    provision.close().await;
    let mut store_a = Store::connect(&settings).await.unwrap();
    publish_question_schema(&store_a).await;
    let memory_docs = certifications_api::dal::documents::Documents::Memory(
        certifications_api::dal::documents::Documents::memory(),
    );
    let report_gate = Arc::new(ReportFetchGate {
        entered: Notify::new(),
        release: Notify::new(),
        resumed: Notify::new(),
    });
    let reports = Arc::new(MockReportSource {
        visual_context: Mutex::new(None),
        restricted: AtomicBool::new(false),
        accessible: AtomicBool::new(true),
        bytes: Mutex::new(br#"[{"value":7}]"#.to_vec()),
        fetch_gate: Mutex::new(None),
    });
    let cortex = MockCortex::new();
    store_a.docs = memory_docs.clone();
    store_a.reports = reports.clone();
    store_a.cortex = cortex.clone();
    store_a.fsm = MemoryFsm::new();
    let app = Arc::new(presentation::router(App {
        store: store_a.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    }));

    async fn create_report_job(
        app: &Router,
        owner: &str,
        title: &str,
        key: &str,
    ) -> (String, String) {
        let (_, study) = call(
            app,
            "POST",
            "/studies",
            Some(owner),
            Some(json!({"title":title})),
        )
        .await;
        let study_id = study["id"].as_str().unwrap().to_owned();
        let (source_status, source) = call(
            app,
            "POST",
            &format!("/studies/{study_id}/sources"),
            Some(owner),
            Some(json!({"kind":"report", "filename":"Metrics", "external_ref":"proj/rep/data"})),
        )
        .await;
        assert_eq!(source_status, StatusCode::CREATED, "source={source}");
        let (job_status, job) = call(
            app,
            "POST",
            &format!("/studies/{study_id}/generations"),
            Some(owner),
            Some(json!({"language":"en", "count":1, "idempotency_key":key})),
        )
        .await;
        assert_eq!(job_status, StatusCode::CREATED, "job={job}");
        (study_id, job["id"].as_str().unwrap().to_owned())
    }

    let (study_a, job_a) = create_report_job(&app, "u1", "Pre-call interrupted", "pre-call").await;
    let (_, job_unknown) = create_report_job(&app, "u2", "Cortex outcome unknown", "unknown").await;
    sqlx::query(
        "UPDATE generation_jobs SET status = 'running', started_at = 10, error_code = '' WHERE id = $1",
    )
    .bind(&job_a)
    .execute(&store_a.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE generation_jobs SET status = 'running', started_at = 10, error_code = 'cortex_request_in_flight' WHERE id = $1",
    )
    .bind(&job_unknown)
    .execute(&store_a.db)
    .await
    .unwrap();
    *reports.fetch_gate.lock().unwrap() = Some(report_gate.clone());

    let worker_a = tokio::spawn(generations::run_queue_worker(store_a.clone()));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        report_gate.entered.notified(),
    )
    .await
    .expect("first worker did not reach the gated Reports preparation");
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 0);
    let unknown: (String, String) =
        sqlx::query_as("SELECT status, error_code FROM generation_jobs WHERE id = $1")
            .bind(&job_unknown)
            .fetch_one(&store_a.db)
            .await
            .unwrap();
    assert_eq!(unknown, ("failed".into(), "cortex_outcome_unknown".into()));

    let (_, job_queued) =
        create_report_job(&app, "u3", "Arrived while worker is busy", "during-worker").await;
    let mut store_b = Store::connect(&settings).await.unwrap();
    store_b.docs = memory_docs;
    store_b.reports = reports;
    store_b.cortex = cortex.clone();
    store_b.fsm = MemoryFsm::new();
    let worker_b = tokio::spawn(generations::run_queue_worker(store_b.clone()));
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    let queued = generations::get_job(
        &store_a,
        &CallerIdentity {
            user_id: "u3".into(),
            access_level: 0,
            display_name: None,
        },
        &job_queued,
    )
    .await
    .unwrap();
    assert_eq!(queued.status, "queued");
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 0);

    let lock_pid: i32 = sqlx::query_scalar(
        "SELECT activity.pid
         FROM pg_locks AS locks
         JOIN pg_stat_activity AS activity ON activity.pid = locks.pid
         WHERE locks.locktype = 'advisory' AND locks.granted
           AND locks.classid::bigint = $1 AND locks.objid::bigint = $2
           AND activity.datname = current_database() AND activity.usename = current_user",
    )
    .bind(i64::from(0x43455254_i32))
    .bind(i64::from(0x47454E31_i32))
    .fetch_one(&store_a.db)
    .await
    .unwrap();
    let terminated: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1)")
        .bind(lock_pid)
        .fetch_one(&store_a.db)
        .await
        .unwrap();
    assert!(
        terminated,
        "could not terminate the exact owned advisory-lock backend"
    );

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (status, error_code): (String, String) =
                sqlx::query_as("SELECT status, error_code FROM generation_jobs WHERE id = $1")
                    .bind(&job_a)
                    .fetch_one(&store_a.db)
                    .await
                    .unwrap();
            if status == "completed" {
                break;
            }
            assert!(
                matches!(status.as_str(), "queued" | "running"),
                "recovered pre-call job entered unexpected state: {status}/{error_code}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("replacement worker did not requeue and complete the pre-call job");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let status: String =
                sqlx::query_scalar("SELECT status FROM generation_jobs WHERE id = $1")
                    .bind(&job_queued)
                    .fetch_one(&store_a.db)
                    .await
                    .unwrap();
            if status == "completed" {
                break;
            }
            assert!(matches!(status.as_str(), "queued" | "running"));
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("replacement worker did not process the queued job after takeover");
    let recovered_unknown: (String, String) =
        sqlx::query_as("SELECT status, error_code FROM generation_jobs WHERE id = $1")
            .bind(&job_unknown)
            .fetch_one(&store_a.db)
            .await
            .unwrap();
    assert_eq!(
        recovered_unknown,
        ("failed".into(), "cortex_outcome_unknown".into())
    );
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 2);

    report_gate.release.notify_one();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        report_gate.resumed.notified(),
    )
    .await
    .expect("stale Reports preparation did not resume after release");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        cortex.calls.load(Ordering::SeqCst),
        2,
        "stale worker dispatched Cortex after losing its lock session"
    );
    let job_a_final: (String, String) =
        sqlx::query_as("SELECT status, error_code FROM generation_jobs WHERE id = $1")
            .bind(&job_a)
            .fetch_one(&store_a.db)
            .await
            .unwrap();
    assert_eq!(job_a_final.0, "completed");

    worker_a.abort();
    let _ = worker_a.await;
    worker_b.abort();
    let _ = worker_b.await;
    let mut probe = store_a.db.acquire().await.unwrap();
    let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1, $2)")
        .bind(0x43455254_i32)
        .bind(0x47454E31_i32)
        .fetch_one(&mut *probe)
        .await
        .unwrap();
    assert!(
        acquired,
        "worker lock remained held after both worker tasks stopped"
    );
    let unlocked: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1, $2)")
        .bind(0x43455254_i32)
        .bind(0x47454E31_i32)
        .fetch_one(&mut *probe)
        .await
        .unwrap();
    assert!(unlocked);
    probe.close().await.unwrap();
    let (new_status, new_job) = call(
        &app,
        "POST",
        &format!("/studies/{study_a}/generations"),
        Some("u1"),
        Some(json!({"language":"en", "count":1, "idempotency_key":"after-recovery"})),
    )
    .await;
    assert_eq!(new_status, StatusCode::CREATED, "job={new_job}");
    assert_eq!(cortex.calls.load(Ordering::SeqCst), 2);
    store_a.db.close().await;
    store_b.db.close().await;
}

#[derive(Clone)]
struct EnvelopeFixture {
    source_id: Arc<Mutex<String>>,
    calls: Arc<AtomicUsize>,
    mode: &'static str,
    selected_models: Arc<Mutex<Vec<String>>>,
}

async fn envelope_chat(
    axum::extract::State(state): axum::extract::State<EnvelopeFixture>,
    axum::Json(request): axum::Json<Value>,
) -> (StatusCode, axum::Json<Value>) {
    let call_index = state.calls.fetch_add(1, Ordering::SeqCst);
    // Deliberately hostile service default: callers must pin the supported ID.
    let model = request["model_id"].as_str().unwrap_or("bonsai25-default");
    state
        .selected_models
        .lock()
        .unwrap()
        .push(model.to_string());
    assert_eq!(model, "cortex-t0");
    if state.mode == "unavailable" {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({"error":"unavailable"})),
        );
    }
    let correction = state.mode.starts_with("correction") && call_index > 0;
    let status = if (correction && state.mode == "correction_failed") || state.mode == "failed" {
        "failed"
    } else {
        "done"
    };
    let text = if state.mode.starts_with("correction") && !correction {
        json!([{
            "prompt":"อะไรคือ ATP 细胞", "alternatives":[{"id":"a","text":"พลังงาน"},{"id":"b","text":"น้ำ"}],
            "correct_id":"a", "explanation":"ใช้ในเซลล์", "source_id":*state.source_id.lock().unwrap(), "citation_ref":"p.1"
        }]).to_string()
    } else {
        // A deliberately private synthetic marker must never reach events/logs.
        "PRIVATE_FIXTURE_OUTPUT_NOT_A_QUESTION_ARRAY".to_string()
    };
    (
        StatusCode::CREATED,
        axum::Json(json!({"data":{
            "session_id":if correction {"correction-session"}else{"generation-session"},
            "output_id":if correction {"correction-output"}else{"generation-output"},
            "status":status,"text":text,
        }})),
    )
}

#[tokio::test]
async fn real_envelopes_preserve_terminal_correlation_without_replaying_unusable_output() {
    for mode in [
        "invalid",
        "failed",
        "correction_invalid",
        "correction_failed",
        "unavailable",
    ] {
        let fixture = EnvelopeFixture {
            source_id: Arc::new(Mutex::new(String::new())),
            calls: Arc::new(AtomicUsize::new(0)),
            mode,
            selected_models: Arc::new(Mutex::new(Vec::new())),
        };
        let upstream = Router::new()
            .route("/chats", axum::routing::post(envelope_chat))
            .route(
                "/files",
                axum::routing::post(|| async {
                    axum::Json(json!({"data":{"file_id":"fixture-file"}}))
                }),
            )
            .with_state(fixture.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let mut store = Store::fixture().await;
        store.cortex = certifications_api::dal::cortex::HttpCortex::client(
            &format!("http://{address}"),
            reqwest::Client::new(),
        );
        let app = presentation::router(App {
            store: store.clone(),
            settings: test_settings(),
            quotas: QuotaCache::default(),
            signatures: Default::default(),
        });
        let (_, study) = call(
            &app,
            "POST",
            "/studies",
            Some("u1"),
            Some(json!({"title":"Isolated envelope test"})),
        )
        .await;
        let study_id = study["id"].as_str().unwrap();
        let (_, source) = call(&app,"POST",&format!("/studies/{study_id}/sources"),Some("u1"),
            Some(json!({"filename":"fixture.txt","mime_type":"text/plain","content_text":"Synthetic fixture source."}))).await;
        *fixture.source_id.lock().unwrap() = source["id"].as_str().unwrap().to_string();
        let (_, job) = call(
            &app,
            "POST",
            &format!("/studies/{study_id}/generations"),
            Some("u1"),
            Some(json!({"language":"th","count":1})),
        )
        .await;
        let job_id = job["id"].as_str().unwrap();
        let document_count_before = match &store.docs {
            certifications_api::dal::documents::Documents::Memory(documents) => documents.len(),
            _ => panic!("This regression requires isolated in-memory documents"),
        };
        let worker = tokio::spawn(generations::run_queue_worker(store.clone()));
        let failed = wait_for_job_status(&app, job_id, "failed").await;
        let expected = if mode == "unavailable" {
            "cortex_outcome_unknown"
        } else if mode.ends_with("failed") {
            "cortex_failed"
        } else {
            "invalid_cortex_output"
        };
        assert_eq!(failed["error_code"], expected, "{mode}");
        assert_eq!(failed["saved_count"], 0);
        assert!(failed["quiz_id"].is_null());
        let row = sqlx::query(
            "SELECT cortex_session_id,cortex_output_id,cortex_status,
            cortex_correction_session_id,cortex_correction_output_id,cortex_correction_status
            FROM generation_jobs WHERE id=$1",
        )
        .bind(job_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
        if mode == "unavailable" {
            assert_eq!(row.get::<String, _>("cortex_session_id"), "");
        } else {
            assert_eq!(
                row.get::<String, _>("cortex_session_id"),
                "generation-session"
            );
            assert_eq!(
                row.get::<String, _>("cortex_output_id"),
                "generation-output"
            );
            assert_eq!(
                row.get::<String, _>("cortex_status"),
                if mode == "failed" { "failed" } else { "done" }
            );
        }
        if mode.starts_with("correction") {
            assert_eq!(
                row.get::<String, _>("cortex_correction_session_id"),
                "correction-session"
            );
            assert_eq!(
                row.get::<String, _>("cortex_correction_output_id"),
                "correction-output"
            );
            assert_eq!(
                row.get::<String, _>("cortex_correction_status"),
                if mode == "correction_failed" {
                    "failed"
                } else {
                    "done"
                }
            );
        }
        let caller = CallerIdentity {
            user_id: "u1".into(),
            access_level: 3,
            display_name: None,
        };
        let calls = fixture.calls.load(Ordering::SeqCst);
        let _ = generations::process_job(&store, &caller, job_id).await;
        assert!(
            generations::resume_generation(&store, &caller, job_id)
                .await
                .is_err()
        );
        assert_eq!(fixture.calls.load(Ordering::SeqCst), calls);
        assert_eq!(calls, if mode.starts_with("correction") { 2 } else { 1 });
        assert!(
            fixture
                .selected_models
                .lock()
                .unwrap()
                .iter()
                .all(|model| model == "cortex-t0")
        );
        let quiz_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quizzes WHERE study_id=$1")
            .bind(study_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
        assert_eq!(quiz_count, 0);
        match &store.docs {
            certifications_api::dal::documents::Documents::Memory(documents) => {
                assert_eq!(documents.len(), document_count_before)
            }
            _ => unreachable!(),
        }
        let events: Vec<String> =
            sqlx::query_scalar("SELECT message FROM generation_events WHERE job_id=$1")
                .bind(job_id)
                .fetch_all(&store.db)
                .await
                .unwrap();
        assert!(
            events
                .iter()
                .all(|message| !message.contains("PRIVATE_FIXTURE_OUTPUT"))
        );
        worker.abort();
        let _ = worker.await;
        if mode != "unavailable" {
            // Simulate interruption after correlation/classification commit and before terminal transition.
            sqlx::query("UPDATE generation_jobs SET status='running',finished_at=NULL WHERE id=$1")
                .bind(job_id)
                .execute(&store.db)
                .await
                .unwrap();
            let recovered = tokio::spawn(generations::run_queue_worker(store.clone()));
            let state = wait_for_job_status(&app, job_id, "failed").await;
            assert_eq!(state["error_code"], expected);
            assert_eq!(fixture.calls.load(Ordering::SeqCst), calls);
            recovered.abort();
            let _ = recovered.await;
        }
        upstream.abort();
        let _ = upstream.await;
    }
}

struct VisualCortex {
    report_change: Option<(Arc<MockReportSource>, bool)>,
    calls: AtomicUsize,
    invent_reference: bool,
}
impl CortexClient for VisualCortex {
    fn is_configured(&self) -> bool {
        true
    }
    fn generate_questions<'a>(
        &'a self,
        req: &'a GenerationRequest,
    ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let candidate = req
                .visual_candidates
                .iter()
                .find(|candidate| candidate["visual"] == "bar");
            let (source, reference, options, correct) = if let Some(candidate) = candidate {
                let category = candidate["mapping"]["category"][0].as_str().unwrap();
                let measure = candidate["mapping"]["value"][0].as_str().unwrap();
                let rows = candidate["rows"].as_array().unwrap();
                let correct = rows
                    .iter()
                    .enumerate()
                    .max_by(|(_, a), (_, b)| {
                        a[measure]
                            .as_f64()
                            .unwrap()
                            .total_cmp(&b[measure].as_f64().unwrap())
                    })
                    .unwrap()
                    .0;
                let alternatives = rows
                    .iter()
                    .enumerate()
                    .map(|(i, row)| GeneratedAlternative {
                        id: format!("choice-{i}"),
                        text: row[category].as_str().unwrap().into(),
                    })
                    .collect();
                (
                    candidate["source_id"].as_str().unwrap().to_string(),
                    Some(candidate["visual_ref"].as_str().unwrap().to_string()),
                    alternatives,
                    format!("choice-{correct}"),
                )
            } else {
                (
                    req.source_ids[0].clone(),
                    None,
                    vec![
                        GeneratedAlternative {
                            id: "choice-0".into(),
                            text: "Two".into(),
                        },
                        GeneratedAlternative {
                            id: "choice-1".into(),
                            text: "Three".into(),
                        },
                    ],
                    "choice-1".into(),
                )
            };
            let questions=(0..req.count).map(|index|GeneratedQuestion{prompt:if candidate.is_some(){format!("Which category has the largest revenue in this source snapshot? Item {}",index+1)}else{format!("How many sides has a triangle? Item {}",index+1)},alternatives:options.clone(),correct_id:correct.clone(),explanation:"The original selected source supplies the values.".into(),source_id:source.clone(),citation_ref:"selected source rows".into(),visual_refs:if self.invent_reference{vec!["cert-visual-v1:invented".into()]}else{reference.clone().into_iter().collect()},visual_spec:None}).collect();
            if let Some((report, revoke)) = &self.report_change {
                if *revoke {
                    report.accessible.store(false, Ordering::SeqCst);
                } else {
                    report
                        .visual_context
                        .lock()
                        .unwrap()
                        .as_mut()
                        .unwrap()
                        .fields[1]
                        .unit = Some("EUR".into());
                }
            }
            Ok(GenerationResult {
                output_error: None,
                questions,
                session_id: "isolated-visual-session".into(),
                output_id: "isolated-visual-output".into(),
                status: "done".into(),
            })
        })
    }
    fn correct_language<'a>(
        &'a self,
        _owner: &'a str,
        _language: &'a str,
        _questions: &'a [GeneratedQuestion],
    ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
        Box::pin(async { Err(certifications_api::core::Error::unavailable()) })
    }
    fn fetch_timing_averages<'a>(
        &'a self,
    ) -> BoxFuture<'a, CoreResult<Vec<certifications_api::dal::cortex::TimingAverage>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}
struct QueuedVisual {
    store: Store,
    app: Router,
    cortex: Arc<VisualCortex>,
    fsm: Arc<MemoryFsm>,
    study: String,
    source: String,
    job: String,
}
async fn queued_visual(invent: bool, count: i64, plain: bool) -> QueuedVisual {
    queued_visual_in_store(Store::fixture().await, invent, count, plain).await
}
async fn queued_visual_in_store(
    mut store: Store,
    invent: bool,
    count: i64,
    plain: bool,
) -> QueuedVisual {
    let cortex = Arc::new(VisualCortex {
        calls: AtomicUsize::new(0),
        invent_reference: invent,
        report_change: None,
    });
    let fsm = MemoryFsm::opaque();
    store.cortex = cortex.clone();
    store.fsm = fsm.clone();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Isolated source-grounded visual quiz"})),
    )
    .await;
    let study = study["id"].as_str().unwrap().to_string();
    let (status,source)=call(&app,"POST",&format!("/studies/{study}/sources"),Some("u1"),Some(if plain{json!({"filename":"facts.txt","mime_type":"text/plain","content_text":"A triangle has three sides."})}else{json!({"filename":"revenue.csv","mime_type":"text/csv","content_text":"Month,Revenue (USD)\nJanuary,100\nFebruary,250\nMarch,150"})})).await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let source = source["id"].as_str().unwrap().to_string();
    let (status,job)=call(&app,"POST",&format!("/studies/{study}/generations"),Some("u1"),Some(json!({"language":"en","count":count,"idempotency_key":"isolated-visual","launch_intent":"assessment"}))).await;
    assert_eq!(status, StatusCode::CREATED, "{job}");
    let job = job["id"].as_str().unwrap().to_string();
    QueuedVisual {
        store,
        app,
        cortex,
        fsm,
        study,
        source,
        job,
    }
}
fn visual_caller() -> CallerIdentity {
    CallerIdentity {
        user_id: "u1".into(),
        access_level: 0,
        display_name: None,
    }
}

#[tokio::test]
async fn generated_quiz_commits_grounded_png_with_question_and_serves_pinned_attempt_archive() {
    assert_generated_quiz(queued_visual(false, 1, false).await).await;
}
async fn assert_generated_quiz(fixture: QueuedVisual) {
    let done = generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
        .await
        .unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(done.saved_count, 1);
    assert_eq!(
        fixture.cortex.calls.load(Ordering::SeqCst),
        1,
        "visuals reuse the same existing Thalis turn"
    );
    let upload_count = fixture.fsm.put_count();
    let reopened = generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
        .await
        .unwrap();
    assert_eq!(reopened.id, done.id);
    assert_eq!(
        fixture.fsm.put_count(),
        upload_count,
        "reopening a completed job creates no duplicate artifact"
    );
    assert_eq!(fixture.cortex.calls.load(Ordering::SeqCst), 1);
    let asset=sqlx::query("SELECT id,question_id,result_question_version_id,result_quiz_version_id,fsm_ref,payload_sha256,generated_source_id,source_material_sha256,source_visual_ref,renderer_template,renderer_version FROM question_visuals WHERE generated_source_id IS NOT NULL").fetch_one(&fixture.store.db).await.unwrap();
    assert_eq!(
        asset.get::<String, _>("generated_source_id"),
        fixture.source
    );
    assert_eq!(
        asset.get::<String, _>("renderer_template"),
        "certifications-source-bar"
    );
    assert_eq!(asset.get::<i64, _>("renderer_version"), 1);
    assert!(
        asset
            .get::<String, _>("source_visual_ref")
            .starts_with("cert-visual-v1:")
    );
    let png = fixture
        .store
        .fsm
        .get_bytes(&asset.get::<String, _>("fsm_ref"))
        .await
        .unwrap();
    assert_eq!(
        certifications_api::dal::fsm::sha256_hex(&png),
        asset.get::<String, _>("payload_sha256")
    );
    assert_eq!(image::load_from_memory(&png).unwrap().width(), 1024);
    if let Ok(path) = std::env::var("CERTIFICATIONS_VISUAL_FIXTURE_DIR") {
        std::fs::write(
            std::path::Path::new(&path).join("generated-quiz-revenue.png"),
            &png,
        )
        .unwrap();
    }
    let (status, composition) = call(
        &fixture.app,
        "GET",
        &format!("/studies/{}/questions?view=preview", fixture.study),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let question = &composition["items"][0];
    assert!(question.get("correct_id").is_none());
    assert!(question.get("explanation").is_none());
    assert_eq!(question["visuals"][0]["id"], asset.get::<String, _>("id"));
    let (_, detail) = call(
        &fixture.app,
        "GET",
        &format!("/studies/{}", fixture.study),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(detail["study"]["quiz_lifecycle"], "draft");
    assert_eq!(detail["study"]["answer_knowledge_known"], false);
    assert_eq!(
        call(
            &fixture.app,
            "POST",
            &format!("/studies/{}/finalization", fixture.study),
            Some("u1"),
            Some(
                json!({"expected_quiz_version_id":asset.get::<String,_>("result_quiz_version_id")})
            )
        )
        .await
        .0,
        StatusCode::OK
    );
    let quiz = done.quiz_id.unwrap();
    let (status, attempt) = call(
        &fixture.app,
        "POST",
        &format!("/quizzes/{quiz}/attempts"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{attempt}");
    let attempt_id = attempt["id"].as_str().unwrap();
    let taken = &attempt["questions"][0];
    assert!(taken.get("correct_id").is_none());
    assert!(taken.get("explanation").is_none());
    assert_eq!(taken["visuals"][0]["id"], asset.get::<String, _>("id"));
    let image_path = format!(
        "/attempts/{attempt_id}/question_versions/{}/visuals/{}",
        asset.get::<String, _>("result_question_version_id"),
        asset.get::<String, _>("id")
    );
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::get(&image_path)
                .header("x-uuid", "u1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/png");
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        png
    );
    assert_eq!(
        call(&fixture.app, "GET", &image_path, Some("other-user"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &fixture.app,
            "POST",
            &format!("/attempts/{attempt_id}/submit"),
            Some("u1"),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, results) = call(
        &fixture.app,
        "GET",
        &format!("/attempts/{attempt_id}/results"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(
        results["questions"][0]["visuals"][0]["id"],
        asset.get::<String, _>("id")
    );
    let response = fixture
        .app
        .clone()
        .oneshot(
            Request::get(&image_path)
                .header("x-uuid", "u1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .as_ref(),
        png
    );
}

#[tokio::test]
async fn invented_visual_reference_is_known_unusable_output_without_assets_or_replay() {
    let fixture = queued_visual(true, 1, false).await;
    let puts = fixture.fsm.put_count();
    let error = generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
        .await
        .unwrap_err();
    assert!(error.1.starts_with("invalid_cortex_output"));
    let done = generations::get_job(&fixture.store, &visual_caller(), &fixture.job)
        .await
        .unwrap();
    assert_eq!(done.status, "failed");
    assert_eq!(done.error_code, "invalid_cortex_output");
    assert_eq!(fixture.fsm.put_count(), puts);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_versions")
            .fetch_one(&fixture.store.db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        call(
            &fixture.app,
            "POST",
            &format!("/generations/{}/resume", fixture.job),
            Some("u1"),
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(fixture.cortex.calls.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn visual_sql_rollback_compensates_new_pngs_and_preserves_original_source() {
    let fixture = queued_visual(false, 2, false).await;
    let before = fixture.fsm.blob_count();
    sqlx::raw_sql("CREATE TRIGGER reject_generated_visual BEFORE INSERT ON question_visuals BEGIN SELECT RAISE(FAIL,'isolated visual insertion failure'); END;").execute(&fixture.store.db).await.unwrap();
    assert!(
        generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
            .await
            .is_err()
    );
    for table in [
        "questions",
        "question_versions",
        "question_visuals",
        "question_version_visual_refs",
    ] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&fixture.store.db)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    assert_eq!(
        fixture.fsm.blob_count(),
        before,
        "only newly staged PNGs are compensated; original source survives"
    );
    let refs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sources WHERE status='ready'")
        .fetch_one(&fixture.store.db)
        .await
        .unwrap();
    assert_eq!(refs, 1);
}
#[tokio::test]
async fn unstructured_source_generates_text_only_without_extra_model_or_png_upload() {
    let fixture = queued_visual(false, 1, true).await;
    let before = fixture.fsm.put_count();
    let done = generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
        .await
        .unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(fixture.fsm.put_count(), before);
    assert_eq!(fixture.cortex.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_visuals")
            .fetch_one(&fixture.store.db)
            .await
            .unwrap(),
        0
    );
}

/// Deliberately separate opt-in target: never accepts the normal application DSN.
#[tokio::test]
#[ignore = "requires a disposable loopback pgvector PostgreSQL 15/16 visual fixture"]
async fn postgres_generated_visual_migration_retention_and_pinned_attempt_archive() {
    let url = std::env::var("CERTIFICATIONS_VISUAL_TEST_DATABASE_URL")
        .expect("explicit isolated fixture DSN required");
    let options = url.parse::<sqlx::any::AnyConnectOptions>().unwrap();
    let parsed = &options.database_url;
    assert_eq!(parsed.scheme(), "postgresql");
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed.username(), "postgres");
    assert!(parsed.password().is_none());
    assert_eq!(parsed.path(), "/cert_visual38_test");
    assert!(parsed.port().is_some_and(|port| port >= 30000));
    sqlx::any::install_default_drivers();
    let db = AnyPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .unwrap();
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(version.starts_with("15.") || version.starts_with("16."));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='public'"
        )
        .fetch_one(&db)
        .await
        .unwrap(),
        0,
        "refuse a previously populated database"
    );
    sqlx::raw_sql("CREATE EXTENSION vector")
        .execute(&db)
        .await
        .unwrap();
    for (name, migration) in postgres_migrations::all() {
        if !name.starts_with("026_") {
            sqlx::raw_sql(&migration).execute(&db).await.unwrap();
        }
    }
    sqlx::raw_sql("INSERT INTO questions(id,owner_id,origin,created_at) VALUES('legacy-visual-question','legacy-owner','supplied_by_creator',1);
      INSERT INTO question_versions(id,question_id,version_num,language,schema_name,schema_version,couch_doc_id,created_at) VALUES('legacy-visual-version','legacy-visual-question',1,'en','question-v2',2,'legacy-document',1);
      INSERT INTO question_visuals(id,question_version_id,fsm_ref,mime_type,created_at,payload_sha256) VALUES('legacy-png','legacy-visual-version','legacy-reference','image/png',1,'unchanged-legacy-hash');
      INSERT INTO question_version_visual_refs(question_version_id,visual_id) VALUES('legacy-visual-version','legacy-png');").execute(&db).await.unwrap();
    let migration = include_str!("../migrations/026_v2_generated_visual_provenance.sql");
    for _ in 0..2 {
        sqlx::raw_sql(migration).execute(&db).await.unwrap();
    }
    let legacy: i64=sqlx::query_scalar("SELECT COUNT(*) FROM question_visuals WHERE id='legacy-png' AND fsm_ref='legacy-reference' AND payload_sha256='unchanged-legacy-hash' AND generated_source_id IS NULL AND source_material_sha256 IS NULL AND source_visual_ref IS NULL AND renderer_template IS NULL AND renderer_version IS NULL").fetch_one(&db).await.unwrap();
    assert_eq!(
        legacy, 1,
        "no backfilled invented provenance or overwritten existing assets"
    );
    let mut store = Store::fixture().await;
    store.db.close().await;
    store.db = db;
    assert_generated_quiz(queued_visual_in_store(store.clone(), false, 1, false).await).await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_visuals")
            .fetch_one(&store.db)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM question_version_visual_refs WHERE visual_id='legacy-png'"
        )
        .fetch_one(&store.db)
        .await
        .unwrap(),
        1
    );
    sqlx::raw_sql("CREATE FUNCTION reject_visual38() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'isolated generated visual failure'; END $$; CREATE TRIGGER reject_visual38 BEFORE INSERT ON question_visuals FOR EACH ROW EXECUTE FUNCTION reject_visual38();").execute(&store.db).await.unwrap();
    let failed = queued_visual_in_store(store.clone(), false, 2, false).await;
    let before = failed.fsm.blob_count();
    assert!(
        generations::process_job(&failed.store, &visual_caller(), &failed.job)
            .await
            .is_err()
    );
    assert_eq!(
        failed.fsm.blob_count(),
        before,
        "transaction rollback compensates only new staged PNGs"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_visuals")
            .fetch_one(&store.db)
            .await
            .unwrap(),
        2,
        "legacy and previously committed visual survive rollback"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_versions")
            .fetch_one(&store.db)
            .await
            .unwrap(),
        2
    );
    sqlx::raw_sql(
        "DROP TRIGGER reject_visual38 ON question_visuals; DROP FUNCTION reject_visual38();",
    )
    .execute(&store.db)
    .await
    .unwrap();
    println!(
        "PostgreSQL {version}: numbered026 applied twice; legacy visual+reference unchanged; generated PNG committed and pinned learner/results archive returned identical bytes; repeated completion creates no assets/model call; SQL rollback compensates new PNGs and preserves committed assets"
    );
    store.db.close().await;
}

#[tokio::test]
async fn generated_visual_upload_failure_compensates_prior_png_and_retains_source() {
    let fixture = queued_visual(false, 2, false).await;
    let before = fixture.fsm.blob_count();
    fixture
        .fsm
        .fail_put_at
        .store(fixture.fsm.put_count() + 2, Ordering::SeqCst);
    assert!(
        generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
            .await
            .is_err()
    );
    assert_eq!(fixture.fsm.blob_count(), before);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_visuals")
            .fetch_one(&fixture.store.db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_versions")
            .fetch_one(&fixture.store.db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sources WHERE status='ready'")
            .fetch_one(&fixture.store.db)
            .await
            .unwrap(),
        1
    );
}

async fn queued_grounded_report(change: Option<bool>) -> QueuedVisual {
    use certifications_api::dal::reports::{ReportSourceField, ReportVisualContext};
    let mut store = Store::fixture().await;
    let reports=Arc::new(MockReportSource {
        visual_context:Mutex::new(Some(ReportVisualContext {
            fields: vec![ReportSourceField{name:"month".into(),label:"Month".into(),field_type:"string".into(),role:"dimension".into(),unit:None,decimals:None,missing_means:"no_data".into(),denominator_field:None,denominator_text:None},ReportSourceField{name:"revenue".into(),label:"Revenue".into(),field_type:"number".into(),role:"measure".into(),unit:Some("USD".into()),decimals:Some(0),missing_means:"no_data".into(),denominator_field:None,denominator_text:None}],
            title:"Revenue".into(),description:"Selected months".into(),equation:Some("sum(amount)".into()),language:"en".into(),applied_filters:json!({}),visual:Some(json!({"visual":"bar","mapping":{"category":["month"],"value":["revenue"]}})),
        })),
        restricted:AtomicBool::new(true),accessible:AtomicBool::new(true),
        bytes:Mutex::new(serde_json::to_vec(&json!([{"month":"January","revenue":100},{"month":"February","revenue":250},{"month":"March","revenue":150}])).unwrap()),fetch_gate:Mutex::new(None),
    });
    let cortex = Arc::new(VisualCortex {
        calls: AtomicUsize::new(0),
        invent_reference: false,
        report_change: change.map(|change| (reports.clone(), change)),
    });
    let fsm = MemoryFsm::opaque();
    store.cortex = cortex.clone();
    store.reports = reports;
    store.fsm = fsm.clone();
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (status, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Isolated restricted grounded report"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let study = study["id"].as_str().unwrap().to_string();
    let (status, source) = call(
        &app,
        "POST",
        &format!("/studies/{study}/sources"),
        Some("u1"),
        Some(json!({"kind":"report","filename":"Revenue","external_ref":"proj/rep/data"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{source}");
    let source = source["id"].as_str().unwrap().to_string();
    let (status, job) = call(
        &app,
        "POST",
        &format!("/studies/{study}/generations"),
        Some("u1"),
        Some(json!({"language":"en","count":1,"idempotency_key":"isolated-report-visual"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{job}");
    let job = job["id"].as_str().unwrap().to_string();
    QueuedVisual {
        store,
        app,
        cortex,
        fsm,
        study,
        source,
        job,
    }
}
#[tokio::test]
async fn report_generated_visual_keeps_private_provenance_and_cannot_publish() {
    let fixture = queued_grounded_report(None).await;
    let done = generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
        .await
        .unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM question_visual_report_sources WHERE source_external_ref='proj/rep/data'"
        )
        .fetch_one(&fixture.store.db)
        .await
        .unwrap(),
        1
    );
    let version: String = sqlx::query_scalar("SELECT active_version_id FROM quizzes WHERE id=$1")
        .bind(done.quiz_id.unwrap())
        .fetch_one(&fixture.store.db)
        .await
        .unwrap();
    let (status, body) = call(
        &fixture.app,
        "POST",
        &format!("/studies/{}/publication", fixture.study),
        Some("u1"),
        Some(json!({"title":"Must remain private","tags":[],"expected_quiz_version_id":version})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["error"], "restricted_report_source");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT visibility FROM quizzes")
            .fetch_one(&fixture.store.db)
            .await
            .unwrap(),
        "private"
    );
}
#[tokio::test]
async fn report_revoke_or_material_meaning_change_during_cortex_prevents_png_persistence() {
    for revoke in [true, false] {
        let fixture = queued_grounded_report(Some(revoke)).await;
        let error = generations::process_job(&fixture.store, &visual_caller(), &fixture.job)
            .await
            .unwrap_err();
        assert!(error.1.starts_with("source_integrity_failed"), "{error:?}");
        assert_eq!(fixture.cortex.calls.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.fsm.put_count(), 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_visuals")
                .fetch_one(&fixture.store.db)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM question_versions")
                .fetch_one(&fixture.store.db)
                .await
                .unwrap(),
            0
        );
    }
}

struct VisualSpecStubCortex {
    questions: Vec<GeneratedQuestion>,
    mutate_on_correction: bool,
}

impl CortexClient for VisualSpecStubCortex {
    fn is_configured(&self) -> bool {
        true
    }
    fn generate_questions<'a>(
        &'a self,
        req: &'a GenerationRequest,
    ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
        Box::pin(async move {
            let sid = req.source_ids[0].clone();
            let questions = self
                .questions
                .iter()
                .cloned()
                .map(|mut q| {
                    q.source_id = sid.clone();
                    q
                })
                .collect();
            Ok(GenerationResult {
                output_error: None,
                questions,
                session_id: "vs-session".into(),
                output_id: "vs-output".into(),
                status: "done".into(),
            })
        })
    }
    fn correct_language<'a>(
        &'a self,
        _owner_id: &'a str,
        _language: &'a str,
        questions: &'a [GeneratedQuestion],
    ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
        Box::pin(async move {
            let corrected = questions
                .iter()
                .cloned()
                .map(|mut q| {
                    q.prompt = q.prompt.replace("细胞", "").trim().to_string();
                    if self.mutate_on_correction
                        && let Some(spec) = q.visual_spec.as_mut()
                    {
                        spec["rows"][0]["revenue"] = json!(999999);
                    }
                    q
                })
                .collect();
            Ok(GenerationResult {
                output_error: None,
                questions: corrected,
                session_id: "vs-corr-session".into(),
                output_id: "vs-corr-output".into(),
                status: "done".into(),
            })
        })
    }
    fn fetch_timing_averages<'a>(
        &'a self,
    ) -> BoxFuture<'a, CoreResult<Vec<certifications_api::dal::cortex::TimingAverage>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

async fn create_study_with_source(
    app: &Router,
    _store: &Store,
    user: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> String {
    let (st, study) = call(
        app,
        "POST",
        "/studies",
        Some(user),
        Some(json!({"title":"Visual Spec Study"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{study}");
    let study_id = study["id"].as_str().unwrap().to_string();
    let (st, upload) = call_multipart_source(
        app,
        &format!("/studies/{study_id}/sources"),
        user,
        "vs-boundary",
        filename,
        mime,
        bytes,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{upload}");
    study_id
}

#[tokio::test]
async fn generated_visual_spec_persists_degrades_gracefully_and_reaches_preview_attempt_and_results()
{
    let mut store = Store::fixture().await;
    let valid_spec = json!({
        "visual": "hbar",
        "title": "Quarterly revenue by region",
        "fields": [
            {"name": "region", "label": "Region", "type": "string", "role": "dimension"},
            {"name": "revenue", "label": "Revenue", "type": "float", "role": "measure", "unit": "USD"}
        ],
        "rows": [
            {"region": "North", "revenue": "$120,000"},
            {"region": "South", "revenue": "R$ 5,400.50"}
        ],
        "mapping": {"category": ["region"], "value": ["revenue"]}
    });
    let invalid_ungrounded_spec = json!({
        "visual": "bar",
        "title": "Fabricated numbers",
        "fields": [
            {"name": "region", "label": "Region", "type": "string", "role": "dimension"},
            {"name": "revenue", "label": "Revenue", "type": "float", "role": "measure"}
        ],
        "rows": [
            {"region": "North", "revenue": 999999},
            {"region": "South", "revenue": 888888}
        ],
        "mapping": {"category": ["region"], "value": ["revenue"]}
    });
    store.cortex = Arc::new(VisualSpecStubCortex {
        questions: vec![
            GeneratedQuestion {
                prompt: "Which region has higher revenue?".into(),
                alternatives: vec![
                    GeneratedAlternative {
                        id: "a".into(),
                        text: "North".into(),
                    },
                    GeneratedAlternative {
                        id: "b".into(),
                        text: "South".into(),
                    },
                ],
                correct_id: "a".into(),
                explanation: "North recorded $120,000.".into(),
                source_id: String::new(),
                citation_ref: "Metrics table".into(),
                visual_refs: Vec::new(),
                visual_spec: Some(valid_spec),
            },
            GeneratedQuestion {
                prompt: "What was the North precision rate?".into(),
                alternatives: vec![
                    GeneratedAlternative {
                        id: "a".into(),
                        text: "98.5%".into(),
                    },
                    GeneratedAlternative {
                        id: "b".into(),
                        text: "50.0%".into(),
                    },
                ],
                correct_id: "a".into(),
                explanation: "North precision was 98.5%.".into(),
                source_id: String::new(),
                citation_ref: "Metrics table".into(),
                visual_refs: Vec::new(),
                visual_spec: Some(invalid_ungrounded_spec),
            },
        ],
        mutate_on_correction: false,
    });
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let study_id = create_study_with_source(
        &app,
        &store,
        "u1",
        "metrics.md",
        "text/markdown",
        b"# Quarterly Report\n\nNorth revenue was $120,000 with 98.5% precision. South revenue was R$ 5,400.50.",
    )
    .await;

    let (st, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"en","count":2,"idempotency_key":"vs-1"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{job}");
    let job_id = job["id"].as_str().unwrap();
    let done = generations::process_job(&store, &visual_caller(), job_id)
        .await
        .unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(done.saved_count, 2);

    let spec_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM question_version_visual_specs")
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(
        spec_rows, 1,
        "valid spec persisted and ungrounded spec degraded cleanly"
    );

    // 1. Preview exposes visual_spec on Q1 and omits it on Q2 without leaking answers.
    let (st, preview) = call(
        &app,
        "GET",
        &format!("/studies/{study_id}/questions?view=preview"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    let items = preview["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["visual_spec"]["visual"], "hbar");
    assert_eq!(items[0]["visual_spec"]["rows"][0]["revenue"], 120000.0);
    assert_eq!(items[0]["visual_spec"]["rows"][1]["revenue"], 5400.5);
    assert!(items[0].get("correct_id").is_none());
    assert!(items[1].get("visual_spec").is_none());

    // 2. Reveal + AuthorQuestion GET + PATCH edit preserves visual_spec on new version.
    let q1_id = items[0]["id"].as_str().unwrap();
    let q1_vid = items[0]["version_id"].as_str().unwrap();
    let (st, revealed) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions/{q1_id}/answer-reveal"),
        Some("u1"),
        Some(json!({"expected_version_id":q1_vid,"acknowledge_practice_only":true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{revealed}");
    assert_eq!(revealed["visual_spec"]["visual"], "hbar");
    let (st, full_q1) = call(
        &app,
        "GET",
        &format!("/studies/{study_id}/questions/{q1_id}"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(full_q1["visual_spec"]["rows"][0]["revenue"], 120000.0);
    let (st, edited) = call(
        &app,
        "PATCH",
        &format!("/studies/{study_id}/questions/{q1_id}"),
        Some("u1"),
        Some(json!({
            "expected_version_id": q1_vid,
            "prompt": "Which region reported higher quarterly revenue?"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{edited}");
    assert_eq!(edited["visual_spec"]["visual"], "hbar");

    // 3. Finalize, take attempt (TakingQuestion), submit, and review (ReviewedQuestion).
    let quiz_id = done.quiz_id.unwrap();
    let active_vid: String =
        sqlx::query_scalar("SELECT active_version_id FROM quizzes WHERE id = $1")
            .bind(&quiz_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/finalization"),
        Some("u1"),
        Some(json!({"expected_quiz_version_id": active_vid})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, attempt) = call(
        &app,
        "POST",
        &format!("/quizzes/{quiz_id}/attempts"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{attempt}");
    let attempt_id = attempt["id"].as_str().unwrap();
    assert_eq!(attempt["questions"][0]["visual_spec"]["visual"], "hbar");
    assert_eq!(
        attempt["questions"][0]["visual_spec"]["rows"][0]["revenue"],
        120000.0
    );
    assert!(attempt["questions"][0].get("correct_id").is_none());
    assert!(attempt["questions"][1].get("visual_spec").is_none());

    let (st, fetched_attempt) = call(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        fetched_attempt["questions"][0]["visual_spec"]["visual"],
        "hbar"
    );

    let (st, submitted) = call(
        &app,
        "POST",
        &format!("/attempts/{attempt_id}/submit"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{submitted}");
    assert_eq!(submitted["questions"][0]["visual_spec"]["visual"], "hbar");
    assert!(submitted["questions"][1].get("visual_spec").is_none());

    let (st, results) = call(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}/results"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(results["questions"][0]["visual_spec"]["visual"], "hbar");
    assert_eq!(
        results["questions"][0]["visual_spec"]["rows"][1]["revenue"],
        5400.5
    );
    assert!(results["questions"][1].get("visual_spec").is_none());
}

#[tokio::test]
async fn language_correction_enforces_visual_spec_invariance() {
    for mutate in [true, false] {
        let mut store = Store::fixture().await;
        let spec = json!({
            "visual": "bar",
            "title": "Quarterly revenue",
            "fields": [
                {"name": "region", "label": "Region", "type": "string", "role": "dimension"},
                {"name": "revenue", "label": "Revenue", "type": "float", "role": "measure"}
            ],
            "rows": [
                {"region": "North", "revenue": 120000},
                {"region": "South", "revenue": 5400.5}
            ],
            "mapping": {"category": ["region"], "value": ["revenue"]}
        });
        store.cortex = Arc::new(VisualSpecStubCortex {
            questions: vec![GeneratedQuestion {
                prompt: "Which region has higher revenue 细胞?".into(),
                alternatives: vec![
                    GeneratedAlternative {
                        id: "a".into(),
                        text: "North".into(),
                    },
                    GeneratedAlternative {
                        id: "b".into(),
                        text: "South".into(),
                    },
                ],
                correct_id: "a".into(),
                explanation: "North is higher.".into(),
                source_id: String::new(),
                citation_ref: "Line 1".into(),
                visual_refs: Vec::new(),
                visual_spec: Some(spec),
            }],
            mutate_on_correction: mutate,
        });
        publish_question_schema(&store).await;
        let app = presentation::router(App {
            store: store.clone(),
            settings: test_settings(),
            quotas: QuotaCache::default(),
            signatures: Default::default(),
        });
        let study_id = create_study_with_source(
            &app,
            &store,
            "u1",
            "metrics.txt",
            "text/plain",
            b"North 120000 South 5400.5",
        )
        .await;
        let (st, job) = call(
            &app,
            "POST",
            &format!("/studies/{study_id}/generations"),
            Some("u1"),
            Some(json!({"language":"en","count":1,"idempotency_key":format!("corr-{mutate}")})),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        let job_id = job["id"].as_str().unwrap();
        let outcome = generations::process_job(&store, &visual_caller(), job_id).await;
        if mutate {
            let err = outcome.unwrap_err();
            assert!(err.1.starts_with("invalid_cortex_output"), "{err:?}");
        } else {
            let done = outcome.unwrap();
            assert_eq!(done.status, "completed");
            let spec_rows: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM question_version_visual_specs")
                    .fetch_one(&store.db)
                    .await
                    .unwrap();
            assert_eq!(spec_rows, 1);
        }
    }
}

#[tokio::test]
async fn omitted_visual_spec_synthesizes_from_csv_and_multi_table_markdown_and_sanitizes_internal_citations()
{
    let mut store = Store::fixture().await;
    let leaked_hash =
        "cert-visual-v1:fcabb5a5b42f7572f40c20fd84efa1d00aeb7b3245393e1b8b51d9c066723082";

    struct MultiSourceOmittedSpecCortex {
        leaked_hash: String,
    }
    impl CortexClient for MultiSourceOmittedSpecCortex {
        fn is_configured(&self) -> bool {
            true
        }
        fn generate_questions<'a>(
            &'a self,
            req: &'a GenerationRequest,
        ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
            Box::pin(async move {
                let csv_sid = req
                    .sources
                    .iter()
                    .find(|s| s.filename.ends_with(".csv"))
                    .unwrap()
                    .source_id
                    .clone();
                let md_sid = req
                    .sources
                    .iter()
                    .find(|s| s.filename.ends_with(".md"))
                    .unwrap()
                    .source_id
                    .clone();
                Ok(GenerationResult {
                    output_error: None,
                    questions: vec![
                        GeneratedQuestion {
                            prompt: "Qual foi o mês com a maior receita em mil reais conforme os dados fornecidos?".into(),
                            alternatives: vec![
                                GeneratedAlternative { id: "a".into(), text: "Janeiro".into() },
                                GeneratedAlternative { id: "b".into(), text: "Junho".into() },
                            ],
                            correct_id: "b".into(),
                            explanation: "Junho alcançou 190 mil reais.".into(),
                            source_id: csv_sid,
                            citation_ref: self.leaked_hash.clone(),
                            visual_refs: Vec::new(),
                            visual_spec: None,
                        },
                        GeneratedQuestion {
                            prompt: "Qual canal apresentou o maior SLA na tabela de atendimento?".into(),
                            alternatives: vec![
                                GeneratedAlternative { id: "a".into(), text: "Chat".into() },
                                GeneratedAlternative { id: "b".into(), text: "Telefone".into() },
                            ],
                            correct_id: "a".into(),
                            explanation: "Chat registrou 98.5%.".into(),
                            source_id: md_sid,
                            citation_ref: self.leaked_hash.clone(),
                            visual_refs: Vec::new(),
                            visual_spec: None,
                        },
                    ],
                    session_id: "fallback-s".into(),
                    output_id: "fallback-o".into(),
                    status: "done".into(),
                })
            })
        }
        fn correct_language<'a>(
            &'a self,
            _owner_id: &'a str,
            _language: &'a str,
            _questions: &'a [GeneratedQuestion],
        ) -> BoxFuture<'a, CoreResult<GenerationResult>> {
            Box::pin(async { Err(certifications_api::core::Error::unavailable()) })
        }
        fn fetch_timing_averages<'a>(
            &'a self,
        ) -> BoxFuture<'a, CoreResult<Vec<certifications_api::dal::cortex::TimingAverage>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    store.cortex = Arc::new(MultiSourceOmittedSpecCortex {
        leaked_hash: leaked_hash.into(),
    });
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        Some("u1"),
        Some(json!({"title":"Indicadores Reais"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let study_id = study["id"].as_str().unwrap();

    let csv_bytes = b"M\xc3\xaas,Receita (R$ mil),Clientes,Margem (%)\nJaneiro,120,450,22.5%\nFevereiro,135,480,23.1%\nMar\xc3\xa7o,150,510,24.0%\nAbril,142,495,22.8%\nMaio,168,540,25.4%\nJunho,190,600,26.2%\n";
    let md_bytes = b"# Desempenho Regional\n\n## Receita por Regi\xc3\xa3o\n\n| Regi\xc3\xa3o | Receita (R$ mil) |\n| --- | ---: |\n| Norte | 120 |\n| Sul | 240 |\n\n## SLA por Canal\n\n| Canal | SLA (%) |\n| --- | ---: |\n| Chat | 98.5% |\n| Email | 94.0% |\n| Telefone | 91.2% |\n";

    let (st, _) = call_multipart_source(
        &app,
        &format!("/studies/{study_id}/sources"),
        "u1",
        "b-csv",
        "indicadores_mensais.csv",
        "text/csv",
        csv_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = call_multipart_source(
        &app,
        &format!("/studies/{study_id}/sources"),
        "u1",
        "b-md",
        "desempenho_regional.md",
        "text/markdown",
        md_bytes,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, job) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/generations"),
        Some("u1"),
        Some(json!({"language":"pt-BR","count":2,"idempotency_key":"fallback-synth-1"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let done = generations::process_job(&store, &visual_caller(), job["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(done.saved_count, 2);

    let (st, preview) = call(
        &app,
        "GET",
        &format!("/studies/{study_id}/questions?view=preview"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let items = preview["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["visual_spec"]["visual"], "line");
    assert_eq!(items[0]["visual_spec"]["rows"].as_array().unwrap().len(), 6);
    assert_eq!(items[1]["visual_spec"]["visual"], "hbar");
    assert_eq!(items[1]["visual_spec"]["title"], "SLA por Canal");
    assert_eq!(items[1]["visual_spec"]["rows"].as_array().unwrap().len(), 3);

    // Finalize, take, submit, and verify Review Results have visual_spec and sanitized citations.
    let quiz_id = done.quiz_id.unwrap();
    let active_vid: String =
        sqlx::query_scalar("SELECT active_version_id FROM quizzes WHERE id = $1")
            .bind(&quiz_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/finalization"),
        Some("u1"),
        Some(json!({"expected_quiz_version_id": active_vid})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, attempt) = call(
        &app,
        "POST",
        &format!("/quizzes/{quiz_id}/attempts"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(attempt["questions"][0]["visual_spec"]["visual"], "line");
    assert_eq!(attempt["questions"][1]["visual_spec"]["visual"], "hbar");

    let attempt_id = attempt["id"].as_str().unwrap();
    let (st, results) = call(
        &app,
        "POST",
        &format!("/attempts/{attempt_id}/submit"),
        Some("u1"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(results["questions"][0]["visual_spec"]["visual"], "line");
    assert_eq!(results["questions"][1]["visual_spec"]["visual"], "hbar");
    assert_eq!(
        results["questions"][0]["citation_ref"],
        "indicadores_mensais.csv"
    );
    assert_eq!(
        results["questions"][1]["citation_ref"],
        "desempenho_regional.md"
    );
    let stored_citations: Vec<String> =
        sqlx::query_scalar("SELECT page_or_offset FROM question_citations")
            .fetch_all(&store.db)
            .await
            .unwrap();
    assert!(
        stored_citations
            .iter()
            .all(|c| !c.contains("cert-visual-")),
        "internal visual hash must never persist in question_citations: {stored_citations:?}"
    );
}
