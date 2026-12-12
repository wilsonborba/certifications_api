use certifications_api::{
    dal::{
        Store,
        embeddings::{DIMENSIONS, EmbeddingClient, Pending},
        new_id,
    },
    domain::{
        catalog::{self, CatalogQuestionQuery},
        semantic_search,
    },
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::Notify;

fn vector(index: usize) -> Vec<f64> {
    let mut vector = vec![0.0; DIMENSIONS];
    vector[index] = 1.0;
    vector
}
fn meaning(text: &str) -> usize {
    let lower = text.to_lowercase();
    if lower.contains("hexagon") || lower.contains("six edges") {
        0
    } else if lower.contains("deck") || lower.contains("rectangular") {
        1
    } else if lower.contains("moon") {
        2
    } else {
        3
    }
}
#[derive(Default)]
struct Embed {
    calls: AtomicUsize,
    inputs: Mutex<Vec<String>>,
    failed: AtomicBool,
    block: AtomicBool,
    started: Notify,
    release: Notify,
}
impl EmbeddingClient for Embed {
    fn profile(&self) -> Option<&str> {
        Some("fixture-profile")
    }
    fn query<'a>(&'a self, text: &'a str) -> Pending<'a> {
        Box::pin(async move {
            if self.failed.load(Ordering::SeqCst) {
                None
            } else {
                Some(vector(meaning(text)))
            }
        })
    }
    fn document<'a>(&'a self, title: &'a str, body: &'a str) -> Pending<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inputs.lock().unwrap().push(format!("{title}\n{body}"));
            if self.block.load(Ordering::SeqCst) {
                self.started.notify_one();
                self.release.notified().await;
            }
            if self.failed.load(Ordering::SeqCst) {
                None
            } else {
                Some(vector(meaning(body)))
            }
        })
    }
}
async fn seed(store: &Store, visibility: &str, prompt: &str) -> (String, String, String) {
    sqlx::query("INSERT INTO schema_versions(schema_name,version,status,created_at) VALUES('v2_question',1,'published',50000) ON CONFLICT(schema_name,version) DO NOTHING")
        .execute(&store.db).await.unwrap();
    let quiz = new_id();
    let version = new_id();
    let question = new_id();
    let qv = new_id();
    let doc = new_id();
    sqlx::query("INSERT INTO quizzes(id,owner_id,study_id,visibility,lifecycle_status,active_version_id,created_at,updated_at)
  VALUES($1,'semantic-fixture',NULL,$2,'active','',50000,50000)")
  .bind(&quiz).bind(visibility).execute(&store.db).await.unwrap();
    sqlx::query("INSERT INTO quiz_versions(id,quiz_id,version_num,title,created_at) VALUES($1,$2,1,'Public QA fixture',50000)")
  .bind(&version).bind(&quiz).execute(&store.db).await.unwrap();
    sqlx::query("INSERT INTO questions(id,owner_id,origin,created_at) VALUES($1,'semantic-fixture','supplied_by_creator',50000)")
  .bind(&question).execute(&store.db).await.unwrap();
    sqlx::query("INSERT INTO question_versions(id,question_id,version_num,language,schema_name,schema_version,couch_doc_id,created_at)
   VALUES($1,$2,1,'en','v2_question',1,$3,50000)")
  .bind(&qv).bind(&question).bind(&doc).execute(&store.db).await.unwrap();
    sqlx::query("INSERT INTO quiz_version_questions(quiz_version_id,position,question_version_id) VALUES($1,0,$2)")
  .bind(&version).bind(&qv).execute(&store.db).await.unwrap();
    sqlx::query("UPDATE quizzes SET active_version_id=$1 WHERE id=$2")
        .bind(&version)
        .bind(&quiz)
        .execute(&store.db)
        .await
        .unwrap();
    store.docs.put_immutable(&doc,&json!({"prompt":prompt,
  "alternatives":[{"id":"a","text":"First visible choice","correct":true,"private":"PRIVATE_ALT_CANARY"},{"id":"b","text":"Second visible choice"}],
  "correct_id":"PRIVATE_KEY_CANARY","explanation":"PRIVATE_EXPLANATION_CANARY","citation_ref":"PRIVATE_CITATION_CANARY"})).await.unwrap();
    (quiz, version, qv)
}
async fn rebuild(store: &Store) {
    let result = catalog::rebuild_public_question_search_batch(store, None, 100, true)
        .await
        .unwrap();
    assert!(result.failed_quiz_id.is_none());
}
fn query(text: &str) -> CatalogQuestionQuery {
    CatalogQuestionQuery {
        q: Some(text.into()),
        language: None,
        origin: None,
        limit: Some(20),
        offset: Some(0),
    }
}
async fn index(store: &Store) {
    for _ in 0..20 {
        if !semantic_search::index_one(store).await.unwrap() {
            break;
        }
    }
}

#[tokio::test]
async fn paraphrase_public_only_idempotent_backfill_and_provider_outage() {
    let mut store = Store::fixture().await;
    let embeddings = Arc::new(Embed::default());
    store.embeddings = embeddings.clone();
    let (_, _, hexagon) = seed(&store, "public", "Which figure is a hexagon?").await;
    let (_, _, deck) = seed(&store, "public", "What is the area of a rectangular deck?").await;
    seed(&store, "private", "PRIVATE_QUESTION_CANARY moon").await;
    rebuild(&store).await;
    index(&store).await;
    assert_eq!(embeddings.calls.load(Ordering::SeqCst), 2);
    let input = embeddings.inputs.lock().unwrap().join("\n");
    for private in [
        "PRIVATE_QUESTION_CANARY",
        "PRIVATE_KEY_CANARY",
        "PRIVATE_EXPLANATION_CANARY",
        "PRIVATE_CITATION_CANARY",
        "PRIVATE_ALT_CANARY",
    ] {
        assert!(!input.contains(private));
    }
    let result = catalog::list_catalog_questions(&store, query("six edges"))
        .await
        .unwrap();
    assert_eq!(result.items[0].question_version_id, hexagon);
    assert_eq!(result.items.len(), 1);
    let result = catalog::list_catalog_questions(&store, query("rectangular deck"))
        .await
        .unwrap();
    assert_eq!(result.items[0].question_version_id, deck);
    rebuild(&store).await;
    index(&store).await;
    assert_eq!(embeddings.calls.load(Ordering::SeqCst), 2);
    embeddings.failed.store(true, Ordering::SeqCst);
    let result = catalog::list_catalog_questions(&store, query("hexagon"))
        .await
        .unwrap();
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].question_version_id, hexagon);
}

