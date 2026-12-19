pub mod annotations;
pub mod cortex;
pub mod documents;
pub mod embeddings;
pub mod fsm;
pub mod reports;
pub mod scanner;
pub mod schemas;

mod any_query;
pub(crate) use any_query::AnyQuery;

use crate::core::{Error, Result, Settings};
use sqlx::{AnyPool, ConnectOptions, any::AnyPoolOptions};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DatabaseBackend {
    Postgres,
    Sqlite,
}

pub const SQLITE_MIGRATIONS: [&str; 27] = [
    include_str!("../../migrations/001_v2_schema.sql"),
    include_str!("../../tests/sqlite/002_v2_studies_sources.sql"),
    include_str!("../../tests/sqlite/003_v2_generation_events.sql"),
    include_str!("../../tests/sqlite/004_v2_authoring_origin.sql"),
    include_str!("../../tests/sqlite/005_v2_attempt_activity.sql"),
    include_str!("../../tests/sqlite/006_v2_certificates_snapshot.sql"),
    include_str!("../../tests/sqlite/007_v2_drop_legacy_waitlist.sql"),
    include_str!("../../tests/sqlite/008_v2_quiz_question_provenance.sql"),
    include_str!("../../tests/sqlite/009_v2_public_question_search.sql"),
    include_str!("../../tests/sqlite/010_v2_source_provenance.sql"),
    include_str!("../../tests/sqlite/011_v2_study_prepared_config.sql"),
    include_str!("../../tests/sqlite/012_v2_generation_source_snapshot.sql"),
    include_str!("../../tests/sqlite/013_v2_generation_source_external_ref.sql"),
    include_str!("../../tests/sqlite/014_v2_report_source_snapshot.sql"),
    include_str!("../../tests/sqlite/015_v2_one_active_generation_per_owner.sql"),
    include_str!("../../tests/sqlite/016_v2_question_visual_jobs.sql"),
    include_str!("../../tests/sqlite/017_v2_canonical_question_visuals.sql"),
    include_str!("../../tests/sqlite/018_v2_app_releases.sql"),
    include_str!("../../tests/sqlite/020_v2_visual_report_provenance.sql"),
    include_str!("../../tests/sqlite/021_v2_generation_launch_intent.sql"),
    include_str!("../../tests/sqlite/022_v2_manual_study_lifecycle.sql"),
    include_str!("../../tests/sqlite/023_v2_generation_provider_outcomes.sql"),
    include_str!("../../tests/sqlite/024_v2_quiz_lifecycle_answer_knowledge.sql"),
    include_str!("../../tests/sqlite/025_v2_public_question_embeddings.sql"),
    include_str!("../../tests/sqlite/026_v2_generated_visual_provenance.sql"),
    include_str!("../../tests/sqlite/027_v2_question_visual_specs.sql"),
    include_str!("../../tests/sqlite/028_v2_apple_app_releases.sql"),
];

#[derive(Clone)]
pub struct Store {
    pub db: AnyPool,
    pub annotations: Option<annotations::Annotations>,
    pub(crate) database_backend: DatabaseBackend,
    pub(crate) sqlite_worker_lock: Arc<tokio::sync::Mutex<()>>,
    pub(crate) question_visual_operation_slots: Arc<tokio::sync::Semaphore>,
    pub docs: documents::Documents,
    pub fsm: Arc<dyn fsm::FsmClient>,
    pub scanner: Arc<dyn scanner::VirusScanner>,
    pub cortex: Arc<dyn cortex::CortexClient>,
    pub embeddings: Arc<dyn embeddings::EmbeddingClient>,
    pub reports: Arc<dyn reports::ReportsClient>,
}

impl Store {
    pub async fn connect(settings: &Settings) -> Result<Self> {
        sqlx::any::install_default_drivers();
        if settings.database_url.is_empty() {
            return Err(Error::unavailable());
        }
        let scheme = settings
            .database_url
            .split_once(':')
            .map(|(scheme, _)| scheme.to_ascii_lowercase())
            .unwrap_or_default();
        let database_backend = match scheme.as_str() {
            "postgres" | "postgresql" => DatabaseBackend::Postgres,
            "sqlite" => DatabaseBackend::Sqlite,
            _ => return Err(Error::unavailable()),
        };
        let annotations = annotations::Annotations::new(&settings.annotations_url)?;
        let fsm = fsm::HttpFsm::client(
            &settings.fsm_url,
            &settings.fsm_key,
            &settings.fsm_app_name,
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|_| Error::unavailable())?,
        )?;
        let db = AnyPoolOptions::new()
            .max_connections(5)
            .connect(&settings.database_url)
            .await?;
        // Read-only boot gate. Schema creation remains an explicit deployment step.
        schemas::check_builtin_contracts(&db).await?;
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|_| Error::unavailable())?;
        Ok(Self {
            annotations: Some(annotations),
            db,
            database_backend,
            sqlite_worker_lock: Arc::new(tokio::sync::Mutex::new(())),
            question_visual_operation_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            docs: documents::Documents::remote(settings, http.clone()),
            fsm,
            scanner: Arc::new(scanner::ClamScanner::with_runtime(
                &settings.clamav.clamscan_bin,
                Some(std::path::PathBuf::from(&settings.clamav.signatures_dir)),
                Some(std::path::PathBuf::from(&settings.clamav.lib_dir)),
                Some(std::path::PathBuf::from(&settings.clamav.certs_dir)),
            )),
            cortex: cortex::HttpCortex::client(&settings.cortex_url, http.clone()),
            embeddings: embeddings::HttpEmbeddings::configured(
                &crate::core::public_search_embedding_url(),
            ),
            reports: reports::HttpReports::client(&settings.reports_url, http),
        })
    }

    pub async fn fixture() -> Self {
        sqlx::any::install_default_drivers();
        let db = AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("PRAGMA foreign_keys=ON")
            .execute(&db)
            .await
            .unwrap();
        for migration in SQLITE_MIGRATIONS {
            sqlx::raw_sql(migration).execute(&db).await.unwrap();
        }
        Self {
            annotations: None,
            db,
            database_backend: DatabaseBackend::Sqlite,
            sqlite_worker_lock: Arc::new(tokio::sync::Mutex::new(())),
            question_visual_operation_slots: Arc::new(tokio::sync::Semaphore::new(2)),
            docs: documents::Documents::Memory(documents::Documents::memory()),
            fsm: fsm::MemoryFsm::new(),
            scanner: Arc::new(CleanFixtureScanner),
            cortex: Arc::new(cortex::DisabledCortex),
            embeddings: Arc::new(embeddings::DisabledEmbedding),
            reports: Arc::new(reports::DisabledReports),
        }
    }

    pub async fn ready(&self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&self.db).await?;
        Ok(())
    }

    pub fn postgres(&self) -> bool {
        self.db
            .connect_options()
            .to_url_lossy()
            .scheme()
            .starts_with("postgres")
    }
}

struct CleanFixtureScanner;

impl scanner::VirusScanner for CleanFixtureScanner {
    fn scan_bytes<'a>(&'a self, bytes: &'a [u8]) -> scanner::BoxFuture<'a, scanner::ScanVerdict> {
        Box::pin(async move {
            if bytes.windows(5).any(|w| w == b"EICAR") {
                scanner::ScanVerdict::Infected("Eicar-Test-Signature".into())
            } else {
                scanner::ScanVerdict::Clean
            }
        })
    }
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn memory_docs(docs: &documents::Documents) -> Option<Arc<documents::MemoryDocs>> {
    match docs {
        documents::Documents::Memory(m) => Some(m.clone()),
        documents::Documents::Remote(_) => None,
    }
}
