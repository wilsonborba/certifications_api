use axum::{
    Router,
    body::Body,
    extract::{Multipart, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use certifications_api::dal::fsm::HttpFsm;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
#[derive(Clone, Default)]
struct Fixture {
    mode: Arc<AtomicUsize>,
    posts: Arc<AtomicUsize>,
}
async fn upload(State(state): State<Fixture>, headers: HeaderMap, mut form: Multipart) -> Response {
    assert_eq!(headers["authorization"], "Bearer fixture-key");
    assert!(headers.get("x-fsm-key").is_none());
    state.posts.fetch_add(1, Ordering::SeqCst);
    let mut filename = false;
    while let Some(field) = form.next_field().await.unwrap() {
        if field.name() == Some("file") {
            assert_eq!(field.file_name(), Some("source.txt"));
            assert_eq!(field.content_type(), Some("text/plain"));
            assert_eq!(field.bytes().await.unwrap(), b"source"[..]);
            filename = true;
        }
    }
    assert!(filename);
    let (status, body) = match state.mode.load(Ordering::SeqCst) {
        0 => (201, r#"{"item":{"key":"opaque-one"}}"#),
        1 => (201, r#"{"item":{}}"#),
        2 => (201, "invalid-json"),
        _ => (500, "failure"),
    };
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap()
}
#[tokio::test]
async fn media_uses_opaque_keys_bounded_reads_and_one_post_per_failed_upload() {
    let state = Fixture::default();
    let app = Router::new()
        .route("/certifications/media", post(upload))
        .route(
            "/certifications/media/opaque-one",
            get(|| async { b"source".to_vec() }).delete(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = HttpFsm::client(
        &base,
        "fixture-key",
        "certifications",
        reqwest::Client::new(),
    )
    .unwrap();
    let key = client
        .put_file("logical-reservation", "source.txt", "text/plain", b"source")
        .await
        .unwrap();
    assert_eq!(key, "opaque-one");
    assert_eq!(client.get_bytes_bounded(&key, 6).await.unwrap(), b"source");
    assert!(client.get_bytes_bounded(&key, 5).await.is_err());
    use futures_util::StreamExt;
    let mut stream = client.stream_bytes(&key).await.unwrap();
    let mut streamed = Vec::new();
    while let Some(chunk) = stream.next().await {
        streamed.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(streamed, b"source");
    client.delete_ref(&key).await.unwrap();
    for mode in 1..=3 {
        state.mode.store(mode, Ordering::SeqCst);
        let before = state.posts.load(Ordering::SeqCst);
        assert!(
            client
                .put_file("logical-reservation", "source.txt", "text/plain", b"source")
                .await
                .is_err()
        );
        assert_eq!(state.posts.load(Ordering::SeqCst), before + 1);
    }
    assert!(HttpFsm::client("", "fixture-key", "certifications", reqwest::Client::new()).is_err());
    assert!(HttpFsm::client(&base, "", "certifications", reqwest::Client::new()).is_err());
    assert!(
        HttpFsm::client(
            &base,
            "fixture-key",
            "../annotations",
            reqwest::Client::new()
        )
        .is_err()
    );
    task.abort();
}
