//! Release acceptance, activation, and dynamic GitHub Releases fallback.
//! Active FSM rows are primary; only verified bytes can become active in FSM.
use crate::{
    core::{Error, Result, now},
    dal::{Store, fsm::ByteStream},
};
use futures_util::StreamExt;
use reqwest::{StatusCode, Url, header};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::RwLock;

pub const MAX_RELEASE_BYTES: i64 = 512 * 1024 * 1024;
pub const DEFAULT_GITHUB_RELEASES_URL: &str =
    "https://api.github.com/repos/wilsonborba/certifications/releases?per_page=100";
const GITHUB_CACHE_TTL: Duration = Duration::from_secs(300);
const MAX_GITHUB_API_BYTES: usize = 4 * 1024 * 1024;
const MAX_SHA256SUMS_BYTES: usize = 64 * 1024;
const MAX_REDIRECT_HOPS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Platform {
    Android,
    LinuxX64,
    Macos,
    MacosInstaller,
    Ios,
}

impl Platform {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "android" => Ok(Self::Android),
            "linux-x64" => Ok(Self::LinuxX64),
            "macos" => Ok(Self::Macos),
            "macos-installer" => Ok(Self::MacosInstaller),
            "ios" => Ok(Self::Ios),
            _ => Err(Error::missing()),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::LinuxX64 => "linux-x64",
            Self::Macos => "macos",
            Self::MacosInstaller => "macos-installer",
            Self::Ios => "ios",
        }
    }
    pub fn filename(self) -> &'static str {
        match self {
            Self::Android => "certifications-android.apk",
            Self::LinuxX64 => "certifications-linux-x64.tar.gz",
            Self::Macos => "certifications-macos-universal-development.zip",
            Self::MacosInstaller => "certifications-macos-universal-development.dmg",
            Self::Ios => "certifications-ios-universal-manual.ipa",
        }
    }
    pub fn path(self) -> &'static str {
        match self {
            Self::Android => "/apps/certifications/v1/downloads/android/apk",
            Self::LinuxX64 => "/apps/certifications/v1/downloads/linux-x64/tar.gz",
            Self::Macos => "/apps/certifications/v1/downloads/macos/development.zip",
            Self::MacosInstaller => "/apps/certifications/v1/downloads/macos/installer.dmg",
            Self::Ios => "/apps/certifications/v1/downloads/ios/manual.ipa",
        }
    }
    pub fn mime(self) -> &'static str {
        match self {
            Self::Android => "application/vnd.android.package-archive",
            Self::LinuxX64 => "application/gzip",
            Self::Macos => "application/zip",
            Self::MacosInstaller => "application/x-apple-diskimage",
            Self::Ios => "application/octet-stream",
        }
    }
    pub fn matches_github_asset(self, name: &str) -> bool {
        match self {
            Self::Android => name == "certifications-android.apk",
            Self::LinuxX64 => name == "certifications-linux-x64.tar.gz",
            Self::Macos => name
                .strip_prefix("certifications-")
                .and_then(|rest| rest.strip_suffix("-macos-universal-development.zip"))
                .is_some_and(|mid| !mid.is_empty()),
            Self::MacosInstaller => {
                name == "certifications-macos-universal.dmg"
                    || name
                        .strip_prefix("certifications-")
                        .and_then(|rest| rest.strip_suffix("-macos-universal-development.dmg"))
                        .is_some_and(|mid| !mid.is_empty())
            }
            Self::Ios => name
                .strip_prefix("certifications-")
                .and_then(|rest| rest.strip_suffix("-ios-universal-manual.ipa"))
                .is_some_and(|mid| !mid.is_empty()),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Metadata {
    pub version: String,
    pub build_number: i64,
    pub sha256: String,
    pub size_bytes: i64,
    pub download_url: String,
    pub filename: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct UnifiedMetadata {
    pub available: bool,
    pub platform: String,
    pub version: String,
    pub build_number: Option<i64>,
    pub sha256: String,
    pub size_bytes: i64,
    pub download_url: String,
    pub filename: String,
    pub source: &'static str,
}

impl UnifiedMetadata {
    pub fn from_fsm(platform: Platform, meta: &Metadata) -> Self {
        Self {
            available: true,
            platform: platform.name().into(),
            version: meta.version.clone(),
            build_number: Some(meta.build_number),
            sha256: meta.sha256.clone(),
            size_bytes: meta.size_bytes,
            download_url: meta.download_url.clone(),
            filename: meta.filename.clone(),
            source: "fsm",
        }
    }

    pub fn from_github(asset: &GithubReleaseAsset) -> Self {
        Self {
            available: true,
            platform: asset.platform.name().into(),
            version: asset.version.clone(),
            build_number: None,
            sha256: asset.sha256.clone(),
            size_bytes: asset.size_bytes,
            download_url: asset.platform.path().into(),
            filename: asset.filename.clone(),
            source: "github",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub id: String,
    pub metadata: Metadata,
    pub fsm_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisterInput {
    pub version: String,
    pub build_number: i64,
    pub sha256: String,
    pub size_bytes: i64,
    pub fsm_ref: String,
}

fn from_row(row: sqlx::any::AnyRow, platform: Platform) -> Release {
    Release {
        id: row.get("id"),
        fsm_ref: row.get("fsm_ref"),
        metadata: Metadata {
            version: row.get("version"),
            build_number: row.get("build_number"),
            sha256: row.get("sha256"),
            size_bytes: row.get("size_bytes"),
            download_url: platform.path().into(),
            filename: platform.filename().into(),
        },
    }
}

pub async fn active(store: &Store, platform: Platform) -> Result<Release> {
    let row = sqlx::query("SELECT id, version, build_number, sha256, size_bytes, fsm_ref FROM app_releases WHERE platform=$1 AND is_active=1")
        .bind(platform.name()).fetch_optional(&store.db).await?.ok_or_else(Error::missing)?;
    Ok(from_row(row, platform))
}

pub async fn checked_stream(store: &Store, release: &Release) -> Result<ByteStream> {
    let stream = store.fsm.stream_bytes(&release.fsm_ref).await?;
    let expected_size = release.metadata.size_bytes as u64;
    let expected_hash = release.metadata.sha256.clone();
    Ok(Box::pin(futures_util::stream::try_unfold(
        (stream, Sha256::new(), 0u64, expected_hash, false),
        move |(mut stream, mut hash, mut total, expected_hash, finished)| async move {
            if finished {
                return Ok(None);
            }
            match stream.next().await {
                Some(chunk) => {
                    let bytes = chunk?;
                    total = total.saturating_add(bytes.len() as u64);
                    if total > expected_size {
                        return Err(Error::unavailable());
                    }
                    hash.update(&bytes);
                    let finished = total == expected_size;
                    if finished {
                        // Hold the terminal chunk until its digest and upstream
                        // EOF are verified. Content-Length clients may never
                        // poll the body again after they receive these bytes.
                        if format!("{:x}", hash.clone().finalize()) != expected_hash
                            || stream.next().await.is_some()
                        {
                            return Err(Error::unavailable());
                        }
                    }
                    Ok(Some((
                        bytes,
                        (stream, hash, total, expected_hash, finished),
                    )))
                }
                None => {
                    if total != expected_size || format!("{:x}", hash.finalize()) != expected_hash {
                        return Err(Error::unavailable());
                    }
                    Ok(None)
                }
            }
        },
    )))
}

async fn verify(store: &Store, release: &Release) -> Result<()> {
    let mut stream = checked_stream(store, release).await?;
    while let Some(chunk) = stream.next().await {
        chunk?;
    }
    Ok(())
}

pub async fn register(store: &Store, platform: Platform, input: RegisterInput) -> Result<Release> {
    if input.version.is_empty()
        || input.version.len() > 64
        || !input
            .version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        || input.build_number <= 0
        || !(1..=MAX_RELEASE_BYTES).contains(&input.size_bytes)
        || input.sha256.len() != 64
        || !input.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || input.fsm_ref.is_empty()
        || input.fsm_ref.len() > 255
        || !input
            .fsm_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_/ .".contains(&b))
        || input.fsm_ref.contains("..")
        || input.fsm_ref.starts_with('/')
        || input.fsm_ref.contains(' ')
    {
        return Err(Error::unprocessable(
            "invalid_release: Invalid release metadata",
        ));
    }
    let release = Release {
        id: uuid::Uuid::new_v4().to_string(),
        fsm_ref: input.fsm_ref,
        metadata: Metadata {
            version: input.version,
            build_number: input.build_number,
            sha256: input.sha256.to_ascii_lowercase(),
            size_bytes: input.size_bytes,
            download_url: platform.path().into(),
            filename: platform.filename().into(),
        },
    };
    verify(store, &release).await?;
    sqlx::query("INSERT INTO app_releases(id, platform, version, build_number, fsm_ref, sha256, size_bytes, created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(&release.id).bind(platform.name()).bind(&release.metadata.version).bind(release.metadata.build_number)
        .bind(&release.fsm_ref).bind(&release.metadata.sha256).bind(release.metadata.size_bytes).bind(now()).execute(&store.db).await?;
    Ok(release)
}

pub async fn activate(store: &Store, platform: Platform, id: &str) -> Result<Release> {
    let row = sqlx::query("SELECT id, version, build_number, sha256, size_bytes, fsm_ref FROM app_releases WHERE id=$1 AND platform=$2")
        .bind(id).bind(platform.name()).fetch_optional(&store.db).await?.ok_or_else(Error::missing)?;
    let release = from_row(row, platform);
    verify(store, &release).await?;
    let mut tx = store.db.begin().await?;
    sqlx::query("UPDATE app_releases SET is_active=0 WHERE platform=$1 AND is_active=1")
        .bind(platform.name())
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE app_releases SET is_active=1 WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(release)
}

// -----------------------------------------------------------------------------
// Dynamic GitHub Releases fallback (zero hardcoded versions, sizes, or hashes)
// -----------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct GithubReleaseAsset {
    pub platform: Platform,
    pub version: String,
    pub filename: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub browser_download_url: String,
}

#[derive(Debug, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Deserialize)]
struct GhAsset {
    name: String,
    size: i64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

struct CachedGithubAssets {
    fetched_at: Instant,
    assets: HashMap<Platform, GithubReleaseAsset>,
}

#[derive(Clone)]
pub struct GithubReleaseFallback {
    api_url: Option<String>,
    http: reqwest::Client,
    cache: Arc<RwLock<Option<CachedGithubAssets>>>,
    allow_loopback_http: bool,
}

impl Default for GithubReleaseFallback {
    fn default() -> Self {
        Self::disabled()
    }
}

impl GithubReleaseFallback {
    pub fn disabled() -> Self {
        Self {
            api_url: None,
            http: reqwest::Client::new(),
            cache: Arc::new(RwLock::new(None)),
            allow_loopback_http: false,
        }
    }

    pub fn from_env() -> Self {
        let raw = std::env::var("CERTIFICATIONS_GITHUB_RELEASES_URL").ok();
        let url = match raw.as_deref().map(str::trim) {
            Some("") | Some("off") | Some("none") => return Self::disabled(),
            Some(custom) => custom.to_string(),
            None => DEFAULT_GITHUB_RELEASES_URL.to_string(),
        };
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self {
            api_url: Some(url),
            http,
            cache: Arc::new(RwLock::new(None)),
            allow_loopback_http: false,
        }
    }

    /// Creates a fallback instance for tests backed by a loopback mock server.
    pub fn for_mock(api_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self {
            api_url: Some(api_url.into()),
            http,
            cache: Arc::new(RwLock::new(None)),
            allow_loopback_http: true,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.api_url.is_some()
    }

    fn is_url_trusted(&self, url: &Url) -> bool {
        if self.allow_loopback_http
            && url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1") | Some("localhost"))
            && url.username().is_empty()
            && url.password().is_none()
        {
            return true;
        }
        is_trusted_github_download_url(url)
    }

    pub async fn resolve(&self, platform: Platform) -> Result<Option<GithubReleaseAsset>> {
        if self.api_url.is_none() {
            return Ok(None);
        }
        {
            let guard = self.cache.read().await;
            if let Some(ref cached) = *guard
                && cached.fetched_at.elapsed() < GITHUB_CACHE_TTL
            {
                return Ok(cached.assets.get(&platform).cloned());
            }
        }

        let assets = self.fetch_and_index().await?;
        let found = assets.get(&platform).cloned();
        let mut guard = self.cache.write().await;
        *guard = Some(CachedGithubAssets {
            fetched_at: Instant::now(),
            assets,
        });
        Ok(found)
    }

    async fn fetch_and_index(&self) -> Result<HashMap<Platform, GithubReleaseAsset>> {
        let Some(ref api_url) = self.api_url else {
            return Ok(HashMap::new());
        };
        let mut response = self
            .http
            .get(api_url)
            .header(header::USER_AGENT, "certifications-api")
            .header(header::ACCEPT, "application/vnd.github+json")
            .send()
            .await
            .map_err(|_| Error::unavailable())?;
        if !response.status().is_success() {
            return Err(Error::unavailable());
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_GITHUB_API_BYTES as u64)
        {
            return Err(Error::unavailable());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::unavailable())? {
            if body.len().saturating_add(chunk.len()) > MAX_GITHUB_API_BYTES {
                return Err(Error::unavailable());
            }
            body.extend_from_slice(&chunk);
        }
        let releases: Vec<GhRelease> =
            serde_json::from_slice(&body).map_err(|_| Error::unavailable())?;

        let mut stable_assets: HashMap<Platform, GithubReleaseAsset> = HashMap::new();
        let mut prerelease_assets: HashMap<Platform, GithubReleaseAsset> = HashMap::new();
        let mut sums_cache: HashMap<String, HashMap<String, String>> = HashMap::new();

        let platforms = [
            Platform::Android,
            Platform::LinuxX64,
            Platform::Macos,
            Platform::MacosInstaller,
            Platform::Ios,
        ];

        for rel in releases {
            if rel.draft {
                continue;
            }
            let version = rel
                .tag_name
                .trim()
                .trim_start_matches(['v', 'V'])
                .to_string();
            if version.is_empty()
                || version.len() > 64
                || !version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-+_".contains(&b))
            {
                continue;
            }

            let target_map = if rel.prerelease {
                &mut prerelease_assets
            } else {
                &mut stable_assets
            };

            for platform in platforms {
                if target_map.contains_key(&platform) {
                    continue;
                }
                let Some(asset) = rel
                    .assets
                    .iter()
                    .find(|a| platform.matches_github_asset(&a.name))
                else {
                    continue;
                };
                if !(1..=MAX_RELEASE_BYTES).contains(&asset.size) {
                    continue;
                }
                let Ok(parsed_url) = Url::parse(&asset.browser_download_url) else {
                    continue;
                };
                if !self.is_url_trusted(&parsed_url) {
                    continue;
                }

                let sha256 = if let Some(h) = asset.digest.as_deref().and_then(parse_sha256_digest)
                {
                    Some(h)
                } else if let Some(sums_asset) = rel.assets.iter().find(|a| a.name == "SHA256SUMS")
                {
                    if !sums_cache.contains_key(&rel.tag_name)
                        && let Ok(parsed_sums_url) = Url::parse(&sums_asset.browser_download_url)
                        && self.is_url_trusted(&parsed_sums_url)
                        && let Ok(sums_map) = self.fetch_sha256sums(&parsed_sums_url).await
                    {
                        sums_cache.insert(rel.tag_name.clone(), sums_map);
                    }
                    sums_cache
                        .get(&rel.tag_name)
                        .and_then(|m| m.get(&asset.name))
                        .cloned()
                } else {
                    None
                };

                let Some(sha256) = sha256 else {
                    continue;
                };

                target_map.insert(
                    platform,
                    GithubReleaseAsset {
                        platform,
                        version: version.clone(),
                        filename: asset.name.clone(),
                        size_bytes: asset.size,
                        sha256,
                        browser_download_url: asset.browser_download_url.clone(),
                    },
                );
            }
        }

        let mut merged = stable_assets;
        for (platform, asset) in prerelease_assets {
            merged.entry(platform).or_insert(asset);
        }
        Ok(merged)
    }

    async fn fetch_sha256sums(&self, url: &Url) -> Result<HashMap<String, String>> {
        let mut resp = self.send_following_trusted(url, false, None).await?;
        if !resp.status().is_success() {
            return Err(Error::unavailable());
        }
        if resp
            .content_length()
            .is_some_and(|len| len > MAX_SHA256SUMS_BYTES as u64)
        {
            return Err(Error::unavailable());
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|_| Error::unavailable())? {
            if buf.len().saturating_add(chunk.len()) > MAX_SHA256SUMS_BYTES {
                return Err(Error::unavailable());
            }
            buf.extend_from_slice(&chunk);
        }
        let text = String::from_utf8(buf).map_err(|_| Error::unavailable())?;
        Ok(parse_sha256_sums(&text))
    }

    pub async fn send_download(
        &self,
        asset: &GithubReleaseAsset,
        head_only: bool,
        range_header: Option<&str>,
    ) -> Result<reqwest::Response> {
        let url = Url::parse(&asset.browser_download_url).map_err(|_| Error::unavailable())?;
        let valid_range = range_header.filter(|r| is_safe_byte_range(r));
        self.send_following_trusted(&url, head_only, valid_range)
            .await
    }

    async fn send_following_trusted(
        &self,
        initial_url: &Url,
        head_only: bool,
        range_header: Option<&str>,
    ) -> Result<reqwest::Response> {
        let mut current = initial_url.clone();
        for _ in 0..=MAX_REDIRECT_HOPS {
            if !self.is_url_trusted(&current) {
                return Err(Error::unavailable());
            }
            let mut req = if head_only {
                self.http.head(current.clone())
            } else {
                self.http.get(current.clone())
            };
            req = req
                .header(header::USER_AGENT, "certifications-api")
                .header(header::ACCEPT, "application/octet-stream");
            if let Some(range) = range_header {
                req = req.header(header::RANGE, range);
            }
            let resp = req.send().await.map_err(|_| Error::unavailable())?;
            if matches!(
                resp.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                let Some(loc) = resp
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                else {
                    return Err(Error::unavailable());
                };
                let next = current.join(loc).map_err(|_| Error::unavailable())?;
                if !self.is_url_trusted(&next) {
                    return Err(Error::unavailable());
                }
                current = next;
                continue;
            }
            return Ok(resp);
        }
        Err(Error::unavailable())
    }
}

pub fn is_trusted_github_download_url(url: &Url) -> bool {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "github.com" {
        return url.path().starts_with("/wilsonborba/")
            && url.path().contains("/releases/download/");
    }
    if let Some(prefix) = host_lower.strip_suffix(".githubusercontent.com") {
        return !prefix.is_empty()
            && !prefix.starts_with('.')
            && !prefix.ends_with('.')
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    }
    false
}

pub fn parse_sha256_digest(raw: &str) -> Option<String> {
    let hex = raw.trim().strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

pub fn parse_sha256_sums(contents: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let (Some(hash), Some(rest)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = rest.trim().trim_start_matches('*');
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && !name.is_empty() {
            map.insert(name.to_string(), hash.to_ascii_lowercase());
        }
    }
    map
}

pub fn is_safe_byte_range(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(spec) = trimmed.strip_prefix("bytes=") else {
        return false;
    };
    !spec.is_empty()
        && spec.len() <= 64
        && spec
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b',' | b' '))
}
