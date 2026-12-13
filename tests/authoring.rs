use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode},
};
use certifications_api::{
    core::{Error as CoreError, Result as CoreResult, Settings},
    dal::{
        Store,
        documents::Documents,
        fsm::MemoryFsm,
        reports::{
            BoxFuture, CreateRenderJobInput, ReadableReportDataset, RenderJobDescriptor,
            RenderedVisual, ReportDatasetMaterial, ReportPickerItem, ReportsClient,
        },
        schemas::{self, DraftSchema, SchemaField},
    },
    domain::{
        App,
        generations::{QUESTION_SCHEMA_NAME, QUESTION_SCHEMA_VERSION},
        quotas::QuotaCache,
    },
    presentation,
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

struct MockReports;

#[derive(Clone, Default)]
struct CouchTombstoneFixture {
    documents: Arc<Mutex<std::collections::HashMap<String, Value>>>,
    tombstones: Arc<Mutex<std::collections::HashMap<String, Value>>>,
    delete_count: Arc<AtomicUsize>,
    fail_delete_ack: Arc<std::sync::atomic::AtomicBool>,
    fail_get: Arc<std::sync::atomic::AtomicBool>,
}

async fn couch_fixture_put(
    State(couch): State<CouchTombstoneFixture>,
    Path((_database, doc_id)): Path<(String, String)>,
    Json(mut body): Json<Value>,
) -> StatusCode {
    if couch.documents.lock().unwrap().contains_key(&doc_id)
        || couch.tombstones.lock().unwrap().contains_key(&doc_id)
    {
        return StatusCode::CONFLICT;
    }
    body["_id"] = json!(doc_id);
    body["_rev"] = json!("1-created");
    couch.documents.lock().unwrap().insert(doc_id, body);
    StatusCode::CREATED
}

async fn couch_fixture_get(
    State(couch): State<CouchTombstoneFixture>,
    Path((_database, doc_id)): Path<(String, String)>,
) -> (StatusCode, Json<Value>) {
    if couch.fail_get.load(Ordering::SeqCst) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"fixture_unavailable"})),
        );
    }
    if let Some(body) = couch.documents.lock().unwrap().get(&doc_id).cloned() {
        return (StatusCode::OK, Json(body));
    }
    if couch.tombstones.lock().unwrap().contains_key(&doc_id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"not_found","reason":"deleted","id":doc_id})),
        );
    }
    (StatusCode::NOT_FOUND, Json(json!({"error":"not_found"})))
}

async fn couch_fixture_delete(
    State(couch): State<CouchTombstoneFixture>,
    Path((_database, doc_id)): Path<(String, String)>,
) -> StatusCode {
    let Some(mut body) = couch.documents.lock().unwrap().remove(&doc_id) else {
        return StatusCode::NOT_FOUND;
    };
    body["_rev"] = json!("2-deleted");
    body["_deleted"] = json!(true);
    couch.tombstones.lock().unwrap().insert(doc_id, body);
    couch.delete_count.fetch_add(1, Ordering::SeqCst);
    if couch.fail_delete_ack.load(Ordering::SeqCst) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    }
}

impl ReportsClient for MockReports {
    fn list_readable_reports<'a>(
        &'a self,
        _user_id: &'a str,
        _project: Option<&'a str>,
    ) -> BoxFuture<'a, CoreResult<Vec<ReportPickerItem>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn check_report_access<'a>(
        &'a self,
        _user_id: &'a str,
        _project: &'a str,
        _report: &'a str,
    ) -> BoxFuture<'a, CoreResult<ReportPickerItem>> {
        Box::pin(async {
            Ok(ReportPickerItem {
                project: "p".into(),
                report: "r".into(),
                title: "Fixture".into(),
                is_restricted: false,
            })
        })
    }
    fn list_readable_datasets<'a>(
        &'a self,
        _user_id: &'a str,
        _project: &'a str,
        _report: &'a str,
    ) -> BoxFuture<'a, CoreResult<Vec<ReadableReportDataset>>> {
        Box::pin(async { Err(CoreError::missing()) })
    }
    fn fetch_report_dataset<'a>(
        &'a self,
        _user_id: &'a str,
        _project: &'a str,
        _report: &'a str,
        _dataset: &'a str,
    ) -> BoxFuture<'a, CoreResult<ReportDatasetMaterial>> {
        Box::pin(async {
            Ok(ReportDatasetMaterial {
                visual_context: None,
                bytes: b"[]".to_vec(),
                is_restricted: false,
                row_count: 1,
                lineage: certifications_api::dal::reports::ReportLineage {
                    calculation_id: "fixture".into(),
                    calculation_version: 1,
                    inputs: vec![],
                    source_watermark: Default::default(),
                    filters: json!({}),
                    calculated_at: "2026-12-12T00:00:00Z".into(),
                },
                lineage_sha256: "fixture".into(),
            })
        })
    }
    fn render_question_visual<'a>(
        &'a self,
        _user_id: &'a str,
        _prompt: &'a str,
        _visual_spec: &'a Value,
    ) -> BoxFuture<'a, CoreResult<RenderedVisual>> {
        Box::pin(async {
            Ok(RenderedVisual {
                bytes: b"PNG_VISUAL_BYTES".to_vec(),
                mime_type: "image/png".into(),
            })
        })
    }
    fn create_render_job<'a>(
        &'a self,
        _user_id: &'a str,
        input: &'a CreateRenderJobInput,
    ) -> BoxFuture<'a, CoreResult<certifications_api::dal::reports::CreateRenderJobOutcome>> {
        let desc = RenderJobDescriptor {
            job_id: format!("test-render-job-{}", certifications_api::dal::new_id()),
            template_id: input.template_id.clone(),
            template_version: input.template_version,
            mapping: input.mapping.clone(),
            config: input.config.clone(),
            rows: vec![json!({"label":"A","val":10})],
            fields: vec![
                json!({"name":"label","label":"Label","type":"string","role":"dimension","missing_means":"no_data"}),
                json!({"name":"val","label":"Value","type":"float","role":"measure","missing_means":"no_data"}),
            ],
            width: input.width,
            height: input.height,
            scale: input.scale,
            expires_at: certifications_api::core::now() + 600,
        };
        Box::pin(async move {
            Ok(certifications_api::dal::reports::CreateRenderJobOutcome::Created(desc))
        })
    }
    fn get_render_job<'a>(
        &'a self,
        _user_id: &'a str,
        job_id: &'a str,
    ) -> BoxFuture<'a, CoreResult<RenderJobDescriptor>> {
        Box::pin(async move {
            Ok(RenderJobDescriptor {
                job_id: job_id.into(),
                template_id: "chart_template".into(),
                template_version: 1,
                mapping: Default::default(),
                config: json!({}),
                rows: vec![json!({"label":"A","val":10})],
                fields: vec![
                    json!({"name":"label","label":"Label","type":"string","role":"dimension","missing_means":"no_data"}),
                    json!({"name":"val","label":"Value","type":"float","role":"measure","missing_means":"no_data"}),
                ],
                width: 800,
                height: 480,
                scale: 2,
                expires_at: certifications_api::core::now() + 600,
            })
        })
    }
    fn delete_render_job<'a>(
        &'a self,
        _user_id: &'a str,
        _job_id: &'a str,
        _confirmed: bool,
    ) -> BoxFuture<'a, CoreResult<()>> {
        Box::pin(async { Ok(()) })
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

async fn setup_app() -> (Router, Store, Arc<MemoryFsm>) {
    setup_app_with_reports(Arc::new(MockReports)).await
}
async fn setup_app_with_reports(
    reports: Arc<dyn ReportsClient>,
) -> (Router, Store, Arc<MemoryFsm>) {
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::opaque();
    store.fsm = fsm.clone();
    store.reports = reports;
    publish_question_schema(&store).await;

    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    (app, store, fsm)
}

