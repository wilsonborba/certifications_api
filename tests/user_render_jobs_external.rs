//! Optional linked-process check against the Reports test-only fixture launcher.
use certifications_api::{
    dal::{
        Store,
        fsm::MemoryFsm,
        reports::{CreateRenderJobInput, CreateRenderJobOutcome, HttpReports, RenderSource},
        schemas::{self, DraftSchema, SchemaField},
    },
    domain::{
        auth::CallerIdentity,
        authoring::{self, PreparedVisualJobOutcome},
        studies,
    },
};
use serde_json::json;
use std::collections::BTreeMap;
const ALICE: &str = "6f1d2c3b-4a59-4e6f-8a7b-9c0d1e2f3a4b";
const BOB: &str = "0a1b2c3d-4e5f-4a6b-8c7d-8e9f0a1b2c3d";
fn png() -> String {
    let mut target = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(1600, 960)
        .write_to(&mut target, image::ImageFormat::Png)
        .unwrap();
    let bytes = target.into_inner();
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as usize;
        let b = *chunk.get(1).unwrap_or(&0) as usize;
        let c = *chunk.get(2).unwrap_or(&0) as usize;
        out.push(TABLE[a >> 2] as char);
        out.push(TABLE[((a & 3) << 4) | (b >> 4)] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((b & 15) << 2) | (c >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[c & 63] as char
        } else {
            '='
        });
    }
    out
}
#[tokio::test]
#[ignore = "requires the isolated Reports user-render fixture launcher"]
async fn actual_reports_strict_dto_and_material_source_recheck_gate_durable_cert_visuals() {
    let base = std::env::var("CERTIFICATIONS_REPORTS_RENDER_FIXTURE_URL")
        .expect("explicit fixture URL required");
    let parsed = reqwest::Url::parse(&base).unwrap();
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert!(
        parsed
            .port()
            .is_some_and(|port| port != 8109 && port != 80 && port != 443)
    );
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    let client = HttpReports::client(&base, http.clone());
    let input = CreateRenderJobInput {
        template_id: "user-bar".into(),
        template_version: 1,
        mapping: BTreeMap::from([
            ("category".into(), vec!["provider".into()]),
            ("value".into(), vec!["tokens".into()]),
        ]),
        config: json!({}),
        source: RenderSource {
            project: "cortex".into(),
            report: "token-usage".into(),
            dataset: "tokens-by-provider".into(),
            filters: BTreeMap::new(),
            lang: Some("en".into()),
        },
        width: 800,
        height: 480,
        scale: 2,
        ttl_seconds: Some(300),
    };
    let CreateRenderJobOutcome::Created(direct) =
        client.create_render_job(ALICE, &input).await.unwrap()
    else {
        panic!("fixture quota exhausted")
    };
    assert!(!direct.rows.is_empty());
    assert_eq!(
        client
            .get_render_job(ALICE, &direct.job_id)
            .await
            .unwrap()
            .rows,
        direct.rows
    );
    assert_eq!(
        client
            .get_render_job(BOB, &direct.job_id)
            .await
            .unwrap_err()
            .0
            .as_u16(),
        404
    );
    client
        .delete_render_job(ALICE, &direct.job_id, true)
        .await
        .unwrap();
    // This is the real Reports strict DTO, not a permissive request double.
    let mut obsolete = serde_json::to_value(&input).unwrap();
    obsolete["originating_scope"] = json!("caller-controlled");
    let response = http
        .post(format!("{base}/me/render_jobs"))
        .header("x-uuid", ALICE)
        .json(&obsolete)
        .send()
        .await
        .unwrap();
    assert!(matches!(response.status().as_u16(), 400 | 422));
    let mut store = Store::fixture().await;
    store.reports = client.clone();
    let fsm = MemoryFsm::opaque();
    store.fsm = fsm.clone();
    let draft = DraftSchema {
        schema_name: "question-v2".into(),
        version: 2,
        description: "Fixture".into(),
        fields: schemas::BUILTIN_FIELDS
            .iter()
            .filter(|(name, version, _, _, _)| *name == "question-v2" && *version == 2)
            .map(|(_, _, path, kind, required)| SchemaField {
                field_path: (*path).into(),
                field_type: (*kind).into(),
                is_required: *required,
                description: String::new(),
            })
            .collect(),
    };
    schemas::save_draft(&store.db, &draft).await.unwrap();
    schemas::publish(&store.db, "question-v2", 2).await.unwrap();
    let owner = CallerIdentity {
        user_id: ALICE.into(),
        access_level: 3,
        display_name: None,
    };
    let study = studies::create_study(
        &store,
        &owner,
        serde_json::from_value(json!({"title":"Linked renderer fixture"})).unwrap(),
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO sources(id,owner_id,study_id,filename,mime_type,size_bytes,source_kind,status,selection_kind,selection_spec,is_restricted,external_ref,created_at,updated_at) VALUES('fixture-source',$1,$2,'Dataset','text/plain',0,'report','ready','all','',0,'cortex/token-usage/tokens-by-provider',1,1)").bind(ALICE).bind(&study.id).execute(&store.db).await.unwrap();
    let question=authoring::create_question(&store,&owner,&study.id,serde_json::from_value(json!({"language":"en","prompt":"Which provider uses tokens?","alternatives":[{"id":"a","text":"Alpha"},{"id":"b","text":"Beta"}],"correct_id":"a","explanation":"Fixture source."})).unwrap()).await.unwrap();
    let request = serde_json::from_value(serde_json::to_value(&input).unwrap()).unwrap();
    let PreparedVisualJobOutcome::Created(prepared) =
        authoring::prepare_question_visual_job(&store, &owner, &study.id, &question.id, request)
            .await
            .unwrap()
    else {
        panic!("fixture quota exhausted")
    };
    let upload = authoring::UploadVisualInput {
        question_version_id: question.version_id.clone(),
        render_job_id: prepared.render_job.job_id.clone(),
        expected_width: Some(800),
        expected_height: Some(480),
        expected_scale: Some(2),
        png_base64: png(),
    };
    let docs = certifications_api::dal::memory_docs(&store.docs).unwrap();
    let before_docs = docs.len();
    let before_puts = fsm.put_count();
    let policy =
        format!("{base}/projects/cortex/admin/reports/token-usage/datasets/tokens-by-provider");
    let set_policy = |visibility: &str| json!({"data_tier":"sample","visibility":visibility,"calculation_id":"tokens-by-provider","calculation_version":1});
    http.put(&policy)
        .header("x-reports-service-key", "test-service-key")
        .json(&set_policy("restricted"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let revoked =
        authoring::upload_question_visual(&store, &owner, &study.id, &question.id, upload.clone())
            .await;
    http.put(&policy)
        .header("x-reports-service-key", "test-service-key")
        .json(&set_policy("public"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(revoked.unwrap_err().0.as_u16(), 404);
    assert_eq!(docs.len(), before_docs);
    assert_eq!(fsm.put_count(), before_puts);
    http.post(format!("{base}/projects/cortex/admin/ingest/telemetry_event")).header("x-reports-service-key","test-service-key").header("x-reports-fixture","cert73-snapshot-change")
      .json(&json!({"schema_version":1,"records":[{"idempotency_key":"cert73-change","event_time":"2026-12-12T00:00:00Z","payload":{"request_id":"cert73-change","day":"2026-12-12","tier_requested":2,"provider":"gamma","model":"m3","total_tokens":30,"latency_ms":90,"success":true,"error_type":null}}]})).send().await.unwrap().error_for_status().unwrap();
    let changed =
        authoring::upload_question_visual(&store, &owner, &study.id, &question.id, upload.clone())
            .await;
    http.delete(format!("{base}/admin/fixtures/cert73-snapshot-change"))
        .header("x-reports-service-key", "test-service-key")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(changed.unwrap_err().0.as_u16(), 409);
    assert_eq!(docs.len(), before_docs);
    assert_eq!(fsm.put_count(), before_puts);
    // A changed source requires a new, explicitly prepared snapshot. An old
    // rejected job does not become a new authority through a client retry.
    client
        .delete_render_job(ALICE, &prepared.render_job.job_id, true)
        .await
        .unwrap();
    let request = serde_json::from_value(serde_json::to_value(&input).unwrap()).unwrap();
    let PreparedVisualJobOutcome::Created(refreshed) =
        authoring::prepare_question_visual_job(&store, &owner, &study.id, &question.id, request)
            .await
            .unwrap()
    else {
        panic!("fixture quota exhausted")
    };
    let mut upload = upload;
    upload.render_job_id = refreshed.render_job.job_id.clone();
    let saved =
        authoring::upload_question_visual(&store, &owner, &study.id, &question.id, upload.clone())
            .await
            .unwrap();
    assert_eq!(
        client
            .get_render_job(ALICE, &refreshed.render_job.job_id)
            .await
            .unwrap_err()
            .0
            .as_u16(),
        404
    );
    let puts = fsm.put_count();
    let stored_docs = docs.len();
    let retry = authoring::upload_question_visual(&store, &owner, &study.id, &question.id, upload)
        .await
        .unwrap();
    assert_eq!(retry.id, saved.id);
    assert_eq!(fsm.put_count(), puts);
    assert_eq!(docs.len(), stored_docs);
    // Detached sources cannot remove durable visual publication restrictions.
    studies::delete_source(&store, &owner, &study.id, "fixture-source")
        .await
        .unwrap();
    http.put(&policy)
        .header("x-reports-service-key", "test-service-key")
        .json(&set_policy("restricted"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let denied = certifications_api::domain::catalog::publish_study_quiz(
        &store,
        &owner,
        &study.id,
        None,
        None,
        Some("en"),
    )
    .await;
    http.put(&policy)
        .header("x-reports-service-key", "test-service-key")
        .json(&set_policy("public"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(denied.unwrap_err().0.as_u16(), 422);
    sqlx::query("DELETE FROM question_visual_report_sources WHERE visual_id=$1")
        .bind(&saved.id)
        .execute(&store.db)
        .await
        .unwrap();
    assert!(
        certifications_api::domain::catalog::publish_study_quiz(
            &store,
            &owner,
            &study.id,
            None,
            None,
            Some("en")
        )
        .await
        .unwrap_err()
        .1
        .starts_with("unverified_visual_source")
    );
    sqlx::query("INSERT INTO question_visual_report_sources(visual_id,source_external_ref) VALUES($1,'cortex/token-usage/tokens-by-provider')").bind(&saved.id).execute(&store.db).await.unwrap();
    let published = certifications_api::domain::catalog::publish_study_quiz(
        &store,
        &owner,
        &study.id,
        None,
        None,
        Some("en"),
    )
    .await
    .unwrap();
    assert_eq!(published.questions.len(), 1);
}
