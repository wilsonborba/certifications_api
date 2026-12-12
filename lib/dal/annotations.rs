//! Owner-scoped Annotations reads. This client never holds an Annotations FSM key.
use crate::core::{Error, Result};

#[derive(Clone)]
pub struct Annotations {
    base: reqwest::Url,
    http: reqwest::Client,
}
impl Annotations {
    pub fn new(base: &str) -> Result<Self> {
        let base = reqwest::Url::parse(base).map_err(|_| Error::unavailable())?;
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::unavailable());
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| Error::unavailable())?;
        Ok(Self { base, http })
    }
    pub async fn get(
        &self,
        owner: &str,
        kind: &str,
        id: &str,
        content: bool,
        limit: usize,
    ) -> Result<Vec<u8>> {
        let mut url = self.base.clone();
        {
            let mut segments = url.path_segments_mut().map_err(|_| Error::unavailable())?;
            segments.pop_if_empty().push("me").push(kind).push(id);
            if content {
                segments.push("content");
            }
        }
        let mut response = self
            .http
            .get(url)
            .header("x-uuid", owner)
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
            .is_some_and(|length| length > limit as u64)
        {
            return Err(Error::unprocessable(
                "quota_exceeded: Annotations source exceeds byte limit",
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::unavailable())? {
            if bytes.len().saturating_add(chunk.len()) > limit {
                return Err(Error::unprocessable(
                    "quota_exceeded: Annotations source exceeds byte limit",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}