#[tokio::test]
async fn delayed_provider_cannot_restore_withdrawn_public_data() {
    let mut store = Store::fixture().await;
    let embeddings = Arc::new(Embed::default());
    store.embeddings = embeddings.clone();
    let (quiz, _, _) = seed(&store, "public", "A hexagon question").await;
    rebuild(&store).await;
    embeddings.block.store(true, Ordering::SeqCst);
    let indexing = tokio::spawn({
        let store = store.clone();
        async move { semantic_search::index_one(&store).await.unwrap() }
    });
    embeddings.started.notified().await;
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(&quiz)
        .execute(&store.db)
        .await
        .unwrap();
    rebuild(&store).await;
    embeddings.release.notify_one();
    assert!(indexing.await.unwrap());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public_question_embeddings")
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn shared_public_version_has_one_vector_and_deduplicates_before_paging() {
    let mut store = Store::fixture().await;
    let embeddings = Arc::new(Embed::default());
    store.embeddings = embeddings.clone();
    let (origin, origin_version, qv) = seed(&store, "public", "Hexagon source").await;
    let (copy, copy_version, _) = seed(&store, "public", "A rectangular deck").await;
    sqlx::query("INSERT INTO quiz_version_questions(quiz_version_id,position,question_version_id,source_scope,origin_quiz_id,origin_quiz_version_id)
  VALUES($1,1,$2,'reused_public_question_version',$3,$4)")
  .bind(&copy_version).bind(&qv).bind(&origin).bind(&origin_version).execute(&store.db).await.unwrap();
    rebuild(&store).await;
    index(&store).await;
    assert_eq!(embeddings.calls.load(Ordering::SeqCst), 2);
    let mut input = query("six edges");
    input.limit = Some(1);
    let page = catalog::list_catalog_questions(&store, input)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(!page.has_more);
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(&origin)
        .execute(&store.db)
        .await
        .unwrap();
    rebuild(&store).await;
    assert_eq!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(&copy)
        .execute(&store.db)
        .await
        .unwrap();
    rebuild(&store).await;
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn stale_cache_and_language_filters_cannot_expose_private_membership() {
    let mut store = Store::fixture().await;
    store.embeddings = Arc::new(Embed::default());
    let (quiz, _, _) = seed(&store, "public", "Hexagon source").await;
    rebuild(&store).await;
    index(&store).await;
    let mut input = query("six edges");
    input.language = Some("th".into());
    assert!(
        catalog::list_catalog_questions(&store, input)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    // Even if a mutation bypassed the projection hook, current eligibility wins.
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(&quiz)
        .execute(&store.db)
        .await
        .unwrap();
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn unpublished_pending_sources_and_cross_visibility_do_not_enter_retrieval() {
    let mut store = Store::fixture().await;
    let embeddings = Arc::new(Embed::default());
    store.embeddings = embeddings.clone();
    let (draft, _, _) = seed(&store, "public", "DRAFT_CANARY hexagon").await;
    sqlx::query("UPDATE quizzes SET lifecycle_status='draft' WHERE id=$1")
        .bind(&draft)
        .execute(&store.db)
        .await
        .unwrap();
    seed(&store, "private", "PRIVATE_CANARY hexagon").await;
    let (public, _, version) = seed(&store, "public", "Which figure is a hexagon?").await;
    rebuild(&store).await;
    // A pending public projection still supports literal retrieval but cannot
    // invent semantic candidates before its first validated vector is ready.
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        catalog::list_catalog_questions(&store, query("hexagon"))
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    index(&store).await;
    assert_eq!(embeddings.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items[0]
            .question_version_id,
        version
    );
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(&public)
        .execute(&store.db)
        .await
        .unwrap();
    // Even a deliberately stale projection/vector cannot expose a private quiz.
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(
        catalog::list_catalog_questions(&store, query("hexagon"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
#[ignore = "requires explicit approved embedding provider; sends only public dummy facts"]
async fn real_pinned_provider_paraphrase_multilingual_unrelated_and_withdrawal() {
    let url = std::env::var("CERTIFICATIONS_SEMANTIC_TEST_EMBEDDING_URL")
        .expect("explicit provider URL required");
    let mut store = Store::fixture().await;
    store.embeddings = certifications_api::dal::embeddings::HttpEmbeddings::configured(&url);
    assert!(store.embeddings.profile().is_some());
    let (quiz, _, hexagon) = seed(
        &store,
        "public",
        "A regular hexagon has six equal sides. How many edges does it have?",
    )
    .await;
    let (_, _, deck) = seed(
        &store,
        "public",
        "A rectangular deck is eight metres long and three metres wide. What is its area?",
    )
    .await;
    let (_,_,moon)=seed(&store,"public","In a fictional world, the moon Selene has two small companion moons. How many companion moons does Selene have?").await;
    seed(&store, "private", "PRIVATE_QUESTION_CANARY hexagon").await;
    rebuild(&store).await;
    index(&store).await;
    for (text, expected) in [
        ("polygon with half a dozen edges", &hexagon),
        ("surface size of an eight by three patio", &deck),
        ("number of satellites around the imaginary moon", &moon),
        ("polígono regular com meia dúzia de lados", &hexagon),
    ] {
        let results = catalog::list_catalog_questions(&store, query(text))
            .await
            .unwrap();
        assert_eq!(
            &results
                .items
                .first()
                .expect("expected public paraphrase result")
                .question_version_id,
            expected
        );
    }
    assert!(
        catalog::list_catalog_questions(
            &store,
            query("How should a database administrator rotate encryption keys?")
        )
        .await
        .unwrap()
        .items
        .is_empty()
    );
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(&quiz)
        .execute(&store.db)
        .await
        .unwrap();
    rebuild(&store).await;
    assert!(
        catalog::list_catalog_questions(&store, query("polygon with half a dozen edges"))
            .await
            .unwrap()
            .items
            .iter()
            .all(|item| item.question_version_id != hexagon)
    );
}

#[path = "common/postgres_migrations.rs"]
mod postgres_migrations;

#[tokio::test]
#[ignore = "requires the disposable certifications_semantic_test PostgreSQL vector fixture"]
async fn postgres_vector_migration_claim_ranking_and_withdrawal() {
    let url = std::env::var("CERTIFICATIONS_SEMANTIC_TEST_DATABASE_URL")
        .expect("explicit disposable fixture DSN required");
    let parsed = reqwest::Url::parse(&url).unwrap();
    assert_eq!(parsed.scheme(), "postgresql");
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed.username(), "certifications_semantic_fixture");
    assert!(parsed.password().is_none());
    assert_eq!(parsed.path(), "/certifications_semantic_test");
    sqlx::any::install_default_drivers();
    let provision = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT current_database()::text")
            .fetch_one(&provision)
            .await
            .unwrap(),
        "certifications_semantic_test"
    );
    let exists: i64=sqlx::query_scalar("SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='public' AND table_name='public_question_embeddings'").fetch_one(&provision).await.unwrap();
    if exists == 0 {
        // Only this disposable fixture administrator enables the extension.
        // Production migration deliberately does not grant or create it.
        let prerequisite = sqlx::raw_sql(include_str!(
            "../migrations/025_v2_public_question_embeddings.sql"
        ))
        .execute(&provision)
        .await
        .unwrap_err();
        assert!(prerequisite.to_string().contains("administrator"));
        sqlx::query("CREATE EXTENSION vector")
            .execute(&provision)
            .await
            .unwrap();
        for (name, migration) in postgres_migrations::all() {
            sqlx::raw_sql(&migration)
                .execute(&provision)
                .await
                .unwrap_or_else(|error| panic!("fixture migration {name}: {error}"));
        }
        // Migration reruns must not erase existing projections or vectors.
        sqlx::raw_sql(include_str!(
            "../migrations/025_v2_public_question_embeddings.sql"
        ))
        .execute(&provision)
        .await
        .unwrap();
    }
    provision.close().await;
    let settings = fixture_settings(url);
    let fixture = Store::fixture().await;
    let mut store = Store::connect(&settings).await.unwrap();
    store.docs = fixture.docs;
    let embeddings = Arc::new(Embed::default());
    store.embeddings = embeddings.clone();
    let (quiz, _, hexagon) = seed(&store, "public", "Which figure is a hexagon?").await;
    seed(&store, "private", "PRIVATE_CANARY moon").await;
    rebuild(&store).await;
    embeddings.block.store(true, Ordering::SeqCst);
    let copy = store.clone();
    let first = tokio::spawn(async move { semantic_search::index_one(&copy).await.unwrap() });
    embeddings.started.notified().await;
    assert!(!semantic_search::index_one(&store).await.unwrap());
    embeddings.release.notify_one();
    assert!(first.await.unwrap());
    assert_eq!(embeddings.calls.load(Ordering::SeqCst), 1);
    let result = catalog::list_catalog_questions(&store, query("six edges"))
        .await
        .unwrap();
    assert_eq!(result.items[0].question_version_id, hexagon);
    sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
        .bind(&quiz)
        .execute(&store.db)
        .await
        .unwrap();
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    rebuild(&store).await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public_question_embeddings")
        .fetch_one(&store.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    // When explicitly authorized, exercise the exact same PostgreSQL path
    // with real pinned vectors rather than only a deterministic HTTP double.
    if let Ok(url) = std::env::var("CERTIFICATIONS_SEMANTIC_TEST_EMBEDDING_URL") {
        store.embeddings = certifications_api::dal::embeddings::HttpEmbeddings::configured(&url);
        let (quiz, _, version) = seed(
            &store,
            "public",
            "A regular hexagon has six equal sides. How many edges does it have?",
        )
        .await;
        rebuild(&store).await;
        index(&store).await;
        for text in [
            "polygon with half a dozen edges",
            "polígono regular com meia dúzia de lados",
        ] {
            let page = catalog::list_catalog_questions(&store, query(text))
                .await
                .unwrap();
            assert_eq!(page.items[0].question_version_id, version);
        }
        assert!(
            catalog::list_catalog_questions(
                &store,
                query("How should a database administrator rotate encryption keys?")
            )
            .await
            .unwrap()
            .items
            .is_empty()
        );
        sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
            .bind(&quiz)
            .execute(&store.db)
            .await
            .unwrap();
        assert!(
            catalog::list_catalog_questions(&store, query("polygon with half a dozen edges"))
                .await
                .unwrap()
                .items
                .is_empty()
        );
        rebuild(&store).await;
    }
    store.db.close().await;
}

fn fixture_settings(url: String) -> certifications_api::core::Settings {
    certifications_api::core::Settings {
        host: "127.0.0.1".into(),
        port: 0,
        development: false,
        database_url: url,
        redis_url: String::new(),
        redis_namespace: "semantic-fixture:".into(),
        couch_url: String::new(),
        couch_database: String::new(),
        couch_user: String::new(),
        couch_password: String::new(),
        fsm_url: "http://127.0.0.1:1".into(),
        fsm_key: "isolated-fixture".into(),
        fsm_app_name: "certifications".into(),
        annotations_url: "http://127.0.0.1:1".into(),
        cortex_url: "http://127.0.0.1:1".into(),
        reports_url: String::new(),
        gateway_url: String::new(),
        certifications_service_key: String::new(),
        clamav: Default::default(),
    }
}

#[tokio::test]
async fn withdrawal_during_document_read_is_checked_before_returning() {
    use axum::{Json, Router, routing::get};
    use certifications_api::dal::documents::Documents;
    let mut store = Store::fixture().await;
    store.embeddings = Arc::new(Embed::default());
    let (quiz, _, _) = seed(&store, "public", "Which figure is a hexagon?").await;
    rebuild(&store).await;
    index(&store).await;
    let db = store.db.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/fixture/{id}",
        get(move || {
            let db = db.clone();
            let quiz = quiz.clone();
            async move {
                sqlx::query("UPDATE quizzes SET visibility='private' WHERE id=$1")
                    .bind(quiz)
                    .execute(&db)
                    .await
                    .unwrap();
                Json(json!({"prompt":"Which figure is a hexagon?","alternatives":["One","Two"]}))
            }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mut settings = fixture_settings(String::new());
    settings.couch_url = base;
    settings.couch_database = "fixture".into();
    store.docs = Documents::remote(&settings, reqwest::Client::new());
    let result = catalog::list_catalog_questions(&store, query("six edges"))
        .await
        .unwrap();
    assert!(result.items.is_empty());
    server.abort();
}

#[tokio::test]
async fn replaced_current_version_rejects_stale_vector_then_indexes_new_public_text() {
    let mut store = Store::fixture().await;
    store.embeddings = Arc::new(Embed::default());
    let (quiz, _, old) = seed(&store, "public", "Which figure is a hexagon?").await;
    rebuild(&store).await;
    index(&store).await;
    let (_, _, replacement) =
        seed(&store, "private", "What is the area of a rectangular deck?").await;
    let version = new_id();
    sqlx::query("INSERT INTO quiz_versions(id,quiz_id,version_num,title,created_at) VALUES($1,$2,2,'Replacement fixture',50001)").bind(&version).bind(&quiz).execute(&store.db).await.unwrap();
    sqlx::query("INSERT INTO quiz_version_questions(quiz_version_id,position,question_version_id) VALUES($1,0,$2)").bind(&version).bind(&replacement).execute(&store.db).await.unwrap();
    sqlx::query("UPDATE quizzes SET active_version_id=$1 WHERE id=$2")
        .bind(&version)
        .bind(&quiz)
        .execute(&store.db)
        .await
        .unwrap();
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    rebuild(&store).await;
    index(&store).await;
    assert!(
        catalog::list_catalog_questions(&store, query("six edges"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let page = catalog::list_catalog_questions(&store, query("rectangular deck"))
        .await
        .unwrap();
    assert_eq!(page.items[0].question_version_id, replacement);
    let stale: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM public_question_embeddings WHERE question_version_id=$1",
    )
    .bind(&old)
    .fetch_one(&store.db)
    .await
    .unwrap();
    assert_eq!(stale, 0);
}
