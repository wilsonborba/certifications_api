//! Real SQL workflow with local HTTP doubles for the published upstream contracts.
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Multipart, Path, State},
    http::{HeaderMap, Request, StatusCode},
    routing::{get, post},
};
use certifications_api::{
    core::Settings,
    dal::{
        Store,
        annotations::Annotations,
        documents::Documents,
        fsm::sha256_hex,
        schemas::{self, DraftSchema, SchemaField},
    },
    domain::{
        auth::CallerIdentity,
        authoring, catalog,
        generations::{self, QUESTION_SCHEMA_NAME, QUESTION_SCHEMA_VERSION, StartGenerationInput},
        quotas::QuotaCache,
        studies::{self, PreparedStudyInput},
    },
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const SOURCE: &[u8] = b"ATP supplies cellular energy.\n";
#[derive(Clone, Default)]
struct Upstream {
    media: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    calls: Arc<Mutex<Vec<String>>>,
}
async fn file_meta(headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["x-uuid"], "delivery-owner");
    Json(
        json!({"file_id":"file-one","size":SOURCE.len(),"checksum":sha256_hex(SOURCE),"content_type":"text/plain","status":"ready"}),
    )
}
async fn file_bytes(headers: HeaderMap) -> Vec<u8> {
    assert_eq!(headers["x-uuid"], "delivery-owner");
    SOURCE.to_vec()
}
async fn note(headers: HeaderMap) -> Json<Value> {
    assert_eq!(headers["x-uuid"], "delivery-owner");
    Json(
        json!({"representations":[{"representation":"typed","revision_id":"rev-one","document":{"blocks":[{"kind":"paragraph","spans":[{"text":"ATP supplies cellular energy."}]}]}}]}),
    )
}
async fn put_media(
    State(state): State<Upstream>,
    headers: HeaderMap,
    mut form: Multipart,
) -> (StatusCode, Json<Value>) {
    assert_eq!(headers["authorization"], "Bearer fixture-key");
    assert!(headers.get("x-fsm-key").is_none());
    let mut bytes = None;
    let mut force = false;
    while let Some(field) = form.next_field().await.unwrap() {
        match field.name().unwrap_or("") {
            "file" => {
                assert_eq!(field.content_type(), Some("text/plain"));
                assert_eq!(field.file_name(), Some("source.txt"));
                bytes = Some(field.bytes().await.unwrap().to_vec());
            }
            "force" => {
                assert_eq!(field.text().await.unwrap(), "false");
                force = true;
            }
            "album" => {
                assert_eq!(field.text().await.unwrap(), "certifications");
            }
            _ => panic!("unexpected multipart field"),
        }
    }
    assert!(force);
    let key = uuid::Uuid::new_v4().to_string();
    state
        .media
        .lock()
        .unwrap()
        .insert(key.clone(), bytes.unwrap());
    state.calls.lock().unwrap().push("media-upload".into());
    (StatusCode::CREATED, Json(json!({"item":{"key":key}})))
}
async fn media(
    State(state): State<Upstream>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Vec<u8> {
    assert_eq!(headers["authorization"], "Bearer fixture-key");
    state.media.lock().unwrap().get(&key).unwrap().clone()
}
async fn delete_media(
    State(state): State<Upstream>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> StatusCode {
    assert_eq!(headers["authorization"], "Bearer fixture-key");
    state.media.lock().unwrap().remove(&key);
    StatusCode::NO_CONTENT
}
async fn cortex_file(State(state): State<Upstream>, request: Request<Body>) -> Json<Value> {
    assert_eq!(request.headers()["x-uuid"], "delivery-owner");
    let body = to_bytes(request.into_body(), 1024 * 1024).await.unwrap();
    assert!(body.windows(SOURCE.len()).any(|part| part == SOURCE));
    state.calls.lock().unwrap().push("cortex-file".into());
    Json(json!({"data":{"file_id":"temporary-one"}}))
}
async fn cortex_chat(
    State(state): State<Upstream>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Json<Value> {
    assert_eq!(headers["x-uuid"], "delivery-owner");
    assert_eq!(input["app_id"], "certifications");
    assert_eq!(input["model_id"], "cortex-t0");
    assert_eq!(input["temporary"], true);
    assert_eq!(input["stream"], false);
    assert_eq!(input["file_ids"], json!(["temporary-one"]));
    let prompt = input["text"].as_str().unwrap();
    let source_id = prompt
        .split("File mapping:\nCertifications source ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    let questions = json!([{"prompt":"What does ATP supply?","alternatives":[{"id":"a","text":"Cellular energy"},{"id":"b","text":"Stone"}],"correct_id":"a","explanation":"ATP supplies cellular energy.","source_id":source_id,"citation_ref":"passage-1"}]);
    state.calls.lock().unwrap().push("cortex-chat".into());
    Json(
        json!({"data":{"session_id":"session-one","output_id":"output-one","status":"done","text":questions.to_string()}}),
    )
}
fn settings(base: &str, database_url: String) -> Settings {
    Settings {
        host: "127.0.0.1".into(),
        port: 0,
        development: false,
        database_url,
        redis_url: String::new(),
        redis_namespace: "fixture:".into(),
        couch_url: String::new(),
        couch_database: String::new(),
        couch_user: String::new(),
        couch_password: String::new(),
        fsm_url: base.into(),
        fsm_key: "fixture-key".into(),
        fsm_app_name: "certifications".into(),
        annotations_url: base.into(),
        cortex_url: base.into(),
        reports_url: String::new(),
        gateway_url: String::new(),
        certifications_service_key: String::new(),
        clamav: Default::default(),
    }
}
async fn workflow(postgres: Option<String>) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::ERROR)
        .try_init();
    let state = Upstream::default();
    let app = Router::new()
        .route("/me/files/file-one", get(file_meta))
        .route("/me/files/file-one/content", get(file_bytes))
        .route("/me/notes/note-one", get(note))
        .route("/certifications/media", post(put_media))
        .route(
            "/certifications/media/{key}",
            get(media).delete(delete_media),
        )
        .route("/files", post(cortex_file))
        .route("/chats", post(cortex_chat))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let fixture = Store::fixture().await;
    let postgres_mode = postgres.is_some();
    let mut store = if let Some(url) = postgres {
        // Startup must reject an unprovisioned database without creating tables.
        assert!(Store::connect(&settings(&base, url.clone())).await.is_err());
        let db = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        let tables: i64 =
            sqlx::query_scalar("SELECT count(*) FROM pg_tables WHERE schemaname='public'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(tables, 0);
        for name in std::fs::read_dir("migrations")
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "sql"))
            .collect::<std::collections::BTreeSet<_>>()
        {
            sqlx::raw_sql(&std::fs::read_to_string(name).unwrap())
                .execute(&db)
                .await
                .unwrap();
        }
        db.close().await;
        Store::connect(&settings(&base, url)).await.unwrap()
    } else {
        Store::fixture().await
    };
    store.docs = Documents::Memory(Documents::memory());
    store.scanner = fixture.scanner;
    store.annotations = Some(Annotations::new(&base).unwrap());
    store.fsm = certifications_api::dal::fsm::HttpFsm::client(
        &base,
        "fixture-key",
        "certifications",
        reqwest::Client::new(),
    )
    .unwrap();
    store.cortex =
        certifications_api::dal::cortex::HttpCortex::client(&base, reqwest::Client::new());
    let draft = DraftSchema {
        schema_name: QUESTION_SCHEMA_NAME.into(),
        version: QUESTION_SCHEMA_VERSION,
        description: String::new(),
        fields: [
            ("prompt", "string"),
            ("alternatives", "array"),
            ("correct_id", "string"),
            ("explanation", "string"),
            ("citation_ref", "string"),
            ("visual_ids", "array"),
        ]
        .into_iter()
        .map(|(path, kind)| SchemaField {
            field_path: path.into(),
            field_type: kind.into(),
            is_required: true,
            description: String::new(),
        })
        .collect(),
    };
    if !postgres_mode {
        schemas::save_draft(&store.db, &draft).await.unwrap();
        schemas::publish(&store.db, QUESTION_SCHEMA_NAME, QUESTION_SCHEMA_VERSION)
            .await
            .unwrap();
    } else {
        schemas::check_builtin_contracts(&store.db).await.unwrap();
    }
    let caller = CallerIdentity {
        user_id: "delivery-owner".into(),
        access_level: 3,
        display_name: None,
    };
    let quotas = QuotaCache::default();
    for external_ref in [
        "annotations:file:file-one",
        "annotations:note:note-one:typed:rev-one",
    ] {
        let input:PreparedStudyInput=serde_json::from_value(json!({"title":"Cell energy","config":{"language":"en","count":1},"sources":[{"filename":"source.txt","mime_type":"text/plain","size_bytes":SOURCE.len(),"sha256":sha256_hex(SOURCE),"fsm_ref":"foreign-annotations-key","external_ref":external_ref}]})).unwrap();
        let study = studies::create_prepared_study(&store, &caller, input, &quotas, true)
            .await
            .unwrap();
        assert_ne!(study.sources[0].fsm_ref, "foreign-annotations-key");
        assert_eq!(study.sources[0].external_ref, external_ref);
        assert_eq!(study.config.unwrap().count, 1);
        let job = generations::start_generation(
            &store,
            &caller,
            &study.study.id,
            StartGenerationInput {
                launch_intent: None,
                language: "en".into(),
                count: 1,
                idempotency_key: uuid::Uuid::new_v4().to_string(),
                quiz_id: None,
            },
        )
        .await
        .unwrap();
        let done = generations::process_job(&store, &caller, &job.id)
            .await
            .unwrap();
        assert_eq!(done.status, "completed");
        let questions = authoring::list_study_questions(&store, &caller, &study.study.id)
            .await
            .unwrap();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].prompt, "What does ATP supply?");
        let published =
            catalog::publish_study_quiz(&store, &caller, &study.study.id, None, None, Some("en"))
                .await
                .unwrap();
        assert_eq!(published.questions.len(), 1);
    }
    {
        let calls = state.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|s| s.as_str() == "media-upload")
                .count(),
            2
        );
        assert_eq!(
            calls.iter().filter(|s| s.as_str() == "cortex-chat").count(),
            2
        );
    }
    if postgres_mode {
        let manual = studies::create_study(
            &store,
            &caller,
            studies::CreateStudyInput {
                title: "Manual PG lifecycle".into(),
                description: String::new(),
            },
        )
        .await
        .unwrap();
        let question: authoring::CreateQuestionInput=serde_json::from_value(json!({"prompt":"How many sides has a hexagon?","alternatives":[{"id":"a","text":"Six"},{"id":"b","text":"Three"}],"correct_id":"a","explanation":"A hexagon has six sides."})).unwrap();
        authoring::create_question(&store, &caller, &manual.id, question)
            .await
            .unwrap();
        let saved = studies::get_study(&store, &caller, &manual.id, &QuotaCache::default())
            .await
            .unwrap();
        assert_eq!(saved.study.status, "active");
        assert_eq!(saved.study.expires_at, None);
        sqlx::query("UPDATE studies SET status='draft',expires_at=1 WHERE id=$1")
            .bind(&manual.id)
            .execute(&store.db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/022_v2_manual_study_lifecycle.sql"
        ))
        .execute(&store.db)
        .await
        .unwrap();
        assert_eq!(
            studies::get_study(&store, &caller, &manual.id, &QuotaCache::default())
                .await
                .unwrap()
                .study
                .status,
            "active"
        );
        sqlx::query("UPDATE studies SET status='expired' WHERE id=$1")
            .bind(&manual.id)
            .execute(&store.db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/022_v2_manual_study_lifecycle.sql"
        ))
        .execute(&store.db)
        .await
        .unwrap();
        assert!(
            studies::get_study(&store, &caller, &manual.id, &QuotaCache::default())
                .await
                .is_err()
        );
        let migration = include_str!("../migrations/019_v2_builtin_document_contracts.sql");
        let before:i64=sqlx::query_scalar("SELECT published_at FROM schema_versions WHERE schema_name='question-v2' AND version=2").fetch_one(&store.db).await.unwrap();
        sqlx::raw_sql(migration).execute(&store.db).await.unwrap();
        let after:i64=sqlx::query_scalar("SELECT published_at FROM schema_versions WHERE schema_name='question-v2' AND version=2").fetch_one(&store.db).await.unwrap();
        assert_eq!(before, after);
        sqlx::query("UPDATE schema_fields SET field_type='object' WHERE schema_name='question-v2' AND version=2 AND field_path='prompt'").execute(&store.db).await.unwrap();
        assert!(schemas::check_builtin_contracts(&store.db).await.is_err());
        assert!(sqlx::raw_sql(migration).execute(&store.db).await.is_err());
        sqlx::query("UPDATE schema_fields SET field_type='string' WHERE schema_name='question-v2' AND version=2 AND field_path='prompt'").execute(&store.db).await.unwrap();
        schemas::check_builtin_contracts(&store.db).await.unwrap();
    }
    store.db.close().await;
    task.abort();
}
#[tokio::test]
async fn prepared_file_and_note_complete_generation_review_and_publish() {
    workflow(None).await;
}
#[tokio::test]
#[ignore = "requires a fresh disposable PostgreSQL container"]
async fn postgres_prepared_file_and_note_complete_generation_review_and_publish() {
    let url = std::env::var("CERTIFICATIONS_ISOLATED_DELIVERY_DATABASE_URL")
        .expect("isolated fixture URL required");
    let parsed = reqwest::Url::parse(&url).unwrap();
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed.username(), "certifications_fixture");
    assert_eq!(parsed.path(), "/certifications_delivery_test");
    assert!(parsed.password().is_none());
    assert_ne!(parsed.port(), Some(5432));
    workflow(Some(url)).await;
}

