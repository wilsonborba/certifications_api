//! Pinned retrieval embeddings. No provider response, source text or vector is logged.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub const MODEL: &str = "embeddinggemma-2:270m-q8_0-text";
pub const DIGEST: &str = "c21dd30c1e38444d3b4faa091407b6fa97221447b4965d74931d43d7f09bbbfd";
pub const DIMENSIONS: usize = 768;
const EMBEDDING_GEMMA2_PROFILE: &str = "embeddinggemma2-retrieval-v2";
const GEMMA2_MODEL: &str = MODEL;
const GEMMA2_DIGEST: &str = DIGEST;
const GEMMA2_QUERY_PREFIX: &str = "task: search result | query: ";
const GEMMA2_DOCUMENT_PREFIX: &str = "title: ";
const GEMMA2_DOCUMENT_MIDDLE: &str = " | text: ";
const GEMMA2_BODY_CHUNK_PREFIX: &str = "title: none | text: ";
const MAX_EMBED_REQUEST_BYTES: usize = 1792;
const EMBED_ENDPOINT_POLICY: &str = "ollama-api-embed-input-string-truncate-false-one-vector-v1";
const CHUNK_POLICY: &str = "utf8-char-boundary-full-coverage-1792-total-request-bytes-v1";
const AGGREGATION_POLICY: &str = "positive-payload-byte-weighted-unit-vectors-final-l2-v1";
const MAX_SOURCE_BYTES: usize = 65536;
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
pub type Pending<'a> = Pin<Box<dyn Future<Output = Option<Vec<f64>>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq)]
struct RequestChunk {
    prompt: String,
    payload_bytes: usize,
}

pub trait EmbeddingClient: Send + Sync {
    fn profile(&self) -> Option<&str>;
    fn query<'a>(&'a self, text: &'a str) -> Pending<'a>;
    fn document<'a>(&'a self, title: &'a str, body: &'a str) -> Pending<'a>;
}
pub struct DisabledEmbedding;
impl EmbeddingClient for DisabledEmbedding {
    fn profile(&self) -> Option<&str> {
        None
    }
    fn query<'a>(&'a self, _: &'a str) -> Pending<'a> {
        Box::pin(async { None })
    }
    fn document<'a>(&'a self, _: &'a str, _: &'a str) -> Pending<'a> {
        Box::pin(async { None })
    }
}

