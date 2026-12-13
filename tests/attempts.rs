use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use certifications_api::{
    core::Settings,
    dal::{
        Store,
        fsm::MemoryFsm,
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
use tower::ServiceExt;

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

async fn setup_app() -> Router {
    setup_app_with_store().await.0
}

async fn setup_app_with_store() -> (Router, Store) {
    let mut store = Store::fixture().await;
    store.fsm = MemoryFsm::new();
    publish_question_schema(&store).await;

    let test_store = store.clone();
    let app = presentation::router(App {
        store,
        settings: test_settings(),
        quotas: QuotaCache::default(),
        signatures: Default::default(),
    });
    (app, test_store)
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    user: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-uuid", user);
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
async fn taking_never_leaks_keys_grading_and_activity_are_idempotent_with_three_stats_groups() {
    let app = setup_app().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "author-1",
        Some(json!({ "title": "Attempts Quiz" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let sid = study["id"].as_str().unwrap().to_string();

    let (st, q) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/questions"),
        "author-1",
        Some(json!({
            "language": "en",
            "prompt": "Boiling point of water at 1 atm?",
            "alternatives": [
                { "id": "a", "text": "100 C" },
                { "id": "b", "text": "50 C" }
            ],
            "correct_id": "a",
            "explanation": "Water boils at 100 degrees Celsius at sea level."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let qid = q["id"].as_str().unwrap().to_string();

    let (st, pub_q) = call(
        &app,
        "POST",
        &format!("/studies/{sid}/publication"),
        "author-1",
        Some(json!({ "tags": ["physics"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let quiz_id = pub_q["id"].as_str().unwrap().to_string();

    // Start attempt as learner-1.
    let (st, att) = call(
        &app,
        "POST",
        &format!("/quizzes/{quiz_id}/attempts"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let att_id = att["id"].as_str().unwrap().to_string();

    // Whole-response check: keys and explanations NEVER appear before submission.
    let raw_att = att.to_string();
    assert!(!raw_att.contains("correct_id"));
    assert!(!raw_att.contains("100 degrees Celsius"));

    // Results endpoint is blocked before submission.
    let (st, _) = call(
        &app,
        "GET",
        &format!("/attempts/{att_id}/results"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Other user cannot view or answer this private attempt.
    let (st, _) = call(
        &app,
        "GET",
        &format!("/attempts/{att_id}"),
        "other-user",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Idempotent answer save (first wrong, then updated to right).
    let (st, _) = call(
        &app,
        "PUT",
        &format!("/attempts/{att_id}/answers/{qid}"),
        "learner-1",
        Some(json!({ "selected_option_id": "b" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(
        &app,
        "PUT",
        &format!("/attempts/{att_id}/answers/{qid}"),
        "learner-1",
        Some(json!({ "selected_option_id": "a" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Deduplicated activity events.
    let (st, ev_res) = call(
        &app,
        "POST",
        &format!("/attempts/{att_id}/events"),
        "learner-1",
        Some(json!({
            "events": [
                { "dedup_key": "k1", "event_kind": "page_hidden", "occurred_at": 1000 },
                { "dedup_key": "k1", "event_kind": "page_hidden", "occurred_at": 1000 },
                { "dedup_key": "k2", "event_kind": "away_duration", "duration_ms": 2500, "occurred_at": 1003 },
                { "dedup_key": "k3", "event_kind": "page_return", "occurred_at": 1003 }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ev_res["inserted"], 3);

    // Submit idempotently twice.
    let (st, res1) = call(
        &app,
        "POST",
        &format!("/attempts/{att_id}/submit"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, res2) = call(
        &app,
        "POST",
        &format!("/attempts/{att_id}/submit"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(res1["score_correct"], 1);
    assert_eq!(res2["score_correct"], 1);

    // Three stats groups with real denominators (empty group has null percentage, not 0).
    assert_eq!(res1["stats"]["overall"]["percentage"], 100.0);
    assert_eq!(res1["stats"]["supplied_by_creator"]["total"], 1);
    assert_eq!(res1["stats"]["generated_with_cortex"]["total"], 0);
    assert!(res1["stats"]["generated_with_cortex"]["percentage"].is_null());

    // Activity summary is factual and never emits a cheating verdict.
    assert_eq!(res1["activity_summary"]["page_hidden_count"], 1);
    assert_eq!(res1["activity_summary"]["known_away_ms"], 2500);
    assert_eq!(
        res1["activity_summary"]["completeness"],
        "complete_observed"
    );

    // Repeat attempt remains a separate sample and gets a deterministic latest slot.
    let (st, repeated) = call(
        &app,
        "POST",
        &format!("/quizzes/{quiz_id}/attempts"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let repeated_id = repeated["id"].as_str().unwrap();
    let (st, repeated_result) = call(
        &app,
        "POST",
        &format!("/attempts/{repeated_id}/submit"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(repeated_result["score_correct"], 0);
    assert_eq!(repeated_result["score_total"], 1);

    // In-progress attempts remain discoverable and keep their place in sequence.
    let (st, _) = call(
        &app,
        "POST",
        &format!("/quizzes/{quiz_id}/attempts"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // History lists completed attempt.
    let (st, hist) = call(&app, "GET", "/attempts", "learner-1", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hist["items"].as_array().unwrap().len(), 3);
    assert_eq!(hist["total"], 3);
    let mut by_sequence = hist["items"].as_array().unwrap().clone();
    by_sequence.sort_by_key(|item| item["attempt_sequence"].as_i64().unwrap());
    assert_eq!(
        by_sequence
            .iter()
            .map(|item| item["attempt_sequence"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert!(
        by_sequence
            .iter()
            .any(|item| item["status"] == "in_progress")
    );
    assert_eq!(by_sequence[0]["quiz_title"], "Attempts Quiz");
    assert_eq!(by_sequence[0]["quiz_origin"], "supplied_by_creator");
    for (index, item) in by_sequence.iter().enumerate() {
        let previous_score_pct = index.checked_sub(1).and_then(|previous_index| {
            let previous = &by_sequence[previous_index];
            let total = previous["score_total"].as_i64()?;
            if previous["status"] == "completed" && total > 0 {
                Some(previous["score_correct"].as_i64()? as f64 * 100.0 / total as f64)
            } else {
                None
            }
        });
        let current_score_pct = if item["status"] == "completed" {
            let total = item["score_total"].as_i64().unwrap();
            (total > 0)
                .then(|| item["score_correct"].as_i64().unwrap() as f64 * 100.0 / total as f64)
        } else {
            None
        };
        assert_eq!(
            item["previous_attempt_score_pct"].as_f64(),
            previous_score_pct
        );
        assert_eq!(
            item["score_change_percentage_points"].as_f64(),
            current_score_pct
                .zip(previous_score_pct)
                .map(|(current, previous)| current - previous)
        );
    }

    let (st, filtered) = call(
        &app,
        "GET",
        &format!("/attempts?q=Attempts&tag=physics&quiz_id={quiz_id}&started_from=100&started_to=9999999999&limit=5"),
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(filtered["total"], 3);
    assert_eq!(filtered["items"].as_array().unwrap().len(), 3);

    let (st, page_two) = call(&app, "GET", "/attempts?limit=1&offset=1", "learner-1", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(page_two["total"], 3);
    assert_eq!(page_two["items"].as_array().unwrap().len(), 1);
    assert_eq!(page_two["items"][0]["attempt_sequence"], 2);

    let (st, _) = call(
        &app,
        "GET",
        "/attempts?started_from=200&started_to=100",
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    // Status filter: completed only
    let (st, completed_only) =
        call(&app, "GET", "/attempts?status=completed", "learner-1", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(completed_only["total"], 2);
    let comp_items = completed_only["items"].as_array().unwrap();
    assert_eq!(comp_items.len(), 2);
    assert!(comp_items.iter().all(|item| item["status"] == "completed"));
    let mut comp_seqs: Vec<i64> = comp_items
        .iter()
        .map(|item| item["attempt_sequence"].as_i64().unwrap())
        .collect();
    comp_seqs.sort();
    assert_eq!(comp_seqs.len(), 2);

    // Status filter: in_progress only
    let (st, in_progress_only) = call(
        &app,
        "GET",
        "/attempts?status=in_progress",
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(in_progress_only["total"], 1);
    let in_prog_items = in_progress_only["items"].as_array().unwrap();
    assert_eq!(in_prog_items.len(), 1);
    assert_eq!(in_prog_items[0]["status"], "in_progress");
    let in_prog_seq = in_prog_items[0]["attempt_sequence"].as_i64().unwrap();
    assert!(!comp_seqs.contains(&in_prog_seq));
    let mut all_seqs = comp_seqs.clone();
    all_seqs.push(in_prog_seq);
    all_seqs.sort();
    assert_eq!(all_seqs, vec![1, 2, 3]);

    // Status filter: paginated completed
    let (st, comp_page) = call(
        &app,
        "GET",
        "/attempts?status=completed&limit=1&offset=0",
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(comp_page["total"], 2);
    assert_eq!(comp_page["items"].as_array().unwrap().len(), 1);
    assert!(comp_seqs.contains(&comp_page["items"][0]["attempt_sequence"].as_i64().unwrap()));

    // Status filter: invalid status returns 422
    let (st, invalid_status) = call(
        &app,
        "GET",
        "/attempts?status=invalid_val",
        "learner-1",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        invalid_status["error"]
            .as_str()
            .unwrap_or_default()
            .contains("invalid_status")
    );

    let (st, own_stats) = call(&app, "GET", "/attempts/overview", "learner-1", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(own_stats["created_quiz_count"], 0);
    assert_eq!(own_stats["completed_attempt_count"], 2);
    assert_eq!(own_stats["distinct_quizzes_attempted"], 1);
    assert_eq!(own_stats["all_attempt_mean_score_pct"], 50.0);
    assert_eq!(own_stats["all_attempt_score_denominator"], 2);
    let latest_completed = by_sequence
        .iter()
        .rev()
        .find(|item| item["status"] == "completed")
        .unwrap();
    assert_eq!(
        own_stats["latest_attempt_per_quiz_mean_score_pct"],
        latest_completed["score_correct"].as_i64().unwrap() as f64 * 100.0
            / latest_completed["score_total"].as_i64().unwrap() as f64
    );
    assert_eq!(own_stats["latest_attempt_per_quiz_score_denominator"], 1);
    assert_eq!(
        own_stats["question_provenance"]["unclassified"]["attempt_count"],
        2
    );
    assert_eq!(
        own_stats["question_provenance"]["unclassified"]["question_count"],
        2
    );
    assert_eq!(
        own_stats["question_provenance"]["unclassified"]["answered_question_count"],
        1
    );
    assert_eq!(
        own_stats["question_provenance"]["unclassified"]["unanswered_question_count"],
        1
    );
    assert_eq!(
        own_stats["question_provenance"]["unclassified"]["correct_question_count"],
        1
    );
    assert_eq!(
        own_stats["question_provenance"]["unclassified"]["correct_percentage"],
        50.0
    );
    assert_eq!(
        own_stats["question_provenance"]["combined"]["question_count"],
        2
    );

    let (st, other_stats) = call(&app, "GET", "/attempts/overview", "other-user", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(other_stats["completed_attempt_count"], 0);
    assert_eq!(
        other_stats["question_provenance"]["combined"]["question_count"],
        0
    );
    assert!(other_stats["question_provenance"]["combined"]["correct_percentage"].is_null());
    assert!(other_stats["all_attempt_mean_score_pct"].is_null());
    assert_eq!(other_stats["all_attempt_score_denominator"], 0);
    let (st, other_history) = call(&app, "GET", "/attempts", "other-user", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(other_history["total"], 0);
}

#[tokio::test]
async fn provenance_totals_reconcile_correct_wrong_and_unanswered_memberships() {
    let (app, store) = setup_app_with_store().await;

    let (st, origin_study) = call(
        &app,
        "POST",
        "/studies",
        "origin-author",
        Some(json!({"title":"Public question origin"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let origin_study_id = origin_study["id"].as_str().unwrap().to_string();
    let (st, origin_question) = call(
        &app,
        "POST",
        &format!("/studies/{origin_study_id}/questions"),
        "origin-author",
        Some(json!({
            "language":"en",
            "prompt":"Which option is correct?",
            "alternatives":[{"id":"a","text":"Correct"},{"id":"b","text":"Incorrect"}],
            "correct_id":"a",
            "explanation":"The first option is correct.",
            "citation_ref":"MANAGER_PRIVATE_CITATION_REPRODUCED"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let origin_question_id = origin_question["id"].as_str().unwrap().to_string();
    let origin_question_version_id = origin_question["version_id"].as_str().unwrap().to_string();
    let (st, origin_quiz) = call(
        &app,
        "POST",
        &format!("/studies/{origin_study_id}/publication"),
        "origin-author",
        Some(json!({"tags":["public"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let origin_quiz_id = origin_quiz["id"].as_str().unwrap().to_string();
    let origin_quiz_version_id: String =
        sqlx::query_scalar("SELECT active_version_id FROM quizzes WHERE id = $1")
            .bind(&origin_quiz_id)
            .fetch_one(&store.db)
            .await
            .unwrap();

    let (st, target_study) = call(
        &app,
        "POST",
        "/studies",
        "target-author",
        Some(json!({"title":"Mixed source quiz"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let target_study_id = target_study["id"].as_str().unwrap().to_string();
    let mut local_question_ids = Vec::new();
    let mut local_version_ids = Vec::new();
    for prompt in ["Generated membership", "Unclassified membership"] {
        let (st, question) = call(
            &app,
            "POST",
            &format!("/studies/{target_study_id}/questions"),
            "target-author",
            Some(json!({
                "language":"en",
                "prompt":prompt,
                "alternatives":[{"id":"a","text":"Correct"},{"id":"b","text":"Incorrect"}],
                "correct_id":"a",
                "explanation":"The first option is correct."
            })),
        )
        .await;
        assert_eq!(st, StatusCode::CREATED);
        local_question_ids.push(question["id"].as_str().unwrap().to_string());
        local_version_ids.push(question["version_id"].as_str().unwrap().to_string());
    }
    let (st, reused) = call(
        &app,
        "POST",
        &format!("/studies/{target_study_id}/questions/reuse"),
        "target-author",
        Some(json!({"question_version_ids":[origin_question_version_id]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reused["added_count"], 1);
    let target_quiz_id = reused["quiz_id"].as_str().unwrap().to_string();
    let target_quiz_version_id = reused["quiz_version_id"].as_str().unwrap().to_string();

    sqlx::query(
        "UPDATE quiz_version_questions SET source_scope = 'generated_from_current_selected_sources'
         WHERE quiz_version_id = $1 AND question_version_id = $2",
    )
    .bind(&target_quiz_version_id)
    .bind(&local_version_ids[0])
    .execute(&store.db)
    .await
    .unwrap();

    let (st, published) = call(
        &app,
        "POST",
        &format!("/studies/{target_study_id}/publication"),
        "target-author",
        Some(json!({"tags":["mixed"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(published["id"], target_quiz_id);

    let (st, attempt) = call(
        &app,
        "POST",
        &format!("/quizzes/{target_quiz_id}/attempts"),
        "learner-mixed",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let attempt_id = attempt["id"].as_str().unwrap().to_string();
    for (question_id, selected) in [(&local_question_ids[0], "a"), (&origin_question_id, "b")] {
        let (st, _) = call(
            &app,
            "PUT",
            &format!("/attempts/{attempt_id}/answers/{question_id}"),
            "learner-mixed",
            Some(json!({"selected_option_id":selected})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, result) = call(
        &app,
        "POST",
        &format!("/attempts/{attempt_id}/submit"),
        "learner-mixed",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(result["score_correct"], 1);
    assert_eq!(result["score_total"], 3);

    let (st, reviewed) = call(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}/results"),
        "learner-mixed",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let reused_result = reviewed["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|question| question["question_id"] == origin_question_id)
        .unwrap();
    assert_eq!(reused_result["citation_ref"], "");

    let (st, origin_questions) = call(
        &app,
        "GET",
        &format!("/studies/{origin_study_id}/questions"),
        "origin-author",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(origin_questions.to_string().contains("quiz_not_editable"));

    let (st, personal) = call(&app, "GET", "/attempts/overview", "learner-mixed", None).await;
    assert_eq!(st, StatusCode::OK);
    let groups = &personal["question_provenance"];
    assert_eq!(groups["unavailable_attempt_count"], 0);
    assert_eq!(
        groups["generated_from_current_selected_sources"]["attempt_count"],
        1
    );
    assert_eq!(
        groups["generated_from_current_selected_sources"]["question_count"],
        1
    );
    assert_eq!(
        groups["generated_from_current_selected_sources"]["correct_question_count"],
        1
    );
    assert_eq!(
        groups["generated_from_current_selected_sources"]["answered_question_count"],
        1
    );
    assert_eq!(
        groups["generated_from_current_selected_sources"]["unanswered_question_count"],
        0
    );
    assert_eq!(
        groups["reused_public_question_version"]["question_count"],
        1
    );
    assert_eq!(
        groups["reused_public_question_version"]["correct_question_count"],
        0
    );
    assert_eq!(
        groups["reused_public_question_version"]["answered_question_count"],
        1
    );
    assert_eq!(groups["unclassified"]["question_count"], 1);
    assert_eq!(groups["unclassified"]["correct_question_count"], 0);
    assert_eq!(groups["unclassified"]["answered_question_count"], 0);
    assert_eq!(groups["unclassified"]["unanswered_question_count"], 1);
    assert_eq!(groups["combined"]["attempt_count"], 1);
    assert_eq!(groups["combined"]["question_count"], 3);
    assert_eq!(groups["combined"]["correct_question_count"], 1);
    assert_eq!(groups["combined"]["answered_question_count"], 2);
    assert_eq!(groups["combined"]["unanswered_question_count"], 1);
    assert_eq!(groups["combined"]["correct_percentage"], 100.0 / 3.0);

    let (st, public_stats) = call(
        &app,
        "GET",
        &format!("/quizzes/{target_quiz_id}/statistics"),
        "anonymous",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        public_stats["question_provenance"]["combined"]["question_count"],
        3
    );
    assert_eq!(
        public_stats["question_provenance"]["combined"]["correct_question_count"],
        1
    );
    assert_eq!(
        public_stats["question_provenance"]["combined"]["answered_question_count"],
        2
    );
    assert_eq!(
        public_stats["question_provenance"]["combined"]["unanswered_question_count"],
        1
    );
    assert_eq!(origin_question["id"], origin_question_id);
    assert_eq!(
        origin_quiz_version_id,
        sqlx::query_scalar::<_, String>("SELECT active_version_id FROM quizzes WHERE id = $1")
            .bind(&origin_quiz_id)
            .fetch_one(&store.db)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn attempt_monitoring_notice_is_localized_for_en_pt_th_via_header_and_query() {
    let (app, _store) = setup_app_with_store().await;

    let (st, study) = call(
        &app,
        "POST",
        "/studies",
        "owner-lang",
        Some(json!({"title":"Notice localization"})),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let study_id = study["id"].as_str().unwrap();
    let (st, _) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/questions"),
        "owner-lang",
        Some(json!({
            "language": "en",
            "prompt": "What is 2 + 2?",
            "alternatives": [{"id":"a","text":"4"},{"id":"b","text":"5"}],
            "correct_id": "a",
            "explanation": "Two plus two equals four."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, published) = call(
        &app,
        "POST",
        &format!("/studies/{study_id}/publication"),
        "owner-lang",
        Some(json!({"tags":["math"]})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let quiz_id = published["id"].as_str().unwrap();

    async fn call_lang(
        app: &Router,
        method: &str,
        uri: &str,
        uid: &str,
        accept_lang: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("x-uuid", uid);
        if let Some(lang) = accept_lang {
            req = req.header("accept-language", lang);
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(json!({})))
    }

    let en_expected = "Observable browser focus and visibility events are recorded during active attempts without automated cheating verdicts.";
    let pt_expected = "Eventos observáveis de foco e visibilidade do navegador são registrados durante tentativas ativas, sem veredictos automáticos de fraude.";
    let th_expected = "ระบบจะบันทึกเหตุการณ์โฟกัสและการมองเห็นของเบราว์เซอร์ระหว่างทำแบบทดสอบโดยไม่มีการตัดสินทุจริตอัตโนมัติ";

    let (st, started_pt) = call_lang(
        &app,
        "POST",
        &format!("/quizzes/{quiz_id}/attempts"),
        "learner-lang",
        Some("pt-BR,pt;q=0.9,en;q=0.8"),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(started_pt["monitoring_notice"], pt_expected);
    let attempt_id = started_pt["id"].as_str().unwrap();

    let (st, get_default) = call_lang(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}"),
        "learner-lang",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_default["monitoring_notice"], en_expected);

    let (st, get_th_header) = call_lang(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}"),
        "learner-lang",
        Some("th-TH,th;q=0.9"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_th_header["monitoring_notice"], th_expected);

    let (st, get_pt_query_override) = call_lang(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}?lang=pt"),
        "learner-lang",
        Some("en-US"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_pt_query_override["monitoring_notice"], pt_expected);

    let (st, get_th_query) = call_lang(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}?lang=th"),
        "learner-lang",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_th_query["monitoring_notice"], th_expected);

    let (st, get_fallback) = call_lang(
        &app,
        "GET",
        &format!("/attempts/{attempt_id}"),
        "learner-lang",
        Some("fr-FR"),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(get_fallback["monitoring_notice"], en_expected);
}