#[tokio::test]
async fn prepared_copy_rejects_stale_revision_wrong_digest_and_unscoped_refs_before_upload() {
    let app = Router::new().route("/me/notes/note-one", get(note));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut store = Store::fixture().await;
    store.annotations = Some(Annotations::new(&base).unwrap());
    let memory = certifications_api::dal::fsm::MemoryFsm::opaque();
    store.fsm = memory.clone();
    let caller = CallerIdentity {
        user_id: "delivery-owner".into(),
        access_level: 3,
        display_name: None,
    };
    for (reference, hash, status) in [
        (
            "annotations:note:note-one:typed:old-revision",
            sha256_hex(SOURCE),
            409,
        ),
        (
            "annotations:note:note-one:typed:rev-one",
            "0".repeat(64),
            409,
        ),
        ("https://untrusted.invalid/source", sha256_hex(SOURCE), 422),
    ] {
        let input=serde_json::from_value(json!({"title":"Test","sources":[{"filename":"source.txt","mime_type":"text/plain","size_bytes":SOURCE.len(),"sha256":hash,"fsm_ref":"foreign-key","external_ref":reference}]})).unwrap();
        let err =
            studies::create_prepared_study(&store, &caller, input, &QuotaCache::default(), true)
                .await
                .unwrap_err();
        assert_eq!(err.0.as_u16(), status);
        assert_eq!(memory.put_count(), 0);
    }
    task.abort();
}