pub struct HttpEmbeddings {
    base: String,
    profile: String,
    http: reqwest::Client,
    slot: Semaphore,
    queries: Mutex<HashMap<String, (Instant, Vec<f64>)>>,
    request_times: Mutex<Vec<Instant>>,
    failed_until: Mutex<Option<Instant>>,
}
impl HttpEmbeddings {
    pub fn configured(base: &str) -> Arc<dyn EmbeddingClient> {
        let Ok(url) = reqwest::Url::parse(base) else {
            return Arc::new(DisabledEmbedding);
        };
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return Arc::new(DisabledEmbedding);
        }
        let Ok(http) = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(1)
            .build()
        else {
            return Arc::new(DisabledEmbedding);
        };
        Arc::new(Self {
            base: base.trim_end_matches('/').to_string(),
            profile: gemma2_model_version(),
            http,
            slot: Semaphore::new(1),
            queries: Mutex::new(HashMap::new()),
            request_times: Mutex::new(Vec::new()),
            failed_until: Mutex::new(None),
        })
    }
    fn cooling_down(&self) -> bool {
        self.failed_until
            .lock()
            .unwrap()
            .is_some_and(|until| until > Instant::now())
    }
    async fn json(&self, mut response: reqwest::Response) -> Option<Value> {
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).ok()
    }
    async fn pinned(&self) -> bool {
        let Some(value) = (async {
            let response = self
                .http
                .get(format!("{}/api/tags", self.base))
                .send()
                .await
                .ok()?;
            self.json(response).await
        })
        .await
        else {
            return false;
        };
        value["models"].as_array().is_some_and(|models| {
            models.iter().any(|entry| {
                (entry["name"].as_str() == Some(MODEL) || entry["model"].as_str() == Some(MODEL))
                    && entry["digest"].as_str() == Some(DIGEST)
            })
        })
    }
    async fn chunks(&self, chunks: Vec<RequestChunk>) -> Option<Vec<f64>> {
        if chunks.is_empty() || chunks.len() > 64 || !self.pinned().await {
            return None;
        }
        let mut vectors = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            if chunk.payload_bytes == 0 || chunk.prompt.len() > MAX_EMBED_REQUEST_BYTES {
                return None;
            }
            let response = self
                .http
                .post(format!("{}/api/embed", self.base))
                .json(&json!({"model":MODEL,"input":chunk.prompt,"truncate":false}))
                .send()
                .await
                .ok()?;
            let response = self.json(response).await?;
            if response["model"].as_str() != Some(MODEL) {
                return None;
            }
            let vector = parse_single_embedding(&response)?;
            vectors.push((chunk.payload_bytes, Some(vector)));
        }
        if !self.pinned().await {
            return None;
        }
        aggregate_chunk_vectors(vectors)
    }
    async fn run(&self, chunks: Vec<RequestChunk>, timeout: Duration) -> Option<Vec<f64>> {
        let result = tokio::time::timeout(timeout, self.chunks(chunks))
            .await
            .ok()
            .flatten();
        if result.is_none() {
            *self.failed_until.lock().unwrap() = Some(Instant::now() + Duration::from_secs(30));
        }
        result
    }
}
impl EmbeddingClient for HttpEmbeddings {
    fn profile(&self) -> Option<&str> {
        Some(&self.profile)
    }
    fn query<'a>(&'a self, text: &'a str) -> Pending<'a> {
        Box::pin(async move {
            if text.is_empty() || text.chars().count() > 256 {
                return None;
            }
            let key = descriptor_sha256(text);
            if let Some((created, vector)) = self.queries.lock().unwrap().get(&key)
                && created.elapsed() < Duration::from_secs(300)
            {
                return Some(vector.clone());
            }
            if self.cooling_down() {
                return None;
            }
            let _slot = self.slot.try_acquire().ok()?;
            {
                let mut times = self.request_times.lock().unwrap();
                times.retain(|time| time.elapsed() < Duration::from_secs(60));
                if times.len() >= 30 {
                    return None;
                }
                times.push(Instant::now());
            }
            let vector = self
                .run(query_chunks(text)?, Duration::from_secs(5))
                .await?;
            let mut cache = self.queries.lock().unwrap();
            if cache.len() >= 128 {
                let oldest = cache
                    .iter()
                    .min_by_key(|(_, (time, _))| *time)
                    .map(|(key, _)| key.clone());
                if let Some(oldest) = oldest {
                    cache.remove(&oldest);
                }
            }
            cache.insert(key, (Instant::now(), vector.clone()));
            Some(vector)
        })
    }
    fn document<'a>(&'a self, title: &'a str, body: &'a str) -> Pending<'a> {
        Box::pin(async move {
            if title.len().saturating_add(body.len()) > MAX_SOURCE_BYTES || self.cooling_down() {
                return None;
            }
            let _slot = self.slot.acquire().await.ok()?;
            self.run(
                document_chunks(Some(title), Some(body), None)?,
                Duration::from_secs(30),
            )
            .await
        })
    }
}

fn gemma2_query_prompt(query: &str) -> String {
    format!("{GEMMA2_QUERY_PREFIX}{query}")
}

fn gemma2_document_prompt(
    title: Option<&str>,
    summary: Option<&str>,
    content: Option<&str>,
) -> String {
    let title = title.filter(|value| !value.is_empty()).unwrap_or("none");
    let body = [summary, content]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!("{GEMMA2_DOCUMENT_PREFIX}{title}{GEMMA2_DOCUMENT_MIDDLE}{body}")
}

