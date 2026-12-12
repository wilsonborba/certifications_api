use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use certifications_api::dal::reports::{CreateRenderJobInput, HttpReports, RenderSource};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
#[derive(Clone, Default)]
struct Fixture {
    revoked: Arc<AtomicBool>,
    removed: Arc<AtomicBool>,
    limited: Arc<AtomicBool>,
}
fn identity(headers: &HeaderMap) -> bool {
    assert!(headers.get("x-reports-service-key").is_none());
    assert!(headers.get("x-access-level").is_none());
    headers.get("x-uuid").is_some_and(|h| h == "owner-one")
}
fn descriptor() -> Value {
    json!({"job_id":"job-one","template_id":"template","template_version":1,"mapping":{},"config":{},"rows":[{"authorized":7}],"width":800,"height":480,"scale":2,"expires_at":certifications_api::core::now()+600})
}
async fn create(
    State(state): State<Fixture>,
    headers: HeaderMap,
    Json(raw): Json<Value>,
) -> (StatusCode, HeaderMap, Json<Value>) {
    assert!(identity(&headers));
    assert!(raw.get("rows").is_none());
    assert_eq!(raw["source"]["filters"]["f.country"], "TH");
    let mut result_headers = HeaderMap::new();
    if state.limited.load(Ordering::SeqCst) {
        result_headers.insert("retry-after", "60".parse().unwrap());
        return (
            StatusCode::TOO_MANY_REQUESTS,
            result_headers,
            Json(json!({"error":"render_job_limit"})),
        );
    }
    if state.revoked.load(Ordering::SeqCst) || raw["source"]["dataset"] != "allowed" {
        return (
            StatusCode::FORBIDDEN,
            result_headers,
            Json(json!({"error":"forbidden"})),
        );
    }
    (StatusCode::CREATED, result_headers, Json(descriptor()))
}
async fn read(
    State(state): State<Fixture>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    if !identity(&headers) || id != "job-one" || state.removed.load(Ordering::SeqCst) {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"not_found"})));
    }
    if state.revoked.load(Ordering::SeqCst) {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"forbidden"})));
    }
    (StatusCode::OK, Json(descriptor()))
}
async fn discard(
    State(state): State<Fixture>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> StatusCode {
    if !identity(&headers) || id != "job-one" {
        return StatusCode::NOT_FOUND;
    }
    assert_eq!(query.get("confirmed").map(String::as_str), Some("true"));
    state.removed.store(true, Ordering::SeqCst);
    StatusCode::NO_CONTENT
}
#[tokio::test]
async fn owner_jobs_use_authorized_dataset_rows_and_cleanup_after_revocation_without_privileged_headers()
 {
    let state = Fixture::default();
    let app = Router::new()
        .route("/me/render_jobs", post(create))
        .route(
            "/me/render_jobs/{id}",
            axum::routing::get(read).delete(discard),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = HttpReports::client(&base, reqwest::Client::new());
    let input = CreateRenderJobInput {
        template_id: "template".into(),
        template_version: 1,
        mapping: BTreeMap::new(),
        config: json!({}),
        source: RenderSource {
            project: "p".into(),
            report: "r".into(),
            dataset: "allowed".into(),
            filters: BTreeMap::from([("f.country".into(), "TH".into())]),
            lang: Some("en".into()),
        },
        width: 800,
        height: 480,
        scale: 2,
        ttl_seconds: Some(600),
        originating_scope: Some("certifications:question:q".into()),
    };
    let job = client.create_render_job("owner-one", &input).await.unwrap();
    assert_eq!(job.rows, vec![json!({"authorized":7})]);
    assert_eq!(
        client
            .get_render_job("owner-one", &job.job_id)
            .await
            .unwrap()
            .rows,
        job.rows
    );
    assert!(
        client
            .get_render_job("different-owner", &job.job_id)
            .await
            .is_err()
    );
    state.limited.store(true, Ordering::SeqCst);
    assert_eq!(
        client
            .create_render_job("owner-one", &input)
            .await
            .unwrap_err()
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    state.limited.store(false, Ordering::SeqCst);
    let mut wrong = input.clone();
    wrong.source.dataset = "unrelated".into();
    assert!(client.create_render_job("owner-one", &wrong).await.is_err());
    state.revoked.store(true, Ordering::SeqCst);
    assert!(
        client
            .get_render_job("owner-one", &job.job_id)
            .await
            .is_err()
    );
    assert!(client.create_render_job("owner-one", &input).await.is_err());
    client
        .delete_render_job("owner-one", &job.job_id, true)
        .await
        .unwrap();
    assert!(state.removed.load(Ordering::SeqCst));
    task.abort();
}
