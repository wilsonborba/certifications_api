pub mod logs;

// Match the gateway V2 long-turn budget. File/control calls keep their own
// shorter client deadline; only synchronous Cortex chats use this duration.
pub const CORTEX_CHAT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3000);

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error(pub StatusCode, pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.0, self.1)
    }
}

impl std::error::Error for Error {}

impl Error {
    pub fn bad(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }
    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self(StatusCode::UNAUTHORIZED, message.into())
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self(StatusCode::FORBIDDEN, message.into())
    }
    pub fn missing() -> Self {
        Self(
            StatusCode::NOT_FOUND,
            "not_found: Resource not found".into(),
        )
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, message.into())
    }
    pub fn unprocessable(message: impl Into<String>) -> Self {
        Self(StatusCode::UNPROCESSABLE_ENTITY, message.into())
    }
    pub fn unavailable() -> Self {
        Self(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable: Required service is unavailable".into(),
        )
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (code, msg) = match self.1.split_once(": ") {
            Some((c, m)) if !c.is_empty() && !c.contains(' ') => (c, m),
            _ => (
                match self.0 {
                    StatusCode::BAD_REQUEST => "invalid_request",
                    StatusCode::UNAUTHORIZED => "unauthorized",
                    StatusCode::FORBIDDEN => "forbidden",
                    StatusCode::NOT_FOUND => "not_found",
                    StatusCode::CONFLICT => "conflict",
                    StatusCode::UNPROCESSABLE_ENTITY => "validation_failed",
                    StatusCode::TOO_MANY_REQUESTS => "rate_limited",
                    _ => "service_unavailable",
                },
                self.1.as_str(),
            ),
        };
        (self.0, Json(json!({ "error": code, "message": msg }))).into_response()
    }
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(module = "dal", "Database error: {err}");
        Self::unavailable()
    }
}

pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Optional private provider connection. Retrieval behavior and model identity
/// are fixed in code; an unset endpoint keeps the lexical search available.
pub fn public_search_embedding_url() -> String {
    env("PUBLIC_SEARCH_EMBEDDING_URL", "")
}

fn default_clamav_data_dir() -> String {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.trim().is_empty()
    {
        return format!("{}/certifications_api/clamav", xdg.trim_end_matches('/'));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return format!(
            "{}/.local/share/certifications_api/clamav",
            home.trim_end_matches('/')
        );
    }
    "var/clamav".to_string()
}

#[derive(Clone, Debug, Default)]
pub struct ClamAvSettings {
    pub data_dir: String,
    pub clamscan_bin: String,
    pub freshclam_bin: String,
    pub freshclam_conf: String,
    pub signatures_dir: String,
    pub lib_dir: String,
    pub certs_dir: String,
}

impl ClamAvSettings {
    pub fn from_env() -> Self {
        let d = env("CLAMAV_DATA_DIR", &default_clamav_data_dir());
        Self {
            clamscan_bin: env("CLAMSCAN_BIN", &format!("{d}/usr/local/bin/clamscan")),
            freshclam_bin: env("FRESHCLAM_BIN", &format!("{d}/usr/local/bin/freshclam")),
            freshclam_conf: env("FRESHCLAM_CONF", &format!("{d}/etc/freshclam.conf")),
            signatures_dir: env("CLAMAV_SIGNATURES_DIR", &format!("{d}/signatures")),
            lib_dir: env("CLAMAV_LIB_DIR", &format!("{d}/usr/local/lib")),
            certs_dir: env("CLAMAV_CERTS_DIR", &format!("{d}/usr/local/etc/certs")),
            data_dir: d,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub development: bool,
    pub database_url: String,
    pub redis_url: String,
    pub redis_namespace: String,
    pub couch_url: String,
    pub couch_database: String,
    pub couch_user: String,
    pub couch_password: String,
    pub fsm_url: String,
    pub fsm_key: String,
    pub fsm_app_name: String,
    pub annotations_url: String,
    pub cortex_url: String,
    pub reports_url: String,
    pub gateway_url: String,
    pub certifications_service_key: String,
    pub clamav: ClamAvSettings,
}

impl Settings {
    pub fn from_env() -> Self {
        let db_url = env("DATABASE_URL", "");
        let database_url = if !db_url.is_empty() {
            db_url
        } else {
            let host = env("CERTIFICATIONS_DB_HOST", "");
            let port = env("CERTIFICATIONS_DB_PORT", "5432");
            let user = env("CERTIFICATIONS_DB_USER", "");
            let pass = env("CERTIFICATIONS_DB_PASSWORD", "");
            let name = env("CERTIFICATIONS_DB_NAME", "");
            let ssl = env("CERTIFICATIONS_DB_SSLMODE", "prefer");
            if !host.is_empty() && !user.is_empty() && !name.is_empty() {
                format!("postgresql://{user}:{pass}@{host}:{port}/{name}?sslmode={ssl}")
            } else {
                String::new()
            }
        };
        Self {
            host: env("HOST", "0.0.0.0"),
            port: env("PORT", "8000").parse().unwrap_or(8000),
            development: matches!(
                env("DEVELOPMENT", "false").to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            ),
            database_url,
            redis_url: env("REDIS_URL", ""),
            redis_namespace: env("REDIS_NAMESPACE", "certifications_api:"),
            couch_url: env("COUCHDB_URL", ""),
            couch_database: env("COUCHDB_DATABASE", "certifications"),
            couch_user: env("COUCHDB_USER", ""),
            couch_password: env("COUCHDB_PASSWORD", ""),
            fsm_url: env("FSM_URL", &env("FSM_MEDIA_ENDPOINT", "")),
            fsm_key: env("FSM_KEY", &env("FSM_APP_KEY", "")),
            fsm_app_name: env("FSM_APP_NAME", "certifications"),
            annotations_url: env("ANNOTATIONS_URL", ""),
            cortex_url: env("CORTEX_URL", ""),
            reports_url: env("REPORTS_URL", ""),
            gateway_url: env("GATEWAY_URL", ""),
            certifications_service_key: env("CERTIFICATIONS_SERVICE_KEY", ""),
            clamav: ClamAvSettings::from_env(),
        }
    }
}