fn split_payload(input: &str, prefix: &str, suffix: &str) -> Option<Vec<RequestChunk>> {
    let overhead = prefix.len().checked_add(suffix.len())?;
    let capacity = MAX_EMBED_REQUEST_BYTES.checked_sub(overhead)?;
    if capacity == 0 && !input.is_empty() {
        return None;
    }
    if input.is_empty() {
        return Some(vec![RequestChunk {
            prompt: format!("{prefix}{suffix}"),
            payload_bytes: 1,
        }]);
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < input.len() {
        let mut end = start.saturating_add(capacity).min(input.len());
        while end > start && !input.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            return None;
        }
        let payload = &input[start..end];
        chunks.push(RequestChunk {
            prompt: format!("{prefix}{payload}{suffix}"),
            payload_bytes: payload.len(),
        });
        start = end;
    }
    Some(chunks)
}

fn query_chunks(query: &str) -> Option<Vec<RequestChunk>> {
    let prompt = gemma2_query_prompt(query);
    if prompt.len() <= MAX_EMBED_REQUEST_BYTES {
        return Some(vec![RequestChunk {
            prompt,
            payload_bytes: query.len().max(1),
        }]);
    }
    split_payload(query, GEMMA2_QUERY_PREFIX, "")
}

fn document_chunks(
    title: Option<&str>,
    summary: Option<&str>,
    content: Option<&str>,
) -> Option<Vec<RequestChunk>> {
    let has_title = title.is_some_and(|value| !value.is_empty());
    let title = title.filter(|value| !value.is_empty()).unwrap_or("none");
    let body = [summary, content]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let prompt = gemma2_document_prompt(Some(title), Some(&body), None);
    let payload_bytes = title.len().saturating_add(body.len()).max(1);
    if prompt.len() <= MAX_EMBED_REQUEST_BYTES {
        return Some(vec![RequestChunk {
            prompt,
            payload_bytes,
        }]);
    }

    let mut chunks = Vec::new();
    if has_title {
        chunks.extend(split_payload(
            title,
            GEMMA2_DOCUMENT_PREFIX,
            GEMMA2_DOCUMENT_MIDDLE,
        )?);
    }
    if !body.is_empty() {
        chunks.extend(split_payload(&body, GEMMA2_BODY_CHUNK_PREFIX, "")?);
    }
    if chunks.is_empty() {
        return None;
    }
    Some(chunks)
}

fn parse_single_embedding(response: &serde_json::Value) -> Option<Vec<f64>> {
    let vectors = response["embeddings"].as_array()?;
    if vectors.len() != 1 {
        return None;
    }
    let vector: Vec<f64> = serde_json::from_value(vectors[0].clone()).ok()?;
    normalize_vector(vector)
}

fn aggregate_chunk_vectors(chunks: Vec<(usize, Option<Vec<f64>>)>) -> Option<Vec<f64>> {
    if chunks.is_empty() {
        return None;
    }
    let mut combined = vec![0.0; DIMENSIONS];
    let mut total_weight = 0usize;
    for (weight, vector) in chunks {
        if weight == 0 {
            return None;
        }
        let vector = normalize_vector(vector?)?;
        total_weight = total_weight.checked_add(weight)?;
        for (sum, component) in combined.iter_mut().zip(vector) {
            *sum += component * weight as f64;
            if !sum.is_finite() {
                return None;
            }
        }
    }
    if total_weight == 0 {
        return None;
    }
    normalize_vector(combined)
}

fn normalize_vector(mut vector: Vec<f64>) -> Option<Vec<f64>> {
    if vector.len() != DIMENSIONS || vector.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let scale = vector.iter().map(|value| value.abs()).fold(0.0, f64::max);
    if !scale.is_finite() || scale == 0.0 {
        return None;
    }
    let scaled_norm = vector
        .iter()
        .map(|value| (*value / scale) * (*value / scale))
        .sum::<f64>()
        .sqrt();
    if !scaled_norm.is_finite() || scaled_norm <= f64::EPSILON {
        return None;
    }
    vector
        .iter_mut()
        .for_each(|value| *value = (*value / scale) / scaled_norm);
    Some(vector)
}

