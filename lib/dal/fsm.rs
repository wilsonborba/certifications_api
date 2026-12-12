use crate::core::{Error, Result};
use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>;

pub trait FsmClient: Send + Sync {
    fn stream_bytes<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<ByteStream>> {
        Box::pin(async move {
            let bytes = self.get_bytes_bounded(ref_key, 512 * 1024 * 1024).await?;
            Ok(Box::pin(futures_util::stream::once(
                async move { Ok(Bytes::from(bytes)) },
            )) as ByteStream)
        })
    }

    fn put_file<'a>(
        &'a self,
        ref_key: &'a str,
        _filename: &'a str,
        _mime: &'a str,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<String>> {
        self.put_bytes(ref_key, bytes)
    }

    fn put_bytes<'a>(&'a self, ref_key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, Result<String>>;
    fn get_bytes<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<Vec<u8>>>;
    fn get_bytes_bounded<'a>(
        &'a self,
        ref_key: &'a str,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>>>;
    fn delete_ref<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<()>>;
}

#[derive(Default)]
pub struct MemoryFsm {
    blobs: Mutex<HashMap<String, Vec<u8>>>,
    pub put_calls: AtomicUsize,
    pub get_calls: AtomicUsize,
    pub fail_delete: AtomicBool,
    pub fail_put_at: AtomicUsize,
    opaque_ids: bool,
}

impl MemoryFsm {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn opaque() -> Arc<Self> {
        Arc::new(Self {
            opaque_ids: true,
            ..Self::default()
        })
    }
    pub fn put_count(&self) -> usize {
        self.put_calls.load(Ordering::SeqCst)
    }
    pub fn get_count(&self) -> usize {
        self.get_calls.load(Ordering::SeqCst)
    }
    pub fn has_blob(&self, ref_key: &str) -> bool {
        self.blobs.lock().unwrap().contains_key(ref_key)
    }
    pub fn blob_count(&self) -> usize {
        self.blobs.lock().unwrap().len()
    }
    pub fn seed(&self, ref_key: &str, bytes: &[u8]) {
        self.blobs
            .lock()
            .unwrap()
            .insert(ref_key.to_string(), bytes.to_vec());
    }
}

impl FsmClient for MemoryFsm {
    fn put_bytes<'a>(&'a self, ref_key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let call = self.put_calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.fail_put_at.load(Ordering::SeqCst) == call {
                return Err(Error::unavailable());
            }
            let actual_key = if self.opaque_ids {
                uuid::Uuid::new_v4().to_string()
            } else {
                ref_key.to_string()
            };
            self.blobs
                .lock()
                .unwrap()
                .insert(actual_key.clone(), bytes.to_vec());
            Ok(actual_key)
        })
    }
    fn get_bytes<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
            self.blobs
                .lock()
                .unwrap()
                .get(ref_key)
                .cloned()
                .ok_or_else(Error::missing)
        })
    }
    fn get_bytes_bounded<'a>(
        &'a self,
        ref_key: &'a str,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
            let bytes = self
                .blobs
                .lock()
                .unwrap()
                .get(ref_key)
                .cloned()
                .ok_or_else(Error::missing)?;
            if bytes.len() > max_bytes {
                return Err(Error::unprocessable(
                    "quota_exceeded: Stored source exceeds byte limit",
                ));
            }
            Ok(bytes)
        })
    }
    fn delete_ref<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if self.fail_delete.load(Ordering::SeqCst) {
                return Err(Error::unavailable());
            }
            self.blobs.lock().unwrap().remove(ref_key);
            Ok(())
        })
    }
}

pub struct HttpFsm {
    base_url: reqwest::Url,
    api_key: String,
    app_name: String,
    http: reqwest::Client,
}

impl HttpFsm {
    pub fn client(
        base_url: &str,
        api_key: &str,
        app_name: &str,
        http: reqwest::Client,
    ) -> Result<Arc<dyn FsmClient>> {
        let base_url = reqwest::Url::parse(base_url.trim()).map_err(|_| Error::unavailable())?;
        if !matches!(base_url.scheme(), "http" | "https")
            || base_url.host_str().is_none()
            || !base_url.username().is_empty()
            || base_url.password().is_some()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
            || api_key.trim().is_empty()
            || app_name.is_empty()
            || !app_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err(Error::unavailable());
        }
        Ok(Arc::new(Self {
            base_url,
            api_key: api_key.to_owned(),
            app_name: app_name.to_owned(),
            http,
        }))
    }
    fn url(&self, key: Option<&str>) -> Result<reqwest::Url> {
        let mut url = self.base_url.clone();
        let mut segments = url.path_segments_mut().map_err(|_| Error::unavailable())?;
        segments.pop_if_empty().push(&self.app_name).push("media");
        if let Some(key) = key {
            if key.is_empty() || key.len() > 255 || key.chars().any(char::is_control) {
                return Err(Error::unavailable());
            }
            segments.push(key);
        }
        drop(segments);
        Ok(url)
    }
}

