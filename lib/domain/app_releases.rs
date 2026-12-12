//! Release acceptance and activation. Only verified bytes can become active.
use crate::{
    core::{Error, Result, now},
    dal::{Store, fsm::ByteStream},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;

pub const MAX_RELEASE_BYTES: i64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub enum Platform {
    Android,
    LinuxX64,
}
impl Platform {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "android" => Ok(Self::Android),
            "linux-x64" => Ok(Self::LinuxX64),
            _ => Err(Error::missing()),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Android => "android",
            Self::LinuxX64 => "linux-x64",
        }
    }
    pub fn filename(self) -> &'static str {
        match self {
            Self::Android => "certifications-android.apk",
            Self::LinuxX64 => "certifications-linux-x64.tar.gz",
        }
    }
    pub fn path(self) -> &'static str {
        match self {
            Self::Android => "/apps/certifications/v1/downloads/android/apk",
            Self::LinuxX64 => "/apps/certifications/v1/downloads/linux-x64/tar.gz",
        }
    }
    pub fn mime(self) -> &'static str {
        match self {
            Self::Android => "application/vnd.android.package-archive",
            Self::LinuxX64 => "application/gzip",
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