fn gemma2_model_version() -> String {
    profile_identity(&gemma2_profile_descriptor())
}

fn gemma2_profile_descriptor() -> String {
    format!(
        "{EMBEDDING_GEMMA2_PROFILE}\n{GEMMA2_MODEL}\n{GEMMA2_DIGEST}\n{GEMMA2_QUERY_PREFIX}{{query}}\n{GEMMA2_DOCUMENT_PREFIX}{{title}}{GEMMA2_DOCUMENT_MIDDLE}{{summary_content}}\n{EMBED_ENDPOINT_POLICY}\n{CHUNK_POLICY}\nmax-request-bytes={MAX_EMBED_REQUEST_BYTES}\n{AGGREGATION_POLICY}\n{DIMENSIONS}"
    )
}

fn descriptor_sha256(descriptor: &str) -> String {
    format!("{:x}", Sha256::digest(descriptor.as_bytes()))
}

fn profile_identity(descriptor: &str) -> String {
    descriptor_sha256(descriptor)[..32].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_chunks_keep_full_unicode_coverage_and_a_fixed_identity() {
        let body = "ภาษาไทย repeated public text ".repeat(200);
        let chunks = document_chunks(Some("Public question"), Some(&body), None).unwrap();
        assert!(chunks.len() > 1);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.prompt.len() <= MAX_EMBED_REQUEST_BYTES)
        );
        let reconstructed = chunks
            .iter()
            .filter(|chunk| chunk.prompt.starts_with(GEMMA2_BODY_CHUNK_PREFIX))
            .map(|chunk| chunk.prompt.strip_prefix(GEMMA2_BODY_CHUNK_PREFIX).unwrap())
            .collect::<String>();
        assert_eq!(reconstructed, body);
        assert_eq!(
            gemma2_query_prompt("six edges"),
            "task: search result | query: six edges"
        );
        assert_eq!(gemma2_model_version().len(), 32);
    }
    #[test]
    fn malformed_nonfinite_zero_and_wrong_dimension_vectors_fail_closed() {
        assert!(normalize_vector(vec![0.0; DIMENSIONS]).is_none());
        assert!(normalize_vector(vec![1.0; DIMENSIONS - 1]).is_none());
        assert!(normalize_vector(vec![f64::NAN; DIMENSIONS]).is_none());
        assert!(
            parse_single_embedding(
                &json!({"embeddings":[vec![1.0;DIMENSIONS],vec![1.0;DIMENSIONS]]})
            )
            .is_none()
        );
        let vector = normalize_vector(vec![1.0; DIMENSIONS]).unwrap();
        assert!((vector.iter().map(|value| value * value).sum::<f64>() - 1.0).abs() < 1e-9);
    }
    #[test]
    fn chunk_weighting_requires_every_part() {
        let mut first = vec![0.0; DIMENSIONS];
        first[0] = 1.0;
        let mut second = vec![0.0; DIMENSIONS];
        second[1] = 1.0;
        let combined =
            aggregate_chunk_vectors(vec![(3, Some(first.clone())), (1, Some(second))]).unwrap();
        assert!(combined[0] > combined[1]);
        assert!(aggregate_chunk_vectors(vec![(3, Some(first)), (1, None)]).is_none());
    }
    #[derive(Default)]
    struct Stub {
        requests: Mutex<Vec<Value>>,
        tags: std::sync::atomic::AtomicUsize,
        wrong_digest: std::sync::atomic::AtomicBool,
        malformed: std::sync::atomic::AtomicBool,
        block: std::sync::atomic::AtomicBool,
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    async fn stub_server(state: Arc<Stub>) -> (String, tokio::task::JoinHandle<()>) {
        use axum::{
            Json, Router,
            extract::State,
            routing::{get, post},
        };
        use std::sync::atomic::Ordering;
        let router = Router::new()
            .route("/api/tags", get(|State(state): State<Arc<Stub>>| async move {
                state.tags.fetch_add(1, Ordering::SeqCst);
                Json(json!({"models":[{"name":MODEL,"digest":if state.wrong_digest.load(Ordering::SeqCst) {"different"} else {DIGEST}}]}))
            }))
            .route("/api/embed", post(|State(state): State<Arc<Stub>>, Json(input): Json<Value>| async move {
                state.requests.lock().unwrap().push(input);
                if state.block.load(Ordering::SeqCst) {
                    state.started.notify_one();
                    state.release.notified().await;
                }
                if state.malformed.load(Ordering::SeqCst) {
                    return Json(json!({"model":MODEL,"embeddings":[[1.0,2.0]]}));
                }
                let mut vector=vec![0.0;DIMENSIONS]; vector[0]=1.0;
                Json(json!({"model":MODEL,"embeddings":[vector]}))
            }))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        (url, task)
    }

    #[tokio::test]
    async fn actual_http_envelope_pin_prefixes_cache_and_full_chunks() {
        use std::sync::atomic::Ordering;
        let state = Arc::new(Stub::default());
        let (url, server) = stub_server(state.clone()).await;
        let client = HttpEmbeddings::configured(&url);
        assert!(client.query("six edges").await.is_some());
        assert!(client.query("six edges").await.is_some());
        assert_eq!(state.tags.load(Ordering::SeqCst), 2);
        assert_eq!(state.requests.lock().unwrap().len(), 1);
        let body = "ภาษาไทย public document ".repeat(150);
        assert!(client.document("Public question", &body).await.is_some());
        let requests = state.requests.lock().unwrap();
        assert_eq!(
            requests[0]["input"],
            "task: search result | query: six edges"
        );
        let actual = requests[1..]
            .iter()
            .map(|request| request["input"].as_str().unwrap())
            .collect::<Vec<_>>();
        let expected = document_chunks(Some("Public question"), Some(&body), None).unwrap();
        assert_eq!(
            actual,
            expected
                .iter()
                .map(|chunk| chunk.prompt.as_str())
                .collect::<Vec<_>>()
        );
        assert!(requests.iter().all(|request| request["model"] == MODEL
            && request["truncate"] == false
            && request["input"].as_str().unwrap().len() <= MAX_EMBED_REQUEST_BYTES));
        assert_eq!(state.tags.load(Ordering::SeqCst), 4);
        server.abort();
    }

    #[tokio::test]
    async fn wrong_pin_malformed_output_and_busy_provider_fail_closed() {
        use std::sync::atomic::Ordering;
        let state = Arc::new(Stub::default());
        let (url, server) = stub_server(state.clone()).await;
        state.wrong_digest.store(true, Ordering::SeqCst);
        let client = HttpEmbeddings::configured(&url);
        assert!(client.query("six edges").await.is_none());
        assert!(state.requests.lock().unwrap().is_empty());
        state.wrong_digest.store(false, Ordering::SeqCst);
        state.malformed.store(true, Ordering::SeqCst);
        let client = HttpEmbeddings::configured(&url);
        assert!(client.query("six edges").await.is_none());
        let count = state.requests.lock().unwrap().len();
        assert!(client.query("different query").await.is_none());
        assert_eq!(state.requests.lock().unwrap().len(), count);
        state.malformed.store(false, Ordering::SeqCst);
        state.block.store(true, Ordering::SeqCst);
        let client = HttpEmbeddings::configured(&url);
        let document = client.clone();
        let task = tokio::spawn(async move { document.document("Public", "hexagon").await });
        state.started.notified().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(100), client.query("six edges"))
                .await
                .unwrap()
                .is_none()
        );
        state.release.notify_one();
        assert!(task.await.unwrap().is_some());
        server.abort();
    }
}