async fn attach_render_source(store: &Store, study_id: &str) {
    sqlx::query("INSERT INTO sources(id,owner_id,study_id,filename,mime_type,size_bytes,source_kind,status,selection_kind,selection_spec,is_restricted,external_ref,created_at,updated_at) SELECT $1,owner_id,id,'Dataset','text/plain',0,'report','ready','all','',0,'p/r/d',1,1 FROM studies WHERE id=$2")
        .bind(certifications_api::dal::new_id()).bind(study_id).execute(&store.db).await.unwrap();
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    user: &str,
    level: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-uuid", user);
    if let Some(l) = level {
        req = req.header("x-access-level", l);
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

async fn call_raw(
    app: &Router,
    method: &str,
    uri: &str,
    user: &str,
    level: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-uuid", user);
    if let Some(l) = level {
        req = req.header("x-access-level", l);
    }
    let resp = app
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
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

fn to_base64_str(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = if chunk.len() > 1 {
            chunk[1] as usize
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            chunk[2] as usize
        } else {
            0
        };
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 3) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 15) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn make_test_png(width: u32, height: u32) -> String {
    let img = image::RgbaImage::new(width, height);
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .unwrap();
    to_base64_str(&bytes)
}

fn make_colored_test_png(width: u32, height: u32, color: [u8; 4]) -> String {
    let img = image::RgbaImage::from_pixel(width, height, image::Rgba(color));
    let mut bytes = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
    )
    .unwrap();
    to_base64_str(&bytes)
}

#[tokio::test]
async fn manual_authoring_edit_delete_visual_and_origin_guards() {
    let (app, store, fsm) = setup_app().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "author-1",
        None,
        Some(json!({ "title": "Authoring Study" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid).await;

    // Ordinary caller cannot supply origin in payload.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-1",
        None,
        Some(json!({
            "language": "en",
            "prompt": "What is 2+2?",
            "alternatives": [
                { "id": "a", "text": "4" },
                { "id": "b", "text": "5" }
            ],
            "correct_id": "a",
            "explanation": "Basic arithmetic",
            "origin": "generated_with_cortex"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Valid manual creation sets supplied_by_creator.
    let (st, q) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-1",
        None,
        Some(json!({
            "language": "en",
            "prompt": "What is 2+2?",
            "alternatives": [
                { "id": "a", "text": "4" },
                { "id": "b", "text": "5" }
            ],
            "correct_id": "a",
            "explanation": "Basic arithmetic"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(q["origin"], "supplied_by_creator");
    let qid = q["id"].as_str().unwrap().to_string();

    // Edit creates version 2 and keeps origin.
    let (st, q_v2) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-1",
        None,
        Some(json!({
            "explanation": "Updated arithmetic explanation",
            "correct_id": "a"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q_v2["version_num"], 2);
    assert_eq!(q_v2["origin"], "supplied_by_creator");

    // Legacy direct visual endpoint is rejected with 422.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visual"),
        "author-1",
        None,
        Some(json!({ "visual_spec": { "chart": "bar" } })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Reject caller rows and unrelated dataset locators before Reports.
    let request = json!({"template_id":"chart_template","template_version":1,"mapping":{},"config":{},"source":{"project":"p","report":"r","dataset":"unrelated"}});
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
            "author-1",
            None,
            Some(request.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut arbitrary = request;
    arbitrary["source"]["dataset"] = json!("d");
    arbitrary["rows"] = json!([{"unauthorized":1}]);
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
            "author-1",
            None,
            Some(arbitrary)
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // Stage 1: Prepare visual render job through Reports descriptor API.
    let (st, prep) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
        "author-1",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": { "x": ["label"], "y": ["val"] },
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(prep["question_id"], qid);
    let qv_id = prep["question_version_id"].as_str().unwrap().to_string();
    assert_eq!(qv_id, q_v2["version_id"].as_str().unwrap());
    let job_id = prep["render_job"]["job_id"].as_str().unwrap().to_string();
    let old_quiz_id: String = sqlx::query_scalar("SELECT quiz_id FROM studies WHERE id = $1")
        .bind(&sid)
        .fetch_one(&store.db)
        .await
        .unwrap();
    let (st, _) = call(
        &app,
        "POST",
        &format!("/quizzes/{old_quiz_id}/attempts"),
        "author-1",
        None,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::CONFLICT,
        "Drafts cannot be taken before explicit finalization"
    );

    // Stage 2a: Decoded dimension mismatch rejected with 422 (100x100 vs expected 1600x960).
    let bad_png = make_test_png(100, 100);
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-1",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": bad_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Stage 2b: Valid PNG upload persists to FSM and records in question_visuals.
    let valid_png = make_test_png(1600, 960);
    let (st, vis) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-1",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let vis_id = vis["id"].as_str().unwrap().to_string();
    assert_eq!(vis["prepared_question_version_id"], qv_id);
    let result_qv_id = vis["result_question_version_id"]
        .as_str()
        .unwrap()
        .to_string();
    let reserved_receipt = sqlx::query("SELECT operation_fingerprint, result_question_version_id, result_quiz_version_id, result_document_id, result_fsm_ref_key FROM question_visual_jobs WHERE render_job_id = $1")
        .bind(&job_id).fetch_one(&store.db).await.unwrap();
    assert!(
        !reserved_receipt
            .get::<String, _>("operation_fingerprint")
            .is_empty()
    );
    assert_eq!(
        reserved_receipt.get::<String, _>("result_question_version_id"),
        result_qv_id
    );
    assert_eq!(
        reserved_receipt.get::<String, _>("result_quiz_version_id"),
        vis["result_quiz_version_id"]
    );
    let fsm_ref: String = sqlx::query_scalar("SELECT fsm_ref FROM question_visuals WHERE id = $1")
        .bind(&vis_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    let result_doc_id: String =
        sqlx::query_scalar("SELECT couch_doc_id FROM question_versions WHERE id = $1")
            .bind(&result_qv_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    assert_eq!(
        reserved_receipt.get::<String, _>("result_document_id"),
        result_doc_id
    );
    assert_eq!(
        reserved_receipt.get::<String, _>("result_fsm_ref_key"),
        fsm_ref
    );
    assert!(fsm.has_blob(&fsm_ref));

    // Stage 2c: Idempotent replay returns same visual descriptor.
    let (st, vis_retry) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-1",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(vis_retry["id"], vis_id);
    assert_eq!(vis_retry["result_question_version_id"], result_qv_id);
    assert!(vis_retry.get("fsm_ref").is_none());

    // Stage 3a: Author reads visual preview bytes.
    let (st, headers, body_bytes) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/questions/{qid}/visuals/{vis_id}"),
        "author-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(headers.get("content-type").unwrap(), "image/png");
    assert_eq!(headers.get("cache-control").unwrap(), "no-store");
    assert!(!body_bytes.is_empty());
    // Stage 3b: Unauthorized caller receives FORBIDDEN.
    let (st, _, _) = call_raw(
        &app,
        "GET",
        &format!("/studies/{sid}/questions/{qid}/visuals/{vis_id}"),
        "author-2",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // The upload publishes a successor question document and leaves the prepared version unchanged.
    let old_doc_id: String =
        sqlx::query_scalar("SELECT couch_doc_id FROM question_versions WHERE id = $1")
            .bind(&qv_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let old_doc = store.docs.get(&old_doc_id).await.unwrap();
    assert_eq!(old_doc["visual_ids"], json!([]));
    let result_doc_id: String =
        sqlx::query_scalar("SELECT couch_doc_id FROM question_versions WHERE id = $1")
            .bind(&result_qv_id)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let result_doc = store.docs.get(&result_doc_id).await.unwrap();
    assert_eq!(result_doc["visual_ids"], json!([vis_id]));
    let visual_ref_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM question_version_visual_refs WHERE question_version_id = $1 AND visual_id = $2",
    )
    .bind(&result_qv_id)
    .bind(&vis_id)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(visual_ref_count, 1);
    assert!(
        sqlx::query("DELETE FROM question_visuals WHERE id = $1")
            .bind(&vis_id)
            .execute(&store.db)
            .await
            .is_err()
    );

    // A later text edit carries the exact visual reference into a new immutable version.
    let (st, _) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-1",
        None,
        Some(json!({"prompt": "Edited after image publication"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let latest_qv: String = sqlx::query_scalar(
        "SELECT question_version_id FROM quiz_version_questions WHERE quiz_version_id = (SELECT active_version_id FROM quizzes WHERE id = (SELECT quiz_id FROM studies WHERE id = $1)) AND question_version_id <> $2 ORDER BY position LIMIT 1",
    )
    .bind(&sid).bind(&result_qv_id).fetch_one(&store.db).await.unwrap();
    let latest_doc_id: String =
        sqlx::query_scalar("SELECT couch_doc_id FROM question_versions WHERE id = $1")
            .bind(&latest_qv)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let latest_doc = store.docs.get(&latest_doc_id).await.unwrap();
    assert_eq!(latest_doc["visual_ids"], json!([vis_id]));

    // A lost success response can replay after local job deletion and a later text edit.
    sqlx::query("DELETE FROM question_visual_jobs WHERE render_job_id = $1")
        .bind(&job_id)
        .execute(&store.db)
        .await
        .unwrap();
    let before_replay_qvs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM question_versions WHERE question_id = $1")
            .bind(&qid)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let before_replay_quiz_versions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quiz_versions WHERE quiz_id = (SELECT quiz_id FROM studies WHERE id = $1)")
        .bind(&sid).fetch_one(&store.db).await.unwrap();
    let puts_before_replay = fsm.put_count();
    let (st, replayed) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-1",
        None,
        Some(
            json!({"question_version_id": qv_id, "render_job_id": job_id, "png_base64": valid_png,
            "expected_width": 800, "expected_height": 480, "expected_scale": 2}),
        ),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(replayed["id"], vis_id);
    assert_eq!(replayed["result_question_version_id"], result_qv_id);
    assert_eq!(fsm.put_count(), puts_before_replay);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM question_versions WHERE question_id = $1"
        )
        .bind(&qid)
        .fetch_one(&store.db)
        .await
        .unwrap(),
        before_replay_qvs
    );
    assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM quiz_versions WHERE quiz_id = (SELECT quiz_id FROM studies WHERE id = $1)").bind(&sid).fetch_one(&store.db).await.unwrap(), before_replay_quiz_versions);

    // Finish once all accepted draft text/visual writes are complete.
    let (_, draft_detail) = call(
        &app,
        "GET",
        &format!("/studies/{sid}"),
        "author-1",
        None,
        None,
    )
    .await;
    let (status, finished) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/finalization"),
        "author-1",
        None,
        Some(json!({"expected_quiz_version_id":draft_detail["study"]["quiz_version_id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{finished}");
    // Attempts expose only safe visual metadata and use the exact pinned question version for PNG reads.
    let active_quiz_id: String = sqlx::query_scalar("SELECT quiz_id FROM studies WHERE id = $1")
        .bind(&sid)
        .fetch_one(&store.db)
        .await
        .unwrap();
    let (st, attempt) = call(
        &app,
        "POST",
        &format!("/quizzes/{active_quiz_id}/attempts"),
        "author-1",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let attempt_id = attempt["id"].as_str().unwrap();
    let (st, taking) = call(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}"),
        "author-1",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let pinned_qv = taking["questions"][0]["question_version_id"]
        .as_str()
        .unwrap();
    assert_eq!(taking["questions"][0]["visuals"][0]["id"], vis_id);
    assert!(taking["questions"][0].get("correct_id").is_none());
    assert!(taking["questions"][0].get("explanation").is_none());
    let attempt_visual_path =
        format!("/attempts/{attempt_id}/question_versions/{pinned_qv}/visuals/{vis_id}");
    let (st, headers, body_bytes) =
        call_raw(&app, "GET", &attempt_visual_path, "author-1", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(headers.get("cache-control").unwrap(), "private, no-store");
    assert!(!body_bytes.is_empty());
    let (st, _, _) = call_raw(&app, "GET", &attempt_visual_path, "author-2", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let stale_attempt_visual_path =
        format!("/attempts/{attempt_id}/question_versions/{result_qv_id}/visuals/{vis_id}");
    let (st, _, _) = call_raw(&app, "GET", &stale_attempt_visual_path, "author-1", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Conflict: Stale or mismatched question version ID is rejected with 409.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-1",
        None,
        Some(json!({
            "question_version_id": "stale-version-id",
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Conflict: Conflicting PNG payload for same render_job_id is rejected with 409.
    let conflicting_png = make_colored_test_png(1600, 960, [255, 0, 0, 255]);
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-1",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": conflicting_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Unprocessable: Unknown render job ID is rejected with 422.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-1",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": "unknown-nonexistent-job",
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Forbidden: Upload by non-owner is rejected with 403.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-2",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Quiz id for admin origin override.
    let quiz_id: String = sqlx::query_scalar("SELECT quiz_id FROM studies WHERE id = $1")
        .bind(&sid)
        .fetch_one(&store.db)
        .await
        .unwrap();

    // Non-admin cannot override quiz origin.
    let (st, _) = call(
        &app,
        "PATCH",
        &format!("/admin/quizzes/{quiz_id}/origin"),
        "author-1",
        Some("0"),
        Some(json!({ "origin": "generated_with_cortex" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Finalized quiz metadata cannot be changed even by this legacy admin operation.
    let (st, _) = call(
        &app,
        "PATCH",
        &format!("/admin/quizzes/{quiz_id}/origin"),
        "admin-1",
        Some("1"),
        Some(json!({ "origin": "generated_with_cortex", "apply_to_questions": true })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let row = sqlx::query("SELECT origin FROM quizzes WHERE id = $1")
        .bind(&quiz_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("origin"), "supplied_by_creator");

    // Removing membership from study quiz never deletes question_versions.
    let (st, _) = call(
        &app,
        "DELETE",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-1",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let ver_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM question_versions WHERE question_id = $1")
            .bind(&qid)
            .fetch_one(&store.db)
            .await
            .unwrap();
    assert_eq!(ver_count, 4);
}

#[tokio::test]
async fn csv_import_previews_and_never_silently_imports_invalid_rows() {
    let (app, store, _fsm) = setup_app().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "author-2",
        None,
        Some(json!({ "title": "CSV Study" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid).await;

    let mixed_csv = "\
language,prompt,option_a,option_b,option_c,option_d,correct_option,explanation,citation_ref
en,Capital of France?,Paris,Lyon,Nice,Marseille,a,Paris is the capital,p.1
en,Bad row missing correct,One,Two,,,z,Missing option z,p.2
";

    // Preview shows 1 valid and 1 invalid row, imports 0.
    let (st, preview) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/import"),
        "author-2",
        None,
        Some(json!({ "csv_text": mixed_csv, "confirm": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(preview["preview_only"], true);
    assert_eq!(preview["imported_count"], 0);
    assert_eq!(preview["valid_rows"].as_array().unwrap().len(), 1);
    assert_eq!(preview["invalid_rows"].as_array().unwrap().len(), 1);

    // Confirming while invalid rows exist is rejected (never silently drops invalid rows).
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/import"),
        "author-2",
        None,
        Some(json!({ "csv_text": mixed_csv, "confirm": true })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let clean_csv = "\
language,prompt,option_a,option_b,option_c,option_d,correct_option,explanation,citation_ref
en,Capital of France?,Paris,Lyon,Nice,Marseille,a,Paris is the capital,p.1
";
    let (st, imported) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/import"),
        "author-2",
        None,
        Some(json!({ "csv_text": clean_csv, "confirm": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(imported["preview_only"], false);
    assert_eq!(imported["imported_count"], 1);
    assert_eq!(imported["questions"][0]["origin"], "supplied_by_creator");
}

#[tokio::test]
async fn create_question_rejects_visual_spec_without_side_effects() {
    let (app, store, _) = setup_app().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "author-side-effects",
        None,
        Some(json!({ "title": "Side Effects Guard Study" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid).await;

    let q_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM questions")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let qv_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM question_versions")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let quiz_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quizzes")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let qver_count_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quiz_versions")
        .fetch_one(&store.db)
        .await
        .unwrap();

    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-side-effects",
        None,
        Some(json!({
            "prompt": "What is 2 + 2?",
            "alternatives": [
                { "id": "a", "text": "4" },
                { "id": "b", "text": "5" }
            ],
            "correct_id": "a",
            "explanation": "Basic math",
            "visual_spec": { "chart": "bar" }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let q_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM questions")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let qv_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM question_versions")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let quiz_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quizzes")
        .fetch_one(&store.db)
        .await
        .unwrap();
    let qver_count_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM quiz_versions")
        .fetch_one(&store.db)
        .await
        .unwrap();

    assert_eq!(q_count_before, q_count_after, "no question rows created");
    assert_eq!(
        qv_count_before, qv_count_after,
        "no question_version rows created"
    );
    assert_eq!(quiz_count_before, quiz_count_after, "no quiz rows created");
    assert_eq!(
        qver_count_before, qver_count_after,
        "no quiz_version rows created"
    );
}

#[tokio::test]
async fn test_schema_016_upgrade_preserves_historical_visuals_with_unknown_payload_sha256() {
    sqlx::any::install_default_drivers();
    let pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();

    // Run historical baseline migrations up to 004 (which has question_visuals without payload_sha256)
    for migration in &certifications_api::dal::SQLITE_MIGRATIONS[..4] {
        sqlx::raw_sql(migration).execute(&pool).await.unwrap();
    }

    // Insert baseline schema_version, question and question_version
    sqlx::query("INSERT INTO schema_versions(schema_name, version, status, description, created_at, published_at) VALUES('question', 1, 'published', '', 1, 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO questions(id, owner_id, origin, created_at) VALUES('q1', 'u1', 'supplied_by_creator', 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO question_versions(id, question_id, version_num, language, schema_name, schema_version, couch_doc_id, created_at) VALUES('qv1', 'q1', 1, 'en', 'question', 1, 'doc1', 1)")
        .execute(&pool)
        .await
        .unwrap();

    // Insert historical question_visual row without payload_sha256 column
    sqlx::query("INSERT INTO question_visuals(id, question_version_id, fsm_ref, mime_type, created_at) VALUES('vis-hist-1', 'qv1', 'visuals/qv1/blob1.png', 'image/png', 1000)")
        .execute(&pool)
        .await
        .unwrap();

    // Run remaining migrations up to 016
    for migration in &certifications_api::dal::SQLITE_MIGRATIONS[4..] {
        sqlx::raw_sql(migration).execute(&pool).await.unwrap();
    }

    // Verify existing row survived and payload_sha256 defaulted to 'unknown' (not empty SHA)
    let (id, payload_sha256, fsm_ref): (String, String, String) = sqlx::query_as(
        "SELECT id, payload_sha256, fsm_ref FROM question_visuals WHERE id = 'vis-hist-1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    assert_eq!(id, "vis-hist-1");
    assert_eq!(payload_sha256, "unknown");
    assert_eq!(fsm_ref, "visuals/qv1/blob1.png");
}

#[tokio::test]
async fn test_visual_publication_serialization_and_rejection() {
    let (app, store, _) = setup_app().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "author-pub-guard",
        None,
        Some(json!({ "title": "Publication Guard Study" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid).await;

    let (st, question) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-pub-guard",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Test publication lock",
            "alternatives": [
                { "id": "a", "text": "1" },
                { "id": "b", "text": "2" }
            ],
            "correct_id": "a",
            "explanation": "Exp"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = question["id"].as_str().unwrap().to_string();
    let qv_id = question["version_id"].as_str().unwrap().to_string();

    // Prepare visual job while private
    let (st, prep) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
        "author-pub-guard",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": {},
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let job_id = prep["render_job"]["job_id"].as_str().unwrap().to_string();

    // Publish the quiz directly
    sqlx::query("UPDATE quizzes SET visibility = 'public' WHERE study_id = $1")
        .bind(&sid)
        .execute(&store.db)
        .await
        .unwrap();

    // Stage 1 prepare visual job must fail with 409 quiz_already_published
    let (st, resp) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
        "author-pub-guard",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": {},
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("quiz_already_published")
    );

    // Stage 2 visual upload must also fail with 409 quiz_already_published
    let valid_png = make_test_png(1600, 960);
    let (st, resp) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-pub-guard",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(
        resp["error"]
            .as_str()
            .unwrap_or_default()
            .contains("quiz_already_published")
    );
}

#[tokio::test]
async fn test_visual_durable_identical_replay_without_active_job() {
    let (app, store, _) = setup_app().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "author-replay",
        None,
        Some(json!({ "title": "Replay Study" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid).await;

    let (st, question) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-replay",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Test replay",
            "alternatives": [
                { "id": "a", "text": "1" },
                { "id": "b", "text": "2" }
            ],
            "correct_id": "a",
            "explanation": "Exp"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = question["id"].as_str().unwrap().to_string();
    let qv_id = question["version_id"].as_str().unwrap().to_string();

    let (st, prep) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
        "author-replay",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": {},
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let job_id = prep["render_job"]["job_id"].as_str().unwrap().to_string();

    let valid_png = make_test_png(1600, 960);
    let (st, vis_first) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-replay",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let first_vis_id = vis_first["id"].as_str().unwrap().to_string();

    // Expire/delete temporary job record
    sqlx::query("DELETE FROM question_visual_jobs WHERE render_job_id = $1")
        .bind(&job_id)
        .execute(&store.db)
        .await
        .unwrap();

    // Replay identical upload: should succeed with existing visual receipt even without active job
    let (st, vis_replay) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-replay",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(vis_replay["id"], first_vis_id);
}

#[tokio::test]
async fn test_visual_fsm_compensation_outside_sql_transaction() {
    let (app, store, fsm) = setup_app().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "author-compensate",
        None,
        Some(json!({ "title": "Compensation Study" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid).await;

    let (st, question) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-compensate",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Test compensation",
            "alternatives": [
                { "id": "a", "text": "1" },
                { "id": "b", "text": "2" }
            ],
            "correct_id": "a",
            "explanation": "Exp"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = question["id"].as_str().unwrap().to_string();
    let qv_id = question["version_id"].as_str().unwrap().to_string();

    let (st, prep) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
        "author-compensate",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": {},
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let job_id = prep["render_job"]["job_id"].as_str().unwrap().to_string();

    let puts_before = fsm.put_count();
    let docs_before = certifications_api::dal::memory_docs(&store.docs)
        .unwrap()
        .len();

    // Create trigger that forces INSERT on question_visuals to fail
    sqlx::query("CREATE TRIGGER abort_qv_insert BEFORE INSERT ON question_visuals BEGIN SELECT RAISE(ABORT, 'forced insert failure'); END;")
        .execute(&store.db)
        .await
        .unwrap();

    // Force both compensations into the durable cleanup queue. A same-job
    // retry must be able to reuse these exact reserved resources safely.
    fsm.fail_delete.store(true, Ordering::SeqCst);
    certifications_api::dal::memory_docs(&store.docs)
        .unwrap()
        .fail_delete
        .store(true, Ordering::SeqCst);

    let valid_png = make_test_png(1600, 960);
    let (st, err_resp) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-compensate",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png.clone(),
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;

    // Must return 400 with sanitized message, not raw database error
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err_resp["error"], "visual_insert_failed");

    // Failed compensation remains pending rather than deleting a reserved key.
    let puts_after = fsm.put_count();
    assert_eq!(puts_after, puts_before + 1);
    assert_eq!(fsm.blob_count(), 1);
    assert_eq!(
        certifications_api::dal::memory_docs(&store.docs)
            .unwrap()
            .len(),
        docs_before + 1
    );
    let failed_assets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM question_visuals")
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(failed_assets, 0);

    // Drop trigger
    sqlx::query("DROP TRIGGER abort_qv_insert;")
        .execute(&store.db)
        .await
        .unwrap();

    fsm.fail_delete.store(false, Ordering::SeqCst);
    certifications_api::dal::memory_docs(&store.docs)
        .unwrap()
        .fail_delete
        .store(false, Ordering::SeqCst);
    let (retry_status, retry_receipt) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "author-compensate",
        None,
        Some(json!({
            "question_version_id": qv_id,
            "render_job_id": job_id,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(retry_status, StatusCode::CREATED);

    let cleanup_ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM cleanup_tasks WHERE status = 'pending' ORDER BY created_at, id",
    )
    .fetch_all(&store.db)
    .await
    .unwrap();
    assert_eq!(cleanup_ids.len(), 2);
    for cleanup_id in cleanup_ids {
        assert!(
            certifications_api::domain::cleanup::retry_one(&store, &cleanup_id)
                .await
                .unwrap()
        );
    }
    assert_eq!(fsm.blob_count(), 1);
    assert!(
        certifications_api::dal::memory_docs(&store.docs)
            .unwrap()
            .contains(
                sqlx::query_scalar::<_, String>(
                    "SELECT result_document_id FROM question_visual_jobs WHERE render_job_id = $1",
                )
                .bind(job_id)
                .fetch_one(&store.db)
                .await
                .unwrap()
                .as_str(),
            )
    );
    assert!(!retry_receipt["id"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn remote_couch_retry_preserves_reserved_document_until_expiry() {
    let couch = CouchTombstoneFixture::default();
    let couch_app = Router::new()
        .route(
            "/{database}/{doc_id}",
            axum::routing::put(couch_fixture_put)
                .get(couch_fixture_get)
                .delete(couch_fixture_delete),
        )
        .with_state(couch.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let couch_server = tokio::spawn(async move {
        axum::serve(listener, couch_app).await.unwrap();
    });

    let mut settings = test_settings();
    settings.couch_url = format!("http://{address}");
    let mut store = Store::fixture().await;
    let fsm = MemoryFsm::opaque();
    store.docs = Documents::remote(&settings, reqwest::Client::new());
    store.fsm = fsm.clone();
    store.reports = Arc::new(MockReports);
    publish_question_schema(&store).await;
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });

    let (status, study) = call(
        &app,
        "POST",
        "/studies",
        "couch-retry",
        None,
        Some(json!({"title":"Couch visual retry"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let study_id = study["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &study_id).await;
    let (status, question) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions"),
        "couch-retry",
        None,
        Some(json!({
            "language":"en",
            "prompt":"Couch retry question",
            "alternatives":[{"id":"a","text":"One"},{"id":"b","text":"Two"}],
            "correct_id":"a",
            "explanation":"Reason.",
            "citation_ref":""
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{question}");
    let question_id = question["id"].as_str().unwrap().to_string();
    let question_version_id = question["version_id"].as_str().unwrap().to_string();
    let (status, prepared) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions/{question_id}/visual_jobs"),
        "couch-retry",
        None,
        Some(json!({
            "template_id":"chart_template","template_version":1,"mapping":{},
            "config":{},"source":{"project":"p","report":"r","dataset":"d"},"width":800,"height":480,"scale":2,
            "ttl_seconds":600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let job_id = prepared["render_job"]["job_id"]
        .as_str()
        .unwrap()
        .to_string();
    let png = make_test_png(1600, 960);

    sqlx::query("CREATE TRIGGER abort_couch_retry BEFORE INSERT ON question_visuals BEGIN SELECT RAISE(ABORT, 'forced insert failure'); END;")
        .execute(&store.db)
        .await
        .unwrap();
    let upload = json!({
        "question_version_id":question_version_id,
        "render_job_id":job_id,
        "png_base64":png.clone(),
        "expected_width":800,"expected_height":480,"expected_scale":2
    });
    let (status, body) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions/{question_id}/visuals"),
        "couch-retry",
        None,
        Some(upload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "visual_insert_failed");

    let reserved_doc: String = sqlx::query_scalar(
        "SELECT result_document_id FROM question_visual_jobs WHERE render_job_id = $1",
    )
    .bind(&job_id)
    .fetch_one(&store.db)
    .await
    .unwrap();
    let cleanup_id: String = sqlx::query_scalar(
        "SELECT id FROM cleanup_tasks WHERE target_kind='couch_doc' AND target_ref=$1",
    )
    .bind(&reserved_doc)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert!(couch.documents.lock().unwrap().contains_key(&reserved_doc));
    assert_eq!(couch.delete_count.load(Ordering::SeqCst), 0);
    assert!(
        !certifications_api::domain::cleanup::retry_one(&store, &cleanup_id)
            .await
            .unwrap()
    );
    assert!(couch.documents.lock().unwrap().contains_key(&reserved_doc));
    let task_state: String = sqlx::query_scalar("SELECT status FROM cleanup_tasks WHERE id=$1")
        .bind(&cleanup_id)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(task_state, "pending");

    sqlx::query("DROP TRIGGER abort_couch_retry")
        .execute(&store.db)
        .await
        .unwrap();
    let (status, receipt) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions/{question_id}/visuals"),
        "couch-retry",
        None,
        Some(upload),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        receipt["result_question_version_id"],
        sqlx::query_scalar::<_, String>(
            "SELECT result_question_version_id FROM question_visual_jobs WHERE render_job_id=$1"
        )
        .bind(&job_id)
        .fetch_one(&store.db)
        .await
        .unwrap()
    );
    assert!(
        certifications_api::domain::cleanup::retry_one(&store, &cleanup_id)
            .await
            .unwrap()
    );
    assert_eq!(couch.delete_count.load(Ordering::SeqCst), 0);
    assert!(couch.documents.lock().unwrap().contains_key(&reserved_doc));

    // A separate failed reservation becomes nonretryable after its expiry.
    // Its queued cleanup now performs the real Couch DELETE/tombstone path.
    let (status, next_prepared) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions/{question_id}/visual_jobs"),
        "couch-retry",
        None,
        Some(json!({
            "template_id":"chart_template","template_version":1,"mapping":{},
            "config":{},"source":{"project":"p","report":"r","dataset":"d"},"width":800,"height":480,"scale":2,
            "ttl_seconds":600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let expired_job = next_prepared["render_job"]["job_id"].as_str().unwrap();
    let current_qv = next_prepared["question_version_id"].as_str().unwrap();
    sqlx::query("CREATE TRIGGER abort_couch_expired BEFORE INSERT ON question_visuals BEGIN SELECT RAISE(ABORT, 'forced insert failure'); END;")
        .execute(&store.db)
        .await
        .unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions/{question_id}/visuals"),
        "couch-retry",
        None,
        Some(json!({
            "question_version_id":current_qv,"render_job_id":expired_job,
            "png_base64":png,"expected_width":800,"expected_height":480,"expected_scale":2
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    sqlx::query("DROP TRIGGER abort_couch_expired")
        .execute(&store.db)
        .await
        .unwrap();
    let expired_doc: String = sqlx::query_scalar(
        "SELECT result_document_id FROM question_visual_jobs WHERE render_job_id=$1",
    )
    .bind(expired_job)
    .fetch_one(&store.db)
    .await
    .unwrap();
    let expired_cleanup: String = sqlx::query_scalar(
        "SELECT id FROM cleanup_tasks WHERE target_kind='couch_doc' AND target_ref=$1",
    )
    .bind(&expired_doc)
    .fetch_one(&store.db)
    .await
    .unwrap();
    sqlx::query("UPDATE question_visual_jobs SET expires_at=0 WHERE render_job_id=$1")
        .bind(expired_job)
        .execute(&store.db)
        .await
        .unwrap();
    couch.fail_delete_ack.store(true, Ordering::SeqCst);
    assert!(
        !certifications_api::domain::cleanup::retry_one(&store, &expired_cleanup)
            .await
            .unwrap()
    );
    assert_eq!(couch.delete_count.load(Ordering::SeqCst), 1);
    assert!(couch.tombstones.lock().unwrap().contains_key(&expired_doc));
    assert!(store.docs.get(&expired_doc).await.is_err());
    let task_state: String = sqlx::query_scalar("SELECT status FROM cleanup_tasks WHERE id=$1")
        .bind(&expired_cleanup)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(task_state, "failed");

    couch.fail_delete_ack.store(false, Ordering::SeqCst);
    couch.fail_get.store(true, Ordering::SeqCst);
    assert!(
        !certifications_api::domain::cleanup::retry_one(&store, &expired_cleanup)
            .await
            .unwrap()
    );
    assert_eq!(couch.delete_count.load(Ordering::SeqCst), 1);

    couch.fail_get.store(false, Ordering::SeqCst);
    assert!(
        certifications_api::domain::cleanup::retry_one(&store, &expired_cleanup)
            .await
            .unwrap()
    );
    assert_eq!(couch.delete_count.load(Ordering::SeqCst), 1);
    assert!(
        sqlx::query_scalar::<_, String>("SELECT id FROM cleanup_tasks WHERE id=$1")
            .bind(&expired_cleanup)
            .fetch_optional(&store.db)
            .await
            .unwrap()
            .is_none()
    );
    let mut tombstone_body = couch
        .tombstones
        .lock()
        .unwrap()
        .get(&expired_doc)
        .unwrap()
        .clone();
    tombstone_body.as_object_mut().unwrap().remove("_id");
    tombstone_body.as_object_mut().unwrap().remove("_rev");
    tombstone_body.as_object_mut().unwrap().remove("_deleted");
    assert!(
        store
            .docs
            .put_immutable(&expired_doc, &tombstone_body)
            .await
            .is_err()
    );
    couch_server.abort();
}

#[tokio::test]
async fn test_visual_replay_scoping_and_draft_expiry_regressions() {
    let (app, store, fsm) = setup_app().await;

    // 1. Setup Study A with Question A1 and Question A2
    let (st, study_a) = call(
        &app,
        "POST",
        "/studies",
        "author-a",
        None,
        Some(json!({ "title": "Study A" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid_a = study_a["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid_a).await;

    let (st, q_a1) = call(
        &app,
        "POST",
        &format!("/studies/{sid_a}/questions"),
        "author-a",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Q A1",
            "alternatives": [{ "id": "a", "text": "1" }, { "id": "b", "text": "2" }],
            "correct_id": "a",
            "explanation": "Exp"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid_a1 = q_a1["id"].as_str().unwrap().to_string();
    let qv_a1 = q_a1["version_id"].as_str().unwrap().to_string();

    let (st, q_a2) = call(
        &app,
        "POST",
        &format!("/studies/{sid_a}/questions"),
        "author-a",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Q A2",
            "alternatives": [{ "id": "a", "text": "1" }, { "id": "b", "text": "2" }],
            "correct_id": "a",
            "explanation": "Exp"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid_a2 = q_a2["id"].as_str().unwrap().to_string();

    // Prepare and upload visual for Question A1
    let (st, prep_a1) = call(
        &app,
        "POST",
        &format!("/studies/{sid_a}/questions/{qid_a1}/visual_jobs"),
        "author-a",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": {},
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let job_id_a1 = prep_a1["render_job"]["job_id"]
        .as_str()
        .unwrap()
        .to_string();

    let valid_png = make_test_png(1600, 960);
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid_a}/questions/{qid_a1}/visuals"),
        "author-a",
        None,
        Some(json!({
            "question_version_id": qv_a1,
            "render_job_id": job_id_a1,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // Negative Regression 1: Wrong question path (replaying A1 receipt on A2)
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid_a}/questions/{qid_a2}/visuals"),
        "author-a",
        None,
        Some(json!({
            "question_version_id": qv_a1,
            "render_job_id": job_id_a1,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert!(st == StatusCode::CONFLICT || st == StatusCode::NOT_FOUND);

    // Setup Study A2 (second study owned by Author A)
    let (st, study_a2) = call(
        &app,
        "POST",
        "/studies",
        "author-a",
        None,
        Some(json!({ "title": "Study A2" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid_a2 = study_a2["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid_a2).await;

    // Negative Regression 2: Wrong owned study (calling Study A2 with Question A1 and A1 receipt)
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid_a2}/questions/{qid_a1}/visuals"),
        "author-a",
        None,
        Some(json!({
            "question_version_id": qv_a1,
            "render_job_id": job_id_a1,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert!(st == StatusCode::NOT_FOUND || st == StatusCode::CONFLICT);

    // Setup Study B owned by User B with Question B
    let (st, study_b) = call(
        &app,
        "POST",
        "/studies",
        "author-b",
        None,
        Some(json!({ "title": "Study B" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid_b = study_b["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid_b).await;

    let (st, q_b) = call(
        &app,
        "POST",
        &format!("/studies/{sid_b}/questions"),
        "author-b",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Q B",
            "alternatives": [{ "id": "a", "text": "1" }, { "id": "b", "text": "2" }],
            "correct_id": "a",
            "explanation": "Exp"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid_b = q_b["id"].as_str().unwrap().to_string();

    // Negative Regression 3: B-study with A-receipt (User B attempts to replay User A's visual receipt)
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid_b}/questions/{qid_b}/visuals"),
        "author-b",
        None,
        Some(json!({
            "question_version_id": qv_a1,
            "render_job_id": job_id_a1,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert!(
        st == StatusCode::CONFLICT || st == StatusCode::FORBIDDEN || st == StatusCode::NOT_FOUND
    );

    // Negative Regression 4: Timestamp-expired draft
    let past_ts = chrono::Utc::now().timestamp() - 1000;
    sqlx::query("UPDATE studies SET status='draft', expires_at = $1 WHERE id = $2")
        .bind(past_ts)
        .bind(&sid_b)
        .execute(&store.db)
        .await
        .unwrap();

    // Prepare on expired draft must return 410 GONE
    let (st, exp_prep) = call(
        &app,
        "POST",
        &format!("/studies/{sid_b}/questions/{qid_b}/visual_jobs"),
        "author-b",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": {},
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::GONE);
    assert!(
        exp_prep["error"]
            .as_str()
            .unwrap_or_default()
            .contains("study_expired")
    );

    // Upload on expired draft must return 410 GONE
    let (st, exp_upload) = call(
        &app,
        "POST",
        &format!("/studies/{sid_b}/questions/{qid_b}/visuals"),
        "author-b",
        None,
        Some(json!({
            "question_version_id": "nonexistent_qv",
            "render_job_id": "new_job_id",
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::GONE);
    assert!(
        exp_upload["error"]
            .as_str()
            .unwrap_or_default()
            .contains("study_expired")
    );

    // Direct upload on timestamp-expired draft regression:
    // Setup Study C with Question C while draft is valid
    let (st, study_c) = call(
        &app,
        "POST",
        "/studies",
        "author-c",
        None,
        Some(json!({ "title": "Study C" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid_c = study_c["id"].as_str().unwrap().to_string();
    attach_render_source(&store, &sid_c).await;

    let (st, q_c) = call(
        &app,
        "POST",
        &format!("/studies/{sid_c}/questions"),
        "author-c",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Q C",
            "alternatives": [{ "id": "a", "text": "1" }, { "id": "b", "text": "2" }],
            "correct_id": "a",
            "explanation": "Exp"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid_c = q_c["id"].as_str().unwrap().to_string();
    let qv_c = q_c["version_id"].as_str().unwrap().to_string();

    // Prepare a valid visual job while Study C is valid draft
    let (st, prep_c) = call(
        &app,
        "POST",
        &format!("/studies/{sid_c}/questions/{qid_c}/visual_jobs"),
        "author-c",
        None,
        Some(json!({
            "template_id": "chart_template",
            "template_version": 1,
            "mapping": {},
            "config": {},
            "source": {"project":"p","report":"r","dataset":"d"},
            "width": 800,
            "height": 480,
            "scale": 2,
            "ttl_seconds": 600
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let job_id_c = prep_c["render_job"]["job_id"].as_str().unwrap().to_string();

    // Verify stored status is 'draft' before expiry mutation
    let status_before: String = sqlx::query_scalar("SELECT status FROM studies WHERE id = $1")
        .bind(&sid_c)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(status_before, "active");

    // Mutate expires_at to past while status is STILL draft
    sqlx::query("UPDATE studies SET status='draft', expires_at = $1 WHERE id = $2")
        .bind(past_ts)
        .bind(&sid_c)
        .execute(&store.db)
        .await
        .unwrap();

    let status_still_draft: String = sqlx::query_scalar("SELECT status FROM studies WHERE id = $1")
        .bind(&sid_c)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(status_still_draft, "draft");

    let fsm_blobs_before = fsm.blob_count();
    let fsm_puts_before = fsm.put_count();

    // Directly call upload without calling prepare after expiry
    let (st, direct_exp_upload) = call(
        &app,
        "POST",
        &format!("/studies/{sid_c}/questions/{qid_c}/visuals"),
        "author-c",
        None,
        Some(json!({
            "question_version_id": qv_c,
            "render_job_id": job_id_c,
            "png_base64": valid_png,
            "expected_width": 800,
            "expected_height": 480,
            "expected_scale": 2
        })),
    )
    .await;
    assert_eq!(st, StatusCode::GONE);
    assert!(
        direct_exp_upload["error"]
            .as_str()
            .unwrap_or_default()
            .contains("study_expired")
    );

    // Assert zero new FSM blobs created and zero attempted FSM puts
    assert_eq!(fsm.blob_count(), fsm_blobs_before);
    assert_eq!(fsm.put_count(), fsm_puts_before);

    // Assert status transitioned from 'draft' to 'expired' directly by upload
    let status_after: String = sqlx::query_scalar("SELECT status FROM studies WHERE id = $1")
        .bind(&sid_c)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(status_after, "expired");
}

#[tokio::test]
async fn source_recheck_blocks_first_png_persistence_but_keeps_completed_retry_after_job_deletion()
{
    use axum::http::HeaderMap;
    use std::sync::atomic::AtomicU16;
    #[derive(Clone)]
    struct Upstream {
        status: Arc<AtomicU16>,
        gets: Arc<AtomicUsize>,
        limited: Arc<std::sync::atomic::AtomicBool>,
    }
    fn descriptor(id: &str) -> Value {
        json!({"job_id":id,"template_id":"chart_template","template_version":1,"mapping":{},"config":{},"fields":[{"name":"value","label":"Value","type":"float","role":"measure","missing_means":"no_data"}],"rows":[{"value":1}],"width":800,"height":480,"scale":2,"expires_at":certifications_api::core::now()+600})
    }
    let state = Upstream {
        status: Arc::new(AtomicU16::new(200)),
        gets: Arc::new(AtomicUsize::new(0)),
        limited: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let create_state = state.clone();
    let get_state = state.clone();
    let delete_state = state.clone();
    let upstream = Router::new()
        .route(
            "/me/render_jobs",
            axum::routing::post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let state = create_state.clone();
                async move {
                    assert_eq!(headers["x-uuid"], "live-owner");
                    assert!(headers.get("x-reports-service-key").is_none());
                    assert!(body.get("rows").is_none());
                    assert!(body.get("originating_scope").is_none());
                    if state.limited.load(Ordering::SeqCst) {
                        return axum::response::Response::builder()
                            .status(429)
                            .header("retry-after", "60")
                            .body(Body::from("{}"))
                            .unwrap();
                    }
                    axum::response::Response::builder()
                        .status(201)
                        .header("content-type", "application/json")
                        .body(Body::from(descriptor("live-job").to_string()))
                        .unwrap()
                }
            }),
        )
        .route(
            "/me/render_jobs/{id}",
            axum::routing::get(move |headers: HeaderMap, Path(id): Path<String>| {
                let state = get_state.clone();
                async move {
                    assert_eq!(headers["x-uuid"], "live-owner");
                    state.gets.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::from_u16(state.status.load(Ordering::SeqCst)).unwrap(),
                        Json(descriptor(&id)),
                    )
                }
            })
            .delete(move || {
                let state = delete_state.clone();
                async move {
                    state.status.store(404, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let reports =
        certifications_api::dal::reports::HttpReports::client(&base, reqwest::Client::new());
    let (app, store, fsm) = setup_app_with_reports(reports).await;
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        "live-owner",
        None,
        Some(json!({"title":"Live source"})),
    )
    .await;
    let sid = study["id"].as_str().unwrap();
    attach_render_source(&store, sid).await;
    let (_,question)=call(&app,"POST",&format!("/studies/{sid}/questions"),"live-owner",None,Some(json!({"language":"en","prompt":"Q?","alternatives":[{"id":"a","text":"A"},{"id":"b","text":"B"}],"correct_id":"a","explanation":"Reason"}))).await;
    let qid = question["id"].as_str().unwrap();
    let version = question["version_id"].as_str().unwrap();
    let prepare = json!({"template_id":"chart_template","template_version":1,"mapping":{},"config":{},"source":{"project":"p","report":"r","dataset":"d"},"ttl_seconds":600});
    state.limited.store(true, Ordering::SeqCst);
    let response = app
        .clone()
        .oneshot(
            Request::post(format!("/studies/{sid}/questions/{qid}/visual_jobs"))
                .header("x-uuid", "live-owner")
                .header("content-type", "application/json")
                .body(Body::from(prepare.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["retry-after"], "60");
    state.limited.store(false, Ordering::SeqCst);
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{sid}/questions/{qid}/visual_jobs"),
            "live-owner",
            None,
            Some(prepare)
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let upload = json!({"question_version_id":version,"render_job_id":"live-job","png_base64":make_test_png(1600,960),"expected_width":800,"expected_height":480,"expected_scale":2});
    let docs = certifications_api::dal::memory_docs(&store.docs).unwrap();
    let before_docs = docs.len();
    let before_puts = fsm.put_count();
    for (upstream_status, expected) in [(403, 404), (404, 404), (409, 409)] {
        state.status.store(upstream_status, Ordering::SeqCst);
        assert_eq!(
            call(
                &app,
                "POST",
                &format!("/studies/{sid}/questions/{qid}/visuals"),
                "live-owner",
                None,
                Some(upload.clone())
            )
            .await
            .0
            .as_u16(),
            expected
        );
        assert_eq!(fsm.put_count(), before_puts);
        assert_eq!(docs.len(), before_docs);
    }
    state.status.store(200, Ordering::SeqCst);
    sqlx::query("UPDATE sources SET status='failed' WHERE study_id=$1 AND source_kind='report'")
        .bind(sid)
        .execute(&store.db)
        .await
        .unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{sid}/questions/{qid}/visuals"),
            "live-owner",
            None,
            Some(upload.clone())
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(fsm.put_count(), before_puts);
    assert_eq!(docs.len(), before_docs);
    sqlx::query("UPDATE sources SET status='ready' WHERE study_id=$1 AND source_kind='report'")
        .bind(sid)
        .execute(&store.db)
        .await
        .unwrap();
    let (status, first) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "live-owner",
        None,
        Some(upload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let gets = state.gets.load(Ordering::SeqCst);
    let puts = fsm.put_count();
    let doc_count = docs.len();
    assert_eq!(state.status.load(Ordering::SeqCst), 404);
    let (status, retry) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions/{qid}/visuals"),
        "live-owner",
        None,
        Some(upload),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first, retry);
    assert_eq!(state.gets.load(Ordering::SeqCst), gets);
    assert_eq!(fsm.put_count(), puts);
    assert_eq!(docs.len(), doc_count);
    server.abort();
}

#[tokio::test]
async fn manual_first_is_durable_and_expired_drafts_cannot_be_resurrected() {
    let (app, store, _) = setup_app().await;
    let (_, study) = call(
        &app,
        "POST",
        "/studies",
        "manual-owner",
        None,
        Some(json!({"title":"Manual only"})),
    )
    .await;
    let sid = study["id"].as_str().unwrap();
    let (status, empty) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/questions"),
        "manual-owner",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["items"], json!([]));
    let input = json!({"prompt":"Six sides?","alternatives":[{"id":"a","text":"Hexagon"},{"id":"b","text":"Triangle"}],"correct_id":"a","explanation":"A hexagon has six sides."});
    let (status, _) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "manual-owner",
        None,
        Some(input.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, saved) = call(
        &app,
        "GET",
        &format!("/studies/{sid}"),
        "manual-owner",
        None,
        None,
    )
    .await;
    assert_eq!(saved["study"]["status"], "active");
    assert!(saved["study"]["expires_at"].is_null());
    assert!(!saved["study"]["quiz_id"].as_str().unwrap().is_empty());
    // Replay the explicit repair over a historical populated draft, preserving discarded work.
    sqlx::query("UPDATE studies SET status='draft',expires_at=1 WHERE id=$1")
        .bind(sid)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/022_v2_manual_study_lifecycle.sql"
    ))
    .execute(&store.db)
    .await
    .unwrap();
    let (_, recovered) = call(
        &app,
        "GET",
        &format!("/studies/{sid}"),
        "manual-owner",
        None,
        None,
    )
    .await;
    assert_eq!(recovered["study"]["status"], "active");
    sqlx::query("UPDATE studies SET status='expired',expires_at=1 WHERE id=$1")
        .bind(sid)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/022_v2_manual_study_lifecycle.sql"
    ))
    .execute(&store.db)
    .await
    .unwrap();
    let (status, _) = call(
        &app,
        "GET",
        &format!("/studies/{sid}"),
        "manual-owner",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::GONE);

    let (_, abandoned) = call(
        &app,
        "POST",
        "/studies",
        "manual-owner",
        None,
        Some(json!({"title":"Abandoned"})),
    )
    .await;
    let other = abandoned["id"].as_str().unwrap();
    sqlx::query("UPDATE studies SET expires_at=1 WHERE id=$1")
        .bind(other)
        .execute(&store.db)
        .await
        .unwrap();
    let (status, _) = call(
        &app,
        "POST",
        &format!("/studies/{other}/questions"),
        "manual-owner",
        None,
        Some(input),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
}

#[tokio::test]
async fn neutral_preview_single_edit_and_learner_projections_strip_legacy_answer_metadata() {
    let (app, store, _) = setup_app().await;
    let (status, study) = call(
        &app,
        "POST",
        "/studies",
        "author-safe",
        None,
        Some(json!({"title":"Projection fixture"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap();
    let (status, question) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-safe",
        None,
        Some(json!({
            "language":"en","prompt":"Harmless fixture question?",
            "alternatives":[{"id":"a","text":"First option"},{"id":"b","text":"Second option"}],
            "correct_id":"a","explanation":"Authorized completed review explanation"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let qid = question["id"].as_str().unwrap();
    let version = question["version_id"].as_str().unwrap();
    let original_doc_id: String =
        sqlx::query_scalar("SELECT couch_doc_id FROM question_versions WHERE id=$1")
            .bind(version)
            .fetch_one(&store.db)
            .await
            .unwrap();
    let mut doc = store.docs.get(&original_doc_id).await.unwrap();
    doc["alternatives"][0]["correct"] = json!(true);
    doc["alternatives"][0]["is_correct"] = json!(true);
    doc["alternatives"][0]["explanation"] = json!("PRIVATE-LEGACY-MARKER");
    doc["alternatives"][0]["metadata"] =
        json!({"answer":true,"private_citation":"PRIVATE-LEGACY-MARKER"});
    let legacy_doc_id = format!("legacy-projection-{}", certifications_api::dal::new_id());
    store
        .docs
        .put_immutable(&legacy_doc_id, &doc)
        .await
        .unwrap();
    sqlx::query("UPDATE question_versions SET couch_doc_id=$1 WHERE id=$2")
        .bind(&legacy_doc_id)
        .bind(version)
        .execute(&store.db)
        .await
        .unwrap();

    let assert_choices = |value: &Value| {
        assert_eq!(
            value,
            &json!([{"id":"a","text":"First option"},{"id":"b","text":"Second option"}])
        );
    };
    let (status, preview) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/questions?view=preview"),
        "author-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let item = &preview["items"][0];
    assert_eq!(item["version_id"], version);
    for key in ["correct_id", "explanation", "citation_ref"] {
        assert!(item.get(key).is_none(), "{key}");
    }
    assert_choices(&item["alternatives"]);
    assert!(!preview.to_string().contains("PRIVATE-LEGACY-MARKER"));
    let (status, selected) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(selected["id"], qid);
    assert_eq!(selected["version_id"], version);
    assert_eq!(selected["correct_id"], "a");
    assert_eq!(
        selected["explanation"],
        "Authorized completed review explanation"
    );
    assert!(selected.get("items").is_none());
    assert_choices(&selected["alternatives"]);
    for endpoint in [
        format!("/studies/{sid}/questions?view=preview"),
        format!("/studies/{sid}/questions/{qid}"),
    ] {
        let (status, _) = call(&app, "GET", &endpoint, "other-user", Some("1"), None).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "Administrator flag must not bypass owner isolation"
        );
    }
    let (status, _) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/questions/not-a-member"),
        "author-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/questions?view=unknown"),
        "author-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, published) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/publication"),
        "author-safe",
        None,
        Some(json!({"tags":["fixture"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let quiz = published["id"].as_str().unwrap();
    let (status, public) = call(
        &app,
        "GET",
        &format!("/quizzes/{quiz}"),
        "learner-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_choices(&public["questions"][0]["alternatives"]);
    assert!(!public.to_string().contains("PRIVATE-LEGACY-MARKER"));
    let (status, catalog) = call(
        &app,
        "GET",
        "/catalog/questions",
        "learner-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_choices(&catalog["items"][0]["alternatives"]);
    assert!(!catalog.to_string().contains("PRIVATE-LEGACY-MARKER"));
    let (status, attempt) = call(
        &app,
        "POST",
        &format!("/quizzes/{quiz}/attempts"),
        "learner-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_choices(&attempt["questions"][0]["alternatives"]);
    assert!(!attempt.to_string().contains("PRIVATE-LEGACY-MARKER"));
    assert!(attempt["questions"][0].get("correct_id").is_none());
    assert!(attempt["questions"][0].get("explanation").is_none());
    let attempt_id = attempt["id"].as_str().unwrap();
    let (status, _) = call(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}/results"),
        "learner-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, taking) = call(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}"),
        "learner-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_choices(&taking["questions"][0]["alternatives"]);
    let (status, _) = call(
        &app,
        "PUT",
        &format!("/attempts/{attempt_id}/answers/{qid}"),
        "learner-safe",
        None,
        Some(json!({"selected_option_id":"a"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, result) = call(
        &app,
        "POST",
        &format!("/attempts/{attempt_id}/submit"),
        "learner-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["score_correct"], 1);
    assert_eq!(result["questions"][0]["correct_id"], "a");
    assert_eq!(
        result["questions"][0]["explanation"],
        "Authorized completed review explanation"
    );
    assert_choices(&result["questions"][0]["alternatives"]);
    assert!(!result.to_string().contains("PRIVATE-LEGACY-MARKER"));
    let (status, review) = call(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}/results"),
        "learner-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(review["questions"][0]["correct_id"], "a");
    assert_choices(&review["questions"][0]["alternatives"]);

    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-safe",
        None,
        Some(json!({"expected_version_id":"stale-version","prompt":"Should not be written"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, current) = call(
        &app,
        "GET",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-safe",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(current.to_string().contains("quiz_not_editable"));
    let (status, changed) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-safe",
        None,
        Some(json!({"expected_version_id":version,"prompt":"An explicit owner edit"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(changed.to_string().contains("quiz_not_editable"));
    let (status, _) = call(
        &app,
        "PATCH",
        &format!("/studies/{sid}/questions/{qid}"),
        "author-safe",
        None,
        Some(json!({"expected_version_id":version,"prompt":"Stale second write"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        store.docs.get(&legacy_doc_id).await.unwrap()["alternatives"][0]["correct"],
        true,
        "Read projection never rewrites canonical historical documents"
    );
}

#[tokio::test]
async fn draft_finalization_reveal_and_blind_reuse_keep_distinct_authority() {
    let (app, store, _) = setup_app().await;
    let (_, source) = call(
        &app,
        "POST",
        "/studies",
        "source-owner",
        None,
        Some(json!({"title":"Source"})),
    )
    .await;
    let source_id = source["id"].as_str().unwrap();
    let body = json!({"language":"en","prompt":"How many sides has a square?","alternatives":[{"id":"a","text":"Four"},{"id":"b","text":"Five"}],"correct_id":"a","explanation":"A square has four sides."});
    let (status, question) = call(
        &app,
        "POST",
        &format!("/studies/{source_id}/questions"),
        "source-owner",
        None,
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{question}");
    let (_, source_detail) = call(
        &app,
        "GET",
        &format!("/studies/{source_id}"),
        "source-owner",
        None,
        None,
    )
    .await;
    assert_eq!(source_detail["study"]["quiz_lifecycle"], "draft");
    assert_eq!(source_detail["study"]["answer_knowledge_known"], true);
    let source_quiz = source_detail["study"]["quiz_id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/quizzes/{source_quiz}/attempts"),
            "source-owner",
            None,
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, published) = call(
        &app,
        "POST",
        &format!("/studies/{source_id}/publication"),
        "source-owner",
        None,
        Some(json!({"title":"Source public"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{published}");
    let (_, target) = call(
        &app,
        "POST",
        "/studies",
        "blind-owner",
        None,
        Some(json!({"title":"Blind draft"})),
    )
    .await;
    let target_id = target["id"].as_str().unwrap();
    let (status, reused) = call(
        &app,
        "POST",
        &format!("/studies/{target_id}/questions/reuse"),
        "blind-owner",
        None,
        Some(json!({"question_version_ids":[question["version_id"]]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reused}");
    let quiz = reused["quiz_id"].as_str().unwrap();
    let version = reused["quiz_version_id"].as_str().unwrap();
    let (_, detail) = call(
        &app,
        "GET",
        &format!("/studies/{target_id}"),
        "blind-owner",
        None,
        None,
    )
    .await;
    assert_eq!(detail["study"]["quiz_lifecycle"], "draft");
    assert_eq!(detail["study"]["answer_knowledge_known"], false);
    let (status, preview) = call(
        &app,
        "GET",
        &format!("/studies/{target_id}/questions?view=preview"),
        "blind-owner",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(preview["items"][0].get("correct_id").is_none());
    assert!(preview["items"][0].get("explanation").is_none());
    let qid = question["id"].as_str().unwrap();
    let full = format!("/studies/{target_id}/questions/{qid}");
    assert_eq!(
        call(&app, "GET", &full, "blind-owner", None, None).await.0,
        StatusCode::PRECONDITION_REQUIRED
    );
    let reveal = format!("{full}/answer-reveal");
    let (reused_st, reused_err) = call(
        &app,
        "POST",
        &reveal,
        "blind-owner",
        None,
        Some(json!({"expected_version_id":question["version_id"],"acknowledge_practice_only":true})),
    )
    .await;
    assert_eq!(reused_st, StatusCode::CONFLICT, "{reused_err}");
    assert!(
        reused_err.to_string().contains("reused_question_immutable"),
        "expected reused_question_immutable, got {reused_err}"
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_answer_knowledge WHERE actor_id='blind-owner'",
    )
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(count, 0);
    let (_, still_clean) = call(
        &app,
        "GET",
        &format!("/studies/{target_id}"),
        "blind-owner",
        None,
        None,
    )
    .await;
    assert_eq!(still_clean["study"]["answer_knowledge_known"], false);

    // Now test explicit reveal, finalization, publication, and exact-version knowledge
    // carryover on an owned blind generated draft question (non-reused).
    let (_, gen_study) = call(
        &app,
        "POST",
        "/studies",
        "blind-owner",
        None,
        Some(json!({"title":"Blind generated draft"})),
    )
    .await;
    let gen_study_id = gen_study["id"].as_str().unwrap().to_string();
    let gen_quiz_id = "blind-gen-quiz";
    let gen_quiz_ver_id = "blind-gen-quiz-v1";
    let gen_q_id = "blind-gen-q1";
    let gen_qv_id = "blind-gen-qv1";
    let gen_doc_id = "blind-gen-doc1";
    store
        .docs
        .put_immutable(
            gen_doc_id,
            &json!({
                "prompt": "How many sides has a pentagon?",
                "alternatives": [{"id":"a","text":"Five"},{"id":"b","text":"Six"}],
                "correct_id": "a",
                "explanation": "A pentagon has five sides.",
                "citation_ref": "p1:0-20",
                "visual_ids": []
            }),
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO quizzes(id,owner_id,study_id,visibility,origin,active_version_id,lifecycle_status,created_at,updated_at) VALUES($1,'blind-owner',$2,'private','generated_with_cortex',$3,'draft',1,1)")
        .bind(gen_quiz_id)
        .bind(&gen_study_id)
        .bind(gen_quiz_ver_id)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::query("UPDATE studies SET status='active', quiz_id=$1 WHERE id=$2")
        .bind(gen_quiz_id)
        .bind(&gen_study_id)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO quiz_versions(id,quiz_id,version_num,title,created_at) VALUES($1,$2,1,'Blind generated draft',1)")
        .bind(gen_quiz_ver_id)
        .bind(gen_quiz_id)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO questions(id,owner_id,origin,created_at) VALUES($1,'blind-owner','generated_with_cortex',1)")
        .bind(gen_q_id)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO question_versions(id,question_id,version_num,language,schema_name,schema_version,couch_doc_id,created_at) VALUES($1,$2,1,'en','question-v2',2,$3,1)")
        .bind(gen_qv_id)
        .bind(gen_q_id)
        .bind(gen_doc_id)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO quiz_version_questions(quiz_version_id,position,question_version_id,source_scope) VALUES($1,0,$2,'generated_from_current_selected_sources')")
        .bind(gen_quiz_ver_id)
        .bind(gen_qv_id)
        .execute(&store.db)
        .await
        .unwrap();

    let gen_full = format!("/studies/{gen_study_id}/questions/{gen_q_id}");
    assert_eq!(
        call(&app, "GET", &gen_full, "blind-owner", None, None)
            .await
            .0,
        StatusCode::PRECONDITION_REQUIRED
    );
    let gen_reveal = format!("{gen_full}/answer-reveal");
    assert_eq!(
        call(
            &app,
            "POST",
            &gen_reveal,
            "blind-owner",
            None,
            Some(json!({"expected_version_id":gen_qv_id,"acknowledge_practice_only":false}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &gen_reveal,
            "blind-owner",
            None,
            Some(json!({"expected_version_id":"stale","acknowledge_practice_only":true}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_answer_knowledge WHERE actor_id='blind-owner'",
    )
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(count, 0);
    let (status, revealed) = call(
        &app,
        "POST",
        &gen_reveal,
        "blind-owner",
        None,
        Some(json!({"expected_version_id":gen_qv_id,"acknowledge_practice_only":true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{revealed}");
    assert_eq!(revealed["correct_id"], "a");
    assert_eq!(
        call(&app, "GET", &gen_full, "blind-owner", None, None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(&app, "GET", &gen_full, "other-owner", None, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{gen_study_id}/finalization"),
            "blind-owner",
            None,
            Some(json!({"expected_quiz_version_id":"stale"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, finished) = call(
        &app,
        "POST",
        &format!("/studies/{gen_study_id}/finalization"),
        "blind-owner",
        None,
        Some(json!({"expected_quiz_version_id":gen_quiz_ver_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{finished}");
    assert_eq!(finished["quiz_lifecycle"], "active");
    assert_eq!(finished["visibility"], "private");
    assert_eq!(finished["answer_knowledge_known"], true);
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{gen_study_id}/questions"),
            "blind-owner",
            None,
            Some(body)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{gen_study_id}/questions/reuse"),
            "blind-owner",
            None,
            Some(json!({"question_version_ids":[question["version_id"]]}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{gen_study_id}/publication"),
            "blind-owner",
            None,
            Some(json!({"title":"Changed"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status, publication) = call(
        &app,
        "POST",
        &format!("/studies/{gen_study_id}/publication"),
        "blind-owner",
        None,
        Some(json!({"expected_quiz_version_id":gen_quiz_ver_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{publication}");
    assert_eq!(publication["id"], gen_quiz_id);
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{gen_study_id}/draft-adoption"),
            "blind-owner",
            None,
            Some(json!({"expected_quiz_version_id":gen_quiz_ver_id}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, copied) = call(
        &app,
        "POST",
        "/studies",
        "blind-owner",
        None,
        Some(json!({"title":"Exact known version reuse"})),
    )
    .await;
    let copied_id = copied["id"].as_str().unwrap();
    let (status, copied_membership) = call(
        &app,
        "POST",
        &format!("/studies/{copied_id}/questions/reuse"),
        "blind-owner",
        None,
        Some(json!({"question_version_ids":[gen_qv_id]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{copied_membership}");
    let (_, copied_detail) = call(
        &app,
        "GET",
        &format!("/studies/{copied_id}"),
        "blind-owner",
        None,
        None,
    )
    .await;
    assert_eq!(
        copied_detail["study"]["answer_knowledge_known"], true,
        "copying an explicitly revealed immutable version must not reset practice-only knowledge"
    );
    let (_, other) = call(
        &app,
        "POST",
        "/studies",
        "clean-other",
        None,
        Some(json!({"title":"Other actor blind reuse"})),
    )
    .await;
    let other = other["id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{other}/questions/reuse"),
            "clean-other",
            None,
            Some(json!({"question_version_ids":[gen_qv_id]}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, other_detail) = call(
        &app,
        "GET",
        &format!("/studies/{other}"),
        "clean-other",
        None,
        None,
    )
    .await;
    assert_eq!(other_detail["study"]["answer_knowledge_known"], false);
    let _ = (quiz, version);
}

#[path = "common/postgres_migrations.rs"]
mod lifecycle_postgres_migrations;

#[tokio::test]
#[ignore = "requires the isolated PostgreSQL lifecycle fixture"]
async fn lifecycle_postgres_migration_retains_legacy_and_serializes_reveal_finalize() {
    let url = std::env::var("CERTIFICATIONS_TEST_DATABASE_URL").expect("isolated fixture URL");
    let options = url.parse::<sqlx::any::AnyConnectOptions>().unwrap();
    assert_eq!(options.database_url.scheme(), "postgresql");
    assert_eq!(options.database_url.host_str(), Some("localhost"));
    assert_eq!(options.database_url.path(), "/certifications_api_test");
    assert_eq!(options.database_url.username(), "certifications_api_app");
    assert!(options.database_url.password().is_none());
    assert!(
        options
            .database_url
            .query_pairs()
            .any(|(k, v)| k == "host" && v == "/run/user/1000/cert-life-pg")
    );
    sqlx::any::install_default_drivers();
    let pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .unwrap();
    for (name, migration) in lifecycle_postgres_migrations::all() {
        if name.starts_with("024_") {
            break;
        }
        sqlx::raw_sql(&migration)
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("migration {name}: {error}"));
    }
    sqlx::raw_sql("INSERT INTO schema_versions(schema_name,version,status,description,created_at,published_at) VALUES('question-v2',1,'published','Isolated historical fixture',1,1);
      INSERT INTO studies(id,owner_id,title,description,source_origin,status,quiz_id,created_at,updated_at) VALUES('old-study','old-owner','Old retained','','direct','active','old-quiz',1,1),('withdrawn-study','source-owner','Withdrawn','','direct','active','withdrawn-quiz',1,1),('reuse-study','reuse-owner','Reuse','','direct','active','reuse-quiz',1,1);
      INSERT INTO quizzes(id,owner_id,study_id,visibility,origin,active_version_id,created_at,updated_at) VALUES('old-quiz','old-owner','old-study','private','generated_with_cortex','old-version',1,1),('withdrawn-quiz','source-owner','withdrawn-study','private','supplied_by_creator','withdrawn-version',1,1),('reuse-quiz','reuse-owner','reuse-study','private','supplied_by_creator','reuse-version',1,1);
      INSERT INTO quiz_versions(id,quiz_id,version_num,title,created_at) VALUES('old-version','old-quiz',1,'Old quiz',1),('withdrawn-version','withdrawn-quiz',1,'Withdrawn',1),('reuse-version','reuse-quiz',1,'Reused',1);
      INSERT INTO questions(id,owner_id,origin,created_at) VALUES('old-question','old-owner','generated_with_cortex',1),('source-question','source-owner','supplied_by_creator',1);
      INSERT INTO question_versions(id,question_id,version_num,language,schema_name,schema_version,couch_doc_id,created_at) VALUES('old-qv','old-question',1,'en','question-v2',1,'old-doc',1),('source-qv','source-question',1,'en','question-v2',1,'source-doc',1);
      INSERT INTO quiz_version_questions(quiz_version_id,position,question_version_id,source_scope,origin_quiz_id,origin_quiz_version_id) VALUES('old-version',0,'old-qv','unclassified',NULL,NULL),('withdrawn-version',0,'source-qv','unclassified',NULL,NULL),('reuse-version',0,'source-qv','reused_public_question_version','withdrawn-quiz','withdrawn-version');").execute(&pool).await.unwrap();
    // Simulate a legacy administrative relabel: it is not proof of typed keys.
    sqlx::query("UPDATE questions SET origin='supplied_by_creator' WHERE id='old-question'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/024_v2_quiz_lifecycle_answer_knowledge.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    // Keep current semantic and generated-visual additive schemas after the
    // historical024 assertions are prepared; no runtime migration is implied.
    sqlx::raw_sql(include_str!(
        "../migrations/025_v2_public_question_embeddings.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/026_v2_generated_visual_provenance.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!(
        "../migrations/027_v2_question_visual_specs.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let rows = sqlx::query("SELECT id,lifecycle_status,finalized_at FROM quizzes ORDER BY id")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        rows[0].get::<String, _>("lifecycle_status"),
        "legacy_unclassified"
    );
    assert_eq!(rows[2].get::<String, _>("lifecycle_status"), "active");
    assert!(
        rows.iter()
            .all(|r| r.get::<Option<i64>, _>("finalized_at").is_none())
    );
    let historical_proofs: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM question_answer_knowledge")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        historical_proofs, 0,
        "mutable legacy labels must not create irreversible version evidence"
    );
    let legacy_policy: i64 =
        sqlx::query_scalar("SELECT legacy_creator_policy FROM quizzes WHERE id='withdrawn-quiz'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        legacy_policy, 1,
        "preserve prior policy without mislabeling it disclosure"
    );
    let mut store = Store::fixture().await;
    store.db.close().await;
    store.db = pool.clone();
    assert!(store.postgres(), "must execute real PostgreSQL FOR UPDATE");
    store.docs.put_immutable("old-doc",&json!({"prompt":"Safe fixture","alternatives":[{"id":"a","text":"One"},{"id":"b","text":"Two"}],"correct_id":"a","explanation":"Fixture only","citation_ref":"","visual_ids":[]})).await.unwrap();
    let app = presentation::router(App {
        store: store.clone(),
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    let (status, detail) = call(&app, "GET", "/studies/old-study", "old-owner", None, None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["study"]["can_edit"], false);
    assert_eq!(detail["study"]["can_adopt_draft"], true);
    assert_eq!(detail["study"]["answer_knowledge_known"], false);
    assert_eq!(
        call(
            &app,
            "POST",
            "/studies/old-study/draft-adoption",
            "other",
            None,
            Some(json!({"expected_quiz_version_id":"old-version"}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/studies/old-study/draft-adoption",
            "old-owner",
            None,
            Some(json!({"expected_quiz_version_id":"old-version"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM quizzes WHERE id='old-quiz' FOR UPDATE")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    let reveal_app = app.clone();
    let reveal = tokio::spawn(async move {
        call(
            &reveal_app,
            "POST",
            "/studies/old-study/questions/old-question/answer-reveal",
            "old-owner",
            None,
            Some(json!({"expected_version_id":"old-qv","acknowledge_practice_only":true})),
        )
        .await
    });
    let final_app = app.clone();
    let finish = tokio::spawn(async move {
        call(
            &final_app,
            "POST",
            "/studies/old-study/finalization",
            "old-owner",
            None,
            Some(json!({"expected_quiz_version_id":"old-version"})),
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        !reveal.is_finished() && !finish.is_finished(),
        "both operations must wait on the actual quiz row lock"
    );
    held.commit().await.unwrap();
    let (reveal_status, _) = reveal.await.unwrap();
    assert!(matches!(
        reveal_status,
        StatusCode::OK | StatusCode::CONFLICT
    ));
    assert_eq!(finish.await.unwrap().0, StatusCode::OK);
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM quiz_answer_knowledge WHERE actor_id='old-owner' AND quiz_id='old-quiz'").fetch_one(&pool).await.unwrap();
    assert_eq!(
        count,
        if reveal_status == StatusCode::OK {
            1
        } else {
            0
        },
        "key response and durable knowledge must agree"
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/studies/old-study/draft-adoption",
            "old-owner",
            None,
            Some(json!({"expected_quiz_version_id":"old-version"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (_, detail) = call(&app, "GET", "/studies/old-study", "old-owner", None, None).await;
    assert_eq!(detail["study"]["quiz_version_id"], "old-version");
    assert_eq!(detail["study"]["quiz_lifecycle"], "active");
    assert_eq!(detail["study"]["can_edit"], false);
    sqlx::raw_sql("INSERT INTO question_answer_knowledge(actor_id,question_version_id,recorded_at,reason) VALUES('exact-owner','old-qv',42,'explicit_reveal');
      INSERT INTO question_versions(id,question_id,version_num,language,schema_name,schema_version,couch_doc_id,created_at) VALUES('related-qv','old-question',2,'en','question-v2',1,'old-doc',2);
      INSERT INTO studies(id,owner_id,title,description,source_origin,status,quiz_id,created_at,updated_at) VALUES('exact-study','exact-owner','Exact','','direct','active','exact-quiz',2,2),('related-study','exact-owner','Related','','direct','active','related-quiz',2,2),('other-study','other-actor','Other','','direct','active','other-quiz',2,2);
      INSERT INTO quizzes(id,owner_id,study_id,visibility,origin,active_version_id,created_at,updated_at) VALUES('exact-quiz','exact-owner','exact-study','private','generated_with_cortex','exact-version',2,2),('related-quiz','exact-owner','related-study','private','generated_with_cortex','related-version',2,2),('other-quiz','other-actor','other-study','private','generated_with_cortex','other-version',2,2);
      INSERT INTO quiz_versions(id,quiz_id,version_num,title,created_at) VALUES('exact-version','exact-quiz',1,'Exact',2),('related-version','related-quiz',1,'Related',2),('other-version','other-quiz',1,'Other',2);
      INSERT INTO quiz_version_questions(quiz_version_id,position,question_version_id,source_scope) VALUES('exact-version',0,'old-qv','unclassified'),('related-version',0,'related-qv','unclassified'),('other-version',0,'old-qv','unclassified');").execute(&pool).await.unwrap();
    let mut related_attempt = String::new();
    for (study, actor, known) in [
        ("exact-study", "exact-owner", true),
        ("related-study", "exact-owner", false),
        ("other-study", "other-actor", false),
    ] {
        let (status, detail) =
            call(&app, "GET", &format!("/studies/{study}"), actor, None, None).await;
        assert_eq!(status, StatusCode::OK, "{detail}");
        assert_eq!(
            detail["study"]["answer_knowledge_known"], known,
            "only exact actor+immutable version proof transfers"
        );
        let version = detail["study"]["quiz_version_id"].as_str().unwrap();
        let quiz = detail["study"]["quiz_id"].as_str().unwrap();
        assert_eq!(
            call(
                &app,
                "POST",
                &format!("/studies/{study}/finalization"),
                actor,
                None,
                Some(json!({"expected_quiz_version_id":version}))
            )
            .await
            .0,
            StatusCode::OK
        );
        let (status, attempt) = call(
            &app,
            "POST",
            &format!("/quizzes/{quiz}/attempts"),
            actor,
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{attempt}");
        if study == "related-study" {
            related_attempt = attempt["id"].as_str().unwrap().to_string();
        }
        let snapshot: String =
            sqlx::query_scalar("SELECT answer_knowledge_at_start FROM attempts WHERE id=$1")
                .bind(attempt["id"].as_str().unwrap())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            snapshot,
            if known {
                "known_answers"
            } else {
                "no_recorded_exposure"
            }
        );
    }
    sqlx::raw_sql("INSERT INTO studies(id,owner_id,title,description,source_origin,status,quiz_id,created_at,updated_at) VALUES('exposure-study','exact-owner','Exposure','','direct','active','exposure-quiz',2,2);
      INSERT INTO quizzes(id,owner_id,study_id,visibility,origin,active_version_id,created_at,updated_at) VALUES('exposure-quiz','exact-owner','exposure-study','private','generated_with_cortex','exposure-version',2,2);
      INSERT INTO quiz_versions(id,quiz_id,version_num,title,created_at) VALUES('exposure-version','exposure-quiz',1,'Exposure',2);
      INSERT INTO quiz_version_questions(quiz_version_id,position,question_version_id,source_scope) VALUES('exposure-version',0,'related-qv','unclassified');").execute(&pool).await.unwrap();
    let mut held_version = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM question_versions WHERE id='related-qv' FOR UPDATE")
        .fetch_one(&mut *held_version)
        .await
        .unwrap();
    let reveal_app = app.clone();
    let cross_reveal = tokio::spawn(async move {
        call(
            &reveal_app,
            "POST",
            "/studies/exposure-study/questions/old-question/answer-reveal",
            "exact-owner",
            None,
            Some(json!({"expected_version_id":"related-qv","acknowledge_practice_only":true})),
        )
        .await
    });
    // Observe a real PostgreSQL lock waiter, not a scheduling-only sleep.
    let mut observed = false;
    for _ in 0..100 {
        let waiting:i64=sqlx::query_scalar("SELECT COUNT(*) FROM pg_stat_activity WHERE wait_event_type='Lock' AND query LIKE '%question_versions%FOR UPDATE%'").fetch_one(&pool).await.unwrap();
        if waiting > 0 {
            observed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        observed,
        "advance reveal must wait on the actual immutable-version row lock"
    );
    let submit_app = app.clone();
    let submitted_attempt = related_attempt.clone();
    let cross_submit = tokio::spawn(async move {
        call(
            &submit_app,
            "POST",
            &format!("/attempts/{submitted_attempt}/submit"),
            "exact-owner",
            None,
            None,
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!cross_reveal.is_finished() && !cross_submit.is_finished());
    held_version.commit().await.unwrap();
    assert_eq!(cross_reveal.await.unwrap().0, StatusCode::OK);
    assert_eq!(cross_submit.await.unwrap().0, StatusCode::OK);
    let completion: String =
        sqlx::query_scalar("SELECT answer_knowledge_at_completion FROM attempts WHERE id=$1")
            .bind(related_attempt)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        completion, "known_answers",
        "advance key disclosure in another draft must be visible before the competing completion snapshot"
    );
}

#[tokio::test]
async fn blind_owner_can_finish_privately_then_publish_without_key_access_and_keep_certificate() {
    let (app, store, _) = setup_app().await;
    let (_, source) = call(
        &app,
        "POST",
        "/studies",
        "knowledge-author",
        None,
        Some(json!({"title":"Original"})),
    )
    .await;
    let sid = source["id"].as_str().unwrap();
    let (_,question)=call(&app,"POST",&format!("/studies/{sid}/questions"),"knowledge-author",None,Some(json!({"language":"en","prompt":"A square has how many sides?","alternatives":[{"id":"a","text":"Four"},{"id":"b","text":"Five"}],"correct_id":"a","explanation":"Four straight sides."}))).await;
    let (status, public) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/publication"),
        "knowledge-author",
        None,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{public}");
    let source_quiz = public["id"].as_str().unwrap();
    let (_, manual_attempt) = call(
        &app,
        "POST",
        &format!("/quizzes/{source_quiz}/attempts"),
        "knowledge-author",
        None,
        None,
    )
    .await;
    let manual_attempt = manual_attempt["id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/attempts/{manual_attempt}/submit"),
            "knowledge-author",
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, denial) = call(
        &app,
        "POST",
        &format!("/attempts/{manual_attempt}/certificate"),
        "knowledge-author",
        Some("1"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denial}");
    assert!(
        denial
            .to_string()
            .contains("answer_knowledge_practice_only")
    );
    let (_, target) = call(
        &app,
        "POST",
        "/studies",
        "blind-learner",
        None,
        Some(json!({"title":"Blind learning"})),
    )
    .await;
    let target = target["id"].as_str().unwrap();
    let (_, reused) = call(
        &app,
        "POST",
        &format!("/studies/{target}/questions/reuse"),
        "blind-learner",
        None,
        Some(json!({"question_version_ids":[question["version_id"]]})),
    )
    .await;
    let quiz = reused["quiz_id"].as_str().unwrap();
    let version = reused["quiz_version_id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{target}/finalization"),
            "blind-learner",
            None,
            Some(json!({"expected_quiz_version_id":version}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, attempt) = call(
        &app,
        "POST",
        &format!("/quizzes/{quiz}/attempts"),
        "blind-learner",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{attempt}");
    let attempt = attempt["id"].as_str().unwrap();
    let qid = question["id"].as_str().unwrap();
    assert_eq!(
        call(
            &app,
            "PUT",
            &format!("/attempts/{attempt}/answers/{qid}"),
            "blind-learner",
            None,
            Some(json!({"selected_option_id":"a"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/attempts/{attempt}/submit"),
            "blind-learner",
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/attempts/{attempt}/results"),
            "blind-learner",
            None,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let known: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_answer_knowledge WHERE actor_id='blind-learner'",
    )
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(
        known, 0,
        "normal completed results review must not poison eligibility"
    );
    let snapshot: String =
        sqlx::query_scalar("SELECT answer_knowledge_at_completion FROM attempts WHERE id=$1")
            .bind(attempt)
            .fetch_one(&store.db)
            .await
            .unwrap();
    assert_eq!(snapshot, "no_recorded_exposure");
    let (_, denial) = call(
        &app,
        "POST",
        &format!("/attempts/{attempt}/certificate"),
        "blind-learner",
        None,
        None,
    )
    .await;
    assert!(denial.to_string().contains("private_quiz"));
    // Preserve historically current visibility semantics: explicit later publication
    // does not alter the completed answer-knowledge snapshot.
    assert_eq!(
        call(
            &app,
            "POST",
            &format!("/studies/{target}/publication"),
            "blind-learner",
            None,
            Some(json!({"expected_quiz_version_id":version}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &app,
            "PUT",
            "/me/identity",
            "blind-learner",
            None,
            Some(json!({"display_name":"Fixture Learner"}))
        )
        .await
        .0,
        StatusCode::OK
    );
    let endpoint = format!("/attempts/{attempt}/certificate");
    let (a, b) = tokio::join!(
        call(&app, "POST", &endpoint, "blind-learner", None, None),
        call(&app, "POST", &endpoint, "blind-learner", None, None)
    );
    assert_eq!(a.0, StatusCode::OK, "{:?}", a.1);
    assert_eq!(b.0, StatusCode::OK, "{:?}", b.1);
    assert_eq!(a.1["verification_code"], b.1["verification_code"]);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM certificates WHERE attempt_id=$1")
        .bind(attempt)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(count, 1);
    // Model later positive knowledge and withdrawal with controlled fixture rows;
    // previously issued records remain retrievable, including revoked status.
    sqlx::query("INSERT INTO quiz_answer_knowledge(actor_id,quiz_id,recorded_at,reason) VALUES('blind-learner',$1,9999999999,'explicit_reveal')").bind(quiz).execute(&store.db).await.unwrap();
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(quiz)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::query("UPDATE certificates SET status='revoked',revocation_reason='Fixture reason',revoked_at=9999999999 WHERE attempt_id=$1").bind(attempt).execute(&store.db).await.unwrap();
    let (status, existing) = call(&app, "POST", &endpoint, "blind-learner", None, None).await;
    assert_eq!(status, StatusCode::OK, "{existing}");
    assert_eq!(existing["verification_code"], a.1["verification_code"]);
    assert_eq!(existing["status"], "revoked");
}

async fn manual_title_history_contract(app: &Router, store: &Store) {
    let owner = "manual-title-owner";
    let chosen_title = "Original manual title";
    let (status, study) = call(
        app,
        "POST",
        "/studies",
        owner,
        None,
        Some(json!({"title":chosen_title})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let study = study["id"].as_str().unwrap();
    let question = json!({"language":"en","prompt":"How many sides does a triangle have?","alternatives":[{"id":"a","text":"Three"},{"id":"b","text":"Four"}],"correct_id":"a","explanation":"A triangle has three sides."});
    let (status, _) = call(
        app,
        "POST",
        &format!("/studies/{study}/questions"),
        owner,
        None,
        Some(question),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, detail) = call(app, "GET", &format!("/studies/{study}"), owner, None, None).await;
    let quiz = detail["study"]["quiz_id"].as_str().unwrap();
    let version = detail["study"]["quiz_version_id"].as_str().unwrap();
    let title: String = sqlx::query_scalar("SELECT title FROM quiz_versions WHERE id=$1")
        .bind(version)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(title, chosen_title);
    let (status, _) = call(
        app,
        "POST",
        &format!("/studies/{study}/finalization"),
        owner,
        None,
        Some(json!({"expected_quiz_version_id":version})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, attempt) = call(
        app,
        "POST",
        &format!("/quizzes/{quiz}/attempts"),
        owner,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let attempt = attempt["id"].as_str().unwrap();
    let (status, _) = call(
        app,
        "POST",
        &format!("/attempts/{attempt}/submit"),
        owner,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, history) = call(
        app,
        "GET",
        "/attempts?q=Original%20manual%20title",
        owner,
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history["items"].as_array().unwrap().len(), 1);
    assert_eq!(history["items"][0]["id"], attempt);
    assert_eq!(history["items"][0]["quiz_title"], chosen_title);
}

async fn custom_title_snapshot_contract(app: &Router, store: &Store) {
    let owner = "custom-title-owner";
    let (status, study) = call(
        app,
        "POST",
        "/studies",
        owner,
        None,
        Some(json!({"title":"Original study title"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let study = study["id"].as_str().unwrap();
    let question = json!({"language":"en","prompt":"Which number is two?","alternatives":[{"id":"a","text":"Two"},{"id":"b","text":"Three"}],"correct_id":"a","explanation":"Two is two."});
    assert_eq!(
        call(
            app,
            "POST",
            &format!("/studies/{study}/questions"),
            owner,
            None,
            Some(question.clone())
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (_, first) = call(app, "GET", &format!("/studies/{study}"), owner, None, None).await;
    let first_version = first["study"]["quiz_version_id"].as_str().unwrap();
    // Seed an already-customized current Draft title, then change the study
    // name. Neither operation authorizes rewriting a prior quiz snapshot.
    sqlx::query("UPDATE quiz_versions SET title='Custom question-set title' WHERE id=$1")
        .bind(first_version)
        .execute(&store.db)
        .await
        .unwrap();
    sqlx::query("UPDATE studies SET title='Renamed study' WHERE id=$1")
        .bind(study)
        .execute(&store.db)
        .await
        .unwrap();
    assert_eq!(
        call(
            app,
            "POST",
            &format!("/studies/{study}/questions"),
            owner,
            None,
            Some(question.clone())
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (_, second) = call(app, "GET", &format!("/studies/{study}"), owner, None, None).await;
    let second_version = second["study"]["quiz_version_id"].as_str().unwrap();
    assert_ne!(first_version, second_version);
    for version in [first_version, second_version] {
        let title: String = sqlx::query_scalar("SELECT title FROM quiz_versions WHERE id=$1")
            .bind(version)
            .fetch_one(&store.db)
            .await
            .unwrap();
        assert_eq!(title, "Custom question-set title");
    }
    assert_eq!(
        call(
            app,
            "POST",
            &format!("/studies/{study}/finalization"),
            owner,
            None,
            Some(json!({"expected_quiz_version_id":second_version}))
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            app,
            "POST",
            &format!("/studies/{study}/questions"),
            owner,
            None,
            Some(question)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let title: String = sqlx::query_scalar("SELECT title FROM quiz_versions WHERE id=$1")
        .bind(second_version)
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(title, "Custom question-set title");
}

#[tokio::test]
async fn manual_quiz_title_reaches_finalized_attempt_history() {
    let (app, store, _) = setup_app().await;
    manual_title_history_contract(&app, &store).await;
}

#[tokio::test]
async fn manual_quiz_revisions_preserve_custom_titles_and_old_snapshots() {
    let (app, store, _) = setup_app().await;
    custom_title_snapshot_contract(&app, &store).await;
}

#[tokio::test]
#[ignore = "requires a fresh disposable certifications_title_test PostgreSQL vector fixture"]
async fn manual_quiz_title_postgres_contract() {
    let url = std::env::var("CERTIFICATIONS_TITLE_TEST_DATABASE_URL")
        .expect("explicit disposable title fixture required");
    let parsed = reqwest::Url::parse(&url).unwrap();
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed.username(), "certifications_title_fixture");
    assert_eq!(parsed.path(), "/certifications_title_test");
    assert!(parsed.password().is_none());
    assert_ne!(parsed.port(), Some(5432));
    sqlx::any::install_default_drivers();
    let db = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let existing: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='public'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(existing, 0, "fixture must be a fresh disposable database");
    sqlx::query("CREATE EXTENSION vector")
        .execute(&db)
        .await
        .unwrap();
    for (name, migration) in lifecycle_postgres_migrations::all() {
        sqlx::raw_sql(&migration)
            .execute(&db)
            .await
            .unwrap_or_else(|error| panic!("fixture migration {name}: {error}"));
    }
    db.close().await;
    let mut settings = test_settings();
    settings.database_url = url;
    settings.annotations_url = "http://127.0.0.1:1".into();
    settings.fsm_url = "http://127.0.0.1:1".into();
    settings.fsm_key = "isolated-title-fixture".into();
    let mut store = Store::connect(&settings).await.unwrap();
    store.docs = Documents::Memory(Documents::memory());
    store.reports = Arc::new(MockReports);
    // Migration019 already publishes and validates the runtime question contract.
    let app = presentation::router(App {
        store: store.clone(),
        settings,
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    manual_title_history_contract(&app, &store).await;
    custom_title_snapshot_contract(&app, &store).await;
    store.db.close().await;
}

#[tokio::test]
async fn reused_public_question_reveal_rejected_with_409_and_zero_knowledge_recorded() {
    let (app, store, _) = setup_app().await;

    let (st, src_study) = call(
        &app,
        "POST",
        "/studies",
        "pub-owner",
        None,
        Some(json!({"title":"Public Bank"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let src_id = src_study["id"].as_str().unwrap();
    let (st, q) = call(
        &app,
        "POST",
        &format!("/studies/{src_id}/questions"),
        "pub-owner",
        None,
        Some(json!({
            "language": "en",
            "prompt": "Which gas makes up most of Earth atmosphere?",
            "alternatives": [{"id":"a","text":"Nitrogen"},{"id":"b","text":"Oxygen"}],
            "correct_id": "a",
            "explanation": "Nitrogen is roughly 78 percent."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{src_id}/publication"),
        "pub-owner",
        None,
        Some(json!({"title":"Public Bank","tags":["science"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, draft_study) = call(
        &app,
        "POST",
        "/studies",
        "reuser-owner",
        None,
        Some(json!({"title":"My Reuse Draft"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let draft_id = draft_study["id"].as_str().unwrap();
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{draft_id}/questions/reuse"),
        "reuser-owner",
        None,
        Some(json!({"question_version_ids":[q["version_id"]]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let qid = q["id"].as_str().unwrap();
    let reveal_uri = format!("/studies/{draft_id}/questions/{qid}/answer-reveal");
    for ack in [true, false] {
        let (st, body) = call(
            &app,
            "POST",
            &reveal_uri,
            "reuser-owner",
            None,
            Some(json!({
                "expected_version_id": q["version_id"],
                "acknowledge_practice_only": ack
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{body}");
        assert!(
            body.to_string().contains("reused_question_immutable"),
            "expected reused_question_immutable, got {body}"
        );
    }

    let quiz_knowledge: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_answer_knowledge WHERE actor_id = 'reuser-owner'",
    )
    .fetch_one(&store.db)
    .await
    .unwrap();
    let question_knowledge: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM question_answer_knowledge WHERE actor_id = 'reuser-owner'",
    )
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(quiz_knowledge, 0);
    assert_eq!(question_knowledge, 0);

    let (st, detail) = call(
        &app,
        "GET",
        &format!("/studies/{draft_id}"),
        "reuser-owner",
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["study"]["answer_knowledge_known"], false);
}