impl FsmClient for HttpFsm {
    fn stream_bytes<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<ByteStream>> {
        Box::pin(async move {
            // Backpressure from a slow downloader must not exhaust a total
            // request timeout. Bound connection time and idle reads instead.
            let client = reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(30))
                .read_timeout(std::time::Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| Error::unavailable())?;
            let response = client
                .get(self.url(Some(ref_key))?)
                .bearer_auth(&self.api_key)
                .send()
                .await
                .map_err(|_| Error::unavailable())?;
            if response.status().as_u16() == 404 {
                return Err(Error::missing());
            }
            if !response.status().is_success() {
                return Err(Error::unavailable());
            }
            Ok(Box::pin(
                response
                    .bytes_stream()
                    .map(|chunk| chunk.map_err(|_| Error::unavailable())),
            ) as ByteStream)
        })
    }

    fn put_bytes<'a>(&'a self, ref_key: &'a str, bytes: &'a [u8]) -> BoxFuture<'a, Result<String>> {
        let filename = ref_key.rsplit('/').next().unwrap_or("source.bin");
        let mime = if filename.ends_with(".pdf") {
            "application/pdf"
        } else if filename.ends_with(".svg") {
            "image/svg+xml"
        } else if filename.ends_with(".png") {
            "image/png"
        } else if filename.ends_with(".txt") {
            "text/plain"
        } else {
            "application/octet-stream"
        };
        self.put_file(ref_key, filename, mime, bytes)
    }
    fn put_file<'a>(
        &'a self,
        _ref_key: &'a str,
        filename: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let part = reqwest::multipart::Part::bytes(bytes.to_vec())
                .file_name(filename.to_owned())
                .mime_str(mime)
                .map_err(|_| Error::unavailable())?;
            let form = reqwest::multipart::Form::new()
                .text("album", "certifications")
                .text("force", "false")
                .part("file", part);
            let mut response = self
                .http
                .post(self.url(None)?)
                .bearer_auth(&self.api_key)
                .multipart(form)
                .send()
                .await
                .map_err(|_| Error::unavailable())?;
            if !matches!(response.status().as_u16(), 200 | 201) {
                return Err(Error::unavailable());
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| Error::unavailable())? {
                if body.len().saturating_add(chunk.len()) > 64 * 1024 {
                    return Err(Error::unavailable());
                }
                body.extend_from_slice(&chunk);
            }
            let value: serde_json::Value =
                serde_json::from_slice(&body).map_err(|_| Error::unavailable())?;
            let key = value
                .get("item")
                .and_then(|item| item.get("key"))
                .and_then(serde_json::Value::as_str)
                .filter(|key| {
                    !key.is_empty() && key.len() <= 255 && !key.chars().any(char::is_control)
                })
                .ok_or_else(Error::unavailable)?;
            Ok(key.to_owned())
        })
    }
    fn get_bytes<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<Vec<u8>>> {
        self.get_bytes_bounded(ref_key, 100 * 1024 * 1024)
    }
    fn get_bytes_bounded<'a>(
        &'a self,
        ref_key: &'a str,
        max_bytes: usize,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            let mut response = self
                .http
                .get(self.url(Some(ref_key))?)
                .bearer_auth(&self.api_key)
                .send()
                .await
                .map_err(|_| Error::unavailable())?;
            if response.status().as_u16() == 404 {
                return Err(Error::missing());
            }
            if !response.status().is_success() {
                return Err(Error::unavailable());
            }
            if response
                .content_length()
                .is_some_and(|length| length > max_bytes as u64)
            {
                return Err(Error::unprocessable(
                    "quota_exceeded: Stored source exceeds byte limit",
                ));
            }
            let mut out = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| Error::unavailable())? {
                if out.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(Error::unprocessable(
                        "quota_exceeded: Stored source exceeds byte limit",
                    ));
                }
                out.extend_from_slice(&chunk);
            }
            Ok(out)
        })
    }
    fn delete_ref<'a>(&'a self, ref_key: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let response = self
                .http
                .delete(self.url(Some(ref_key))?)
                .bearer_auth(&self.api_key)
                .send()
                .await
                .map_err(|_| Error::unavailable())?;
            if response.status().is_success() || response.status().as_u16() == 404 {
                Ok(())
            } else {
                Err(Error::unavailable())
            }
        })
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
