use crate::{
    core::{Error, Result, now},
    dal::{
        AnyQuery, Store, new_id,
        schemas::{self, DraftSchema, SchemaField},
    },
    domain::{
        auth::{CallerIdentity, require_owner},
        authoring::{ORIGIN_CORTEX, ORIGIN_CREATOR},
        generations::{
            LEGACY_QUESTION_SCHEMA_VERSION, QUESTION_SCHEMA_NAME, QUESTION_SCHEMA_VERSION,
        },
        guardrail,
        provenance::{QuestionProvenanceStats, REUSED_PUBLIC_VERSION, question_provenance_stats},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;

pub const ATTEMPT_STATS_SCHEMA_NAME: &str = "attempt-stats-v1";
pub const ATTEMPT_STATS_SCHEMA_VERSION: i64 = 1;

#[derive(Clone, Debug, Serialize)]
pub struct AttemptVisualReference {
    pub id: String,
    pub mime_type: String,
    pub created_at: i64,
}

async fn attempt_visuals(
    store: &Store,
    doc: &Value,
    question_id: &str,
    schema_name: &str,
    schema_version: i64,
) -> Result<Vec<AttemptVisualReference>> {
    if schema_name != QUESTION_SCHEMA_NAME
        || ![LEGACY_QUESTION_SCHEMA_VERSION, QUESTION_SCHEMA_VERSION].contains(&schema_version)
    {
        return Err(Error::unavailable());
    }
    if schema_version == LEGACY_QUESTION_SCHEMA_VERSION {
        if doc
            .get("visual_ids")
            .is_some_and(|value| value.as_array().is_none_or(|ids| !ids.is_empty()))
        {
            return Err(Error::unavailable());
        }
        return Ok(Vec::new());
    }
    let Some(ids) = doc.get("visual_ids").and_then(Value::as_array) else {
        return Err(Error::unavailable());
    };
    if ids.len() > 64 {
        return Err(Error::unavailable());
    }
    let mut seen = std::collections::HashSet::new();
    let mut visuals = Vec::with_capacity(ids.len());
    for value in ids {
        let Some(id) = value.as_str() else {
            return Err(Error::unavailable());
        };
        if id.is_empty() || id.len() > 128 || id.trim() != id || !seen.insert(id) {
            return Err(Error::unavailable());
        }
        let row = sqlx::query("SELECT v.id, v.mime_type, v.created_at FROM question_visuals v JOIN question_versions qv ON qv.id = v.result_question_version_id WHERE v.id = $1 AND v.question_id = $2 AND qv.question_id = $2 AND v.mime_type = 'image/png'")
            .bind(id).bind(question_id).fetch_optional(&store.db).await?.ok_or_else(Error::missing)?;
        visuals.push(AttemptVisualReference {
            id: row.get("id"),
            mime_type: row.get("mime_type"),
            created_at: row.get("created_at"),
        });
    }
    Ok(visuals)
}

#[derive(Clone, Debug, Serialize)]
pub struct TakingQuestion {
    pub question_id: String,
    pub question_version_id: String,
    pub language: String,
    pub origin: String,
    pub prompt: String,
    pub alternatives: Value,
    pub selected_option_id: Option<String>,
    pub visuals: Vec<AttemptVisualReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_spec: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AttemptView {
    pub id: String,
    pub quiz_id: String,
    pub quiz_version_id: String,
    pub status: String,
    pub started_at: i64,
    pub completed_at: Option<i64>,
    pub monitoring_notice: String,
    pub questions: Vec<TakingQuestion>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AttemptHistoryItem {
    pub id: String,
    pub quiz_id: String,
    pub quiz_title: String,
    pub quiz_origin: String,
    pub quiz_version_id: String,
    pub attempt_sequence: i64,
    pub status: String,
    pub score_correct: i64,
    pub score_total: i64,
    pub previous_attempt_score_pct: Option<f64>,
    pub score_change_percentage_points: Option<f64>,
    pub started_at: i64,
    pub completed_at: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct AttemptHistoryFilter {
    pub search: Option<String>,
    pub started_from: Option<i64>,
    pub started_to: Option<i64>,
    pub quiz_id: Option<String>,
    pub tag: Option<String>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AttemptHistoryPage {
    pub items: Vec<AttemptHistoryItem>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct PersonalStatistics {
    pub created_quiz_count: i64,
    pub completed_attempt_count: i64,
    pub distinct_quizzes_attempted: i64,
    pub all_attempt_mean_score_pct: Option<f64>,
    pub all_attempt_score_denominator: i64,
    pub latest_attempt_per_quiz_mean_score_pct: Option<f64>,
    pub latest_attempt_per_quiz_score_denominator: i64,
    pub average_completion_time_seconds: Option<f64>,
    pub completion_time_denominator: i64,
    pub question_provenance: QuestionProvenanceStats,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ActivityEventInput {
    pub dedup_key: Option<String>,
    pub event_kind: String,
    #[serde(default)]
    pub duration_ms: i64,
    pub occurred_at: Option<i64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActivityEventRecord {
    pub id: String,
    pub event_kind: String,
    pub duration_ms: i64,
    pub occurred_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct ActivitySummary {
    pub focus_lost_count: i64,
    pub page_hidden_count: i64,
    pub page_return_count: i64,
    pub known_away_ms: i64,
    pub reconnect_count: i64,
    pub refresh_count: i64,
    pub unknown_gap_count: i64,
    pub completeness: String,
    pub disclaimer: String,
    pub events: Vec<ActivityEventRecord>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StatsGroup {
    pub correct: i64,
    pub total: i64,
    pub percentage: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ThreeGroupStats {
    pub generated_with_cortex: StatsGroup,
    pub supplied_by_creator: StatsGroup,
    pub overall: StatsGroup,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReviewedQuestion {
    pub question_id: String,
    pub question_version_id: String,
    pub language: String,
    pub origin: String,
    pub prompt: String,
    pub alternatives: Value,
    pub selected_option_id: Option<String>,
    pub correct_id: String,
    pub is_correct: bool,
    pub explanation: String,
    pub citation_ref: String,
    pub visuals: Vec<AttemptVisualReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual_spec: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AttemptResults {
    pub id: String,
    pub quiz_id: String,
    pub quiz_version_id: String,
    pub status: String,
    pub score_correct: i64,
    pub score_total: i64,
    pub started_at: i64,
    pub completed_at: Option<i64>,
    pub stats: ThreeGroupStats,
    pub activity_summary: ActivitySummary,
    pub questions: Vec<ReviewedQuestion>,
}

fn make_stats_group(correct: i64, total: i64) -> StatsGroup {
    StatsGroup {
        correct,
        total,
        percentage: if total > 0 {
            Some(((correct as f64) * 100.0) / (total as f64))
        } else {
            None
        },
    }
}

pub async fn ensure_attempt_stats_schema(store: &Store) -> Result<()> {
    if schemas::get_published(
        &store.db,
        ATTEMPT_STATS_SCHEMA_NAME,
        ATTEMPT_STATS_SCHEMA_VERSION,
    )
    .await
    .is_ok()
    {
        return Ok(());
    }
    let draft = DraftSchema {
        schema_name: ATTEMPT_STATS_SCHEMA_NAME.into(),
        version: ATTEMPT_STATS_SCHEMA_VERSION,
        description: "Attempt grading and browser activity summary".into(),
        fields: vec![
            SchemaField {
                field_path: "score_correct".into(),
                field_type: "integer".into(),
                is_required: true,
                description: "Correct answer count".into(),
            },
            SchemaField {
                field_path: "score_total".into(),
                field_type: "integer".into(),
                is_required: true,
                description: "Total question count".into(),
            },
            SchemaField {
                field_path: "completeness".into(),
                field_type: "string".into(),
                is_required: true,
                description: "Activity completeness".into(),
            },
        ],
    };
    let _ = schemas::save_draft(&store.db, &draft).await;
    schemas::publish(
        &store.db,
        ATTEMPT_STATS_SCHEMA_NAME,
        ATTEMPT_STATS_SCHEMA_VERSION,
    )
    .await?;
    Ok(())
}

async fn load_taking_questions(
    store: &Store,
    attempt_id: &str,
    quiz_version_id: &str,
) -> Result<Vec<TakingQuestion>> {
    let rows = sqlx::query(
        "SELECT qu.id AS question_id, qver.id AS qv_id, qver.language, qu.origin, qver.couch_doc_id, qver.schema_name, qver.schema_version,
                aa.selected_option_id, qvs.visual_spec_json
         FROM quiz_version_questions qvq
         JOIN question_versions qver ON qver.id = qvq.question_version_id
         JOIN questions qu ON qu.id = qver.question_id
         LEFT JOIN attempt_answers aa ON aa.attempt_id = $1 AND aa.question_version_id = qver.id
         LEFT JOIN question_version_visual_specs qvs ON qvs.question_version_id = qver.id
         WHERE qvq.quiz_version_id = $2
         ORDER BY qvq.position",
    )
    .bind(attempt_id)
    .bind(quiz_version_id)
    .fetch_all(&store.db)
    .await?;

    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let doc_id: String = r.get("couch_doc_id");
        let doc = store.docs.get(&doc_id).await?;
        let question_id: String = r.get("question_id");
        let visuals = attempt_visuals(
            store,
            &doc,
            &question_id,
            &r.get::<String, _>("schema_name"),
            r.get("schema_version"),
        )
        .await?;
        let visual_spec_raw: Option<String> = r.try_get("visual_spec_json").ok().flatten();
        let visual_spec =
            crate::domain::generation_visuals::parse_stored_visual_spec(visual_spec_raw)?;
        // Taking API NEVER returns correct_id or explanation before submission.
        out.push(TakingQuestion {
            question_id,
            question_version_id: r.get("qv_id"),
            language: r.get("language"),
            origin: r.get("origin"),
            prompt: doc["prompt"].as_str().unwrap_or("").to_string(),
            alternatives: crate::domain::question_projection::alternatives(&doc["alternatives"]),
            selected_option_id: r.try_get("selected_option_id").ok(),
            visuals,
            visual_spec,
        });
    }
    Ok(out)
}

pub fn resolve_monitoring_notice(language: Option<&str>) -> &'static str {
    let mut ranked: Vec<(f32, usize, String)> = Vec::new();
    if let Some(raw) = language {
        for (idx, item) in raw.split(',').enumerate() {
            let mut parts = item.split(';');
            let tag = parts.next().unwrap_or("").trim().to_ascii_lowercase();
            if tag.is_empty() {
                continue;
            }
            let mut q = 1.0_f32;
            for param in parts {
                if let Some(val) = param.trim().strip_prefix("q=")
                    && let Ok(parsed) = val.trim().parse::<f32>()
                    && parsed.is_finite()
                {
                    q = parsed.clamp(0.0, 1.0);
                }
            }
            if q > 0.0 {
                ranked.push((q, idx, tag));
            }
        }
    }
    ranked.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    for (_, _, tag) in ranked {
        if tag.starts_with("th") {
            return "ระบบจะบันทึกเหตุการณ์โฟกัสและการมองเห็นของเบราว์เซอร์ระหว่างทำแบบทดสอบโดยไม่มีการตัดสินทุจริตอัตโนมัติ";
        }
        if tag.starts_with("pt") {
            return "Eventos observáveis de foco e visibilidade do navegador são registrados durante tentativas ativas, sem veredictos automáticos de fraude.";
        }
        if tag.starts_with("en") {
            return "Observable browser focus and visibility events are recorded during active attempts without automated cheating verdicts.";
        }
    }
    "Observable browser focus and visibility events are recorded during active attempts without automated cheating verdicts."
}

pub async fn start_attempt(
    store: &Store,
    caller: &CallerIdentity,
    quiz_id: &str,
) -> Result<AttemptView> {
    start_attempt_with_language(store, caller, quiz_id, None).await
}

pub async fn start_attempt_with_language(
    store: &Store,
    caller: &CallerIdentity,
    quiz_id: &str,
    language: Option<&str>,
) -> Result<AttemptView> {
    let mut tx = store.db.begin().await?;
    let row = crate::domain::lifecycle::lock_quiz(store, &mut tx, quiz_id).await?;
    let owner_id: String = row.get("owner_id");
    let visibility: String = row.get("visibility");
    let active_vid: String = row.get("active_version_id");

    if visibility != "public" && owner_id != caller.user_id && !caller.is_admin() {
        return Err(Error::missing());
    }
    if row.get::<String, _>("lifecycle_status") != "active" {
        return Err(Error::conflict(
            "quiz_not_finalized: Finish this draft before taking the quiz",
        ));
    }
    if active_vid.is_empty() {
        return Err(Error::unprocessable(
            "empty_quiz: Quiz has no active version",
        ));
    }
    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_version_questions WHERE quiz_version_id = $1",
    )
    .bind(&active_vid)
    .fetch_one(&mut *tx)
    .await?;
    if total == 0 {
        return Err(Error::unprocessable("empty_quiz: Quiz has no questions"));
    }

    let attempt_id = new_id();
    let ts = now();
    crate::domain::lifecycle::lock_membership_versions(store, &mut tx, &active_vid).await?;
    crate::domain::lifecycle::observe_exact_versions(&mut tx, &caller.user_id, quiz_id).await?;
    let knowledge =
        if crate::domain::lifecycle::knowledge(&mut tx, &caller.user_id, quiz_id).await? {
            "known_answers"
        } else {
            "no_recorded_exposure"
        };
    sqlx::query(
        "INSERT INTO attempts(id, owner_id, quiz_id, quiz_version_id, status, score_correct, score_total, started_at, answer_knowledge_at_start)
         VALUES($1, $2, $3, $4, 'in_progress', 0, $5, $6, $7)",
    )
    .bind(&attempt_id)
    .bind(&caller.user_id)
    .bind(quiz_id)
    .bind(&active_vid)
    .bind(total)
    .bind(ts)
    .bind(knowledge)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO owner_activity(owner_id, total_attempts, completed_attempts, total_correct, total_answered, updated_at)
         VALUES($1, 1, 0, 0, 0, $2)
         ON CONFLICT(owner_id) DO UPDATE SET total_attempts = owner_activity.total_attempts + 1, updated_at = $2",
    )
    .bind(&caller.user_id)
    .bind(ts)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    get_attempt_with_language(store, caller, &attempt_id, language).await
}

pub async fn get_attempt(
    store: &Store,
    caller: &CallerIdentity,
    attempt_id: &str,
) -> Result<AttemptView> {
    get_attempt_with_language(store, caller, attempt_id, None).await
}

pub async fn get_attempt_with_language(
    store: &Store,
    caller: &CallerIdentity,
    attempt_id: &str,
    language: Option<&str>,
) -> Result<AttemptView> {
    let row = sqlx::query(
        "SELECT id, owner_id, quiz_id, quiz_version_id, status, started_at, completed_at
         FROM attempts WHERE id = $1",
    )
    .bind(attempt_id)
    .fetch_optional(&store.db)
    .await?
    .ok_or_else(Error::missing)?;
    let owner_id: String = row.get("owner_id");
    require_owner(caller, &owner_id)?;

    let quiz_version_id: String = row.get("quiz_version_id");
    let questions = load_taking_questions(store, attempt_id, &quiz_version_id).await?;
    Ok(AttemptView {
        id: row.get("id"),
        quiz_id: row.get("quiz_id"),
        quiz_version_id,
        status: row.get("status"),
        started_at: row.get("started_at"),
        completed_at: row.try_get("completed_at").ok(),
        monitoring_notice: resolve_monitoring_notice(language).into(),
        questions,
    })
}

pub async fn list_my_attempts(
    store: &Store,
    caller: &CallerIdentity,
    filter: &AttemptHistoryFilter,
    limit: i64,
    offset: i64,
) -> Result<AttemptHistoryPage> {
    if filter
        .started_from
        .zip(filter.started_to)
        .is_some_and(|(from, to)| from > to)
    {
        return Err(Error::unprocessable(
            "invalid_date_range: started_from must be less than or equal to started_to",
        ));
    }

    let search = filter
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let quiz_id = filter
        .quiz_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tag = filter
        .tag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let status = filter
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(status) = status
        && !matches!(status, "in_progress" | "completed" | "abandoned")
    {
        return Err(Error::unprocessable(
            "invalid_status: status must be one of 'in_progress', 'completed', 'abandoned'",
        ));
    }
    let mut count = AnyQuery::new(
        "SELECT COUNT(*) FROM attempts a JOIN quiz_versions qv ON qv.id = a.quiz_version_id WHERE a.owner_id = ",
    );
    count.push_bind_text(caller.user_id.clone());
    push_history_filters(&mut count, filter, search, quiz_id, tag, status);
    let total: i64 = count.query().fetch_one(&store.db).await?.try_get(0)?;

    let limit = limit.clamp(1, 50);
    let offset = offset.max(0);
    let mut query = AnyQuery::new(
        "WITH sequenced AS (
             SELECT a.*,
                    ROW_NUMBER() OVER (PARTITION BY quiz_id ORDER BY started_at ASC, id ASC) AS attempt_sequence,
                    LAG(CAST(CASE WHEN status = 'completed' AND score_total > 0 THEN score_correct * 100.0 / score_total END AS DOUBLE PRECISION))
                        OVER (PARTITION BY quiz_id ORDER BY started_at ASC, id ASC) AS previous_attempt_score_pct
             FROM attempts a WHERE a.owner_id = ",
    );
    query.push_bind_text(caller.user_id.clone());
    query.push(
        ")
         SELECT a.id, a.quiz_id, qv.title AS quiz_title, q.origin AS quiz_origin, a.quiz_version_id,
                a.attempt_sequence, a.status, a.score_correct, a.score_total,
                a.previous_attempt_score_pct, a.started_at, a.completed_at
         FROM sequenced a JOIN quiz_versions qv ON qv.id = a.quiz_version_id
         JOIN quizzes q ON q.id = a.quiz_id WHERE 1 = 1",
    );
    push_history_filters(&mut query, filter, search, quiz_id, tag, status);
    query
        .push(" ORDER BY a.started_at DESC, a.id DESC LIMIT ")
        .push_bind_i64(limit)
        .push(" OFFSET ")
        .push_bind_i64(offset);
    let rows = query.query().fetch_all(&store.db).await?;

    let items = rows
        .into_iter()
        .map(|r| {
            let status: String = r.try_get("status")?;
            let score_correct: i64 = r.try_get("score_correct")?;
            let score_total: i64 = r.try_get("score_total")?;
            let current_score_pct = if status == "completed" && score_total > 0 {
                Some(score_correct as f64 * 100.0 / score_total as f64)
            } else {
                None
            };
            let previous_attempt_score_pct: Option<f64> =
                r.try_get("previous_attempt_score_pct")?;
            let score_change_percentage_points = current_score_pct
                .zip(previous_attempt_score_pct)
                .map(|(current, previous)| current - previous);
            Ok(AttemptHistoryItem {
                id: r.try_get("id")?,
                quiz_id: r.try_get("quiz_id")?,
                quiz_title: r.try_get("quiz_title")?,
                quiz_origin: r.try_get("quiz_origin")?,
                quiz_version_id: r.try_get("quiz_version_id")?,
                attempt_sequence: r.try_get("attempt_sequence")?,
                status,
                score_correct,
                score_total,
                previous_attempt_score_pct,
                score_change_percentage_points,
                started_at: r.try_get("started_at")?,
                completed_at: r.try_get("completed_at")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(AttemptHistoryPage {
        items,
        total,
        limit,
        offset,
    })
}

fn push_history_filters(
    query: &mut AnyQuery,
    filter: &AttemptHistoryFilter,
    search: Option<&str>,
    quiz_id: Option<&str>,
    tag: Option<&str>,
    status: Option<&str>,
) {
    if let Some(status) = status {
        query
            .push(" AND a.status = ")
            .push_bind_text(status.to_owned());
    }
    if let Some(search) = search {
        query
            .push(" AND LOWER(qv.title) LIKE LOWER(")
            .push_bind_text(format!("%{search}%"))
            .push(")");
    }
    if let Some(from) = filter.started_from {
        query.push(" AND a.started_at >= ").push_bind_i64(from);
    }
    if let Some(to) = filter.started_to {
        query.push(" AND a.started_at <= ").push_bind_i64(to);
    }
    if let Some(quiz_id) = quiz_id {
        query
            .push(" AND a.quiz_id = ")
            .push_bind_text(quiz_id.to_owned());
    }
    if let Some(tag) = tag {
        query.push(
            " AND EXISTS (SELECT 1 FROM quiz_tags qt JOIN tags t ON t.id = qt.tag_id WHERE qt.quiz_id = a.quiz_id AND t.slug = ",
        )
        .push_bind_text(tag.to_owned())
        .push(")");
    }
}

pub async fn personal_statistics(
    store: &Store,
    caller: &CallerIdentity,
) -> Result<PersonalStatistics> {
    let created_quiz_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM quizzes WHERE owner_id = $1")
            .bind(&caller.user_id)
            .fetch_one(&store.db)
            .await?;
    let row = sqlx::query(
        "SELECT COUNT(*) AS completed_attempt_count,
                COUNT(DISTINCT quiz_id) AS distinct_quizzes_attempted,
                AVG(CAST(CASE WHEN score_total > 0 THEN score_correct * 100.0 / score_total END AS DOUBLE PRECISION)) AS all_mean,
                COALESCE(SUM(CASE WHEN score_total > 0 THEN 1 ELSE 0 END), 0) AS all_n,
                AVG(CAST(CASE WHEN latest_rank = 1 AND score_total > 0 THEN score_correct * 100.0 / score_total END AS DOUBLE PRECISION)) AS latest_mean,
                COALESCE(SUM(CASE WHEN latest_rank = 1 AND score_total > 0 THEN 1 ELSE 0 END), 0) AS latest_n,
                AVG(CAST(CASE WHEN completed_at >= started_at THEN completed_at - started_at END AS DOUBLE PRECISION)) AS duration_mean,
                COALESCE(SUM(CASE WHEN completed_at >= started_at THEN 1 ELSE 0 END), 0) AS duration_n
         FROM (
             SELECT a.*, ROW_NUMBER() OVER (
                 PARTITION BY quiz_id
                 ORDER BY (completed_at IS NULL) ASC, completed_at DESC, started_at DESC, id DESC
             ) AS latest_rank
             FROM attempts a WHERE owner_id = $1 AND status = 'completed'
         ) completed",
    )
    .bind(&caller.user_id)
    .fetch_one(&store.db)
    .await?;
    Ok(PersonalStatistics {
        created_quiz_count,
        completed_attempt_count: row.try_get("completed_attempt_count")?,
        distinct_quizzes_attempted: row.try_get("distinct_quizzes_attempted")?,
        all_attempt_mean_score_pct: row.try_get("all_mean")?,
        all_attempt_score_denominator: row.try_get("all_n")?,
        latest_attempt_per_quiz_mean_score_pct: row.try_get("latest_mean")?,
        latest_attempt_per_quiz_score_denominator: row.try_get("latest_n")?,
        average_completion_time_seconds: row.try_get("duration_mean")?,
        completion_time_denominator: row.try_get("duration_n")?,
        question_provenance: question_provenance_stats(store, "owner", &caller.user_id).await?,
    })
}

pub async fn save_answer(
    store: &Store,
    caller: &CallerIdentity,
    attempt_id: &str,
    question_id: &str,
    selected_option_id: &str,
) -> Result<()> {
    let row = sqlx::query("SELECT owner_id, quiz_version_id, status FROM attempts WHERE id = $1")
        .bind(attempt_id)
        .fetch_optional(&store.db)
        .await?
        .ok_or_else(Error::missing)?;
    let owner_id: String = row.get("owner_id");
    require_owner(caller, &owner_id)?;
    let status: String = row.get("status");
    if status != "in_progress" {
        return Err(Error::conflict(
            "attempt_already_submitted: Answers cannot be modified after submission",
        ));
    }
    let quiz_version_id: String = row.get("quiz_version_id");

    let q_row = sqlx::query(
        "SELECT qver.id AS qv_id, qver.couch_doc_id
         FROM quiz_version_questions qvq
         JOIN question_versions qver ON qver.id = qvq.question_version_id
         WHERE qvq.quiz_version_id = $1 AND qver.question_id = $2",
    )
    .bind(&quiz_version_id)
    .bind(question_id)
    .fetch_optional(&store.db)
    .await?
    .ok_or_else(Error::missing)?;
    let qv_id: String = q_row.get("qv_id");
    let doc_id: String = q_row.get("couch_doc_id");
    let doc = store.docs.get(&doc_id).await?;
    let valid_opt = doc["alternatives"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .any(|a| a["id"].as_str() == Some(selected_option_id.trim()))
        })
        .unwrap_or(false);
    if !valid_opt {
        return Err(Error::unprocessable(
            "invalid_option: Selected option is not valid for this question",
        ));
    }

    let ts = now();
    sqlx::query(
        "INSERT INTO attempt_answers(id, attempt_id, question_version_id, selected_option_id, is_correct, answered_at)
         VALUES($1, $2, $3, $4, 0, $5)
         ON CONFLICT(attempt_id, question_version_id) DO UPDATE SET selected_option_id = $4, answered_at = $5",
    )
    .bind(new_id())
    .bind(attempt_id)
    .bind(&qv_id)
    .bind(selected_option_id.trim())
    .bind(ts)
    .execute(&store.db)
    .await?;
    Ok(())
}

pub async fn record_activity_events(
    store: &Store,
    caller: &CallerIdentity,
    attempt_id: &str,
    events: Vec<ActivityEventInput>,
) -> Result<usize> {
    let row = sqlx::query("SELECT owner_id, status FROM attempts WHERE id = $1")
        .bind(attempt_id)
        .fetch_optional(&store.db)
        .await?
        .ok_or_else(Error::missing)?;
    let owner_id: String = row.get("owner_id");
    require_owner(caller, &owner_id)?;
    let status: String = row.get("status");
    if status != "in_progress" {
        return Err(Error::conflict(
            "attempt_already_submitted: Activity events only apply to active attempts",
        ));
    }

    let ts = now();
    let mut inserted = 0usize;
    for ev in events {
        if !matches!(
            ev.event_kind.as_str(),
            "focus_lost"
                | "page_hidden"
                | "page_return"
                | "away_duration"
                | "reconnect"
                | "refresh"
                | "gap_unknown"
        ) {
            return Err(Error::unprocessable(
                "invalid_event_kind: Unsupported attempt activity event kind",
            ));
        }
        let occurred_at = ev.occurred_at.unwrap_or(ts).max(0);
        let dedup_key = ev
            .dedup_key
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}:{occurred_at}", ev.event_kind));
        let res = sqlx::query(
            "INSERT INTO attempt_activity_events(id, attempt_id, dedup_key, event_kind, duration_ms, occurred_at, created_at)
             VALUES($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT(attempt_id, dedup_key) DO NOTHING",
        )
        .bind(new_id())
        .bind(attempt_id)
        .bind(&dedup_key)
        .bind(&ev.event_kind)
        .bind(ev.duration_ms.max(0))
        .bind(occurred_at)
        .bind(ts)
        .execute(&store.db)
        .await?;
        if res.rows_affected() > 0 {
            inserted += 1;
        }
    }
    Ok(inserted)
}

pub fn resolve_disclaimer(language: Option<&str>) -> &'static str {
    match language.map(str::trim) {
        Some(l) if l.starts_with("th") => {
            "สรุปวงจรชีวิตของเบราว์เซอร์ที่สังเกตได้เท่านั้น การไม่มีเหตุการณ์หรือการมีสิ่งรบกวนไม่ใช่คำตัดสินว่ามีการทุจริต"
        }
        Some(l) if l.starts_with("pt") => {
            "Resumo do ciclo de vida do navegador observado apenas; a ausência de eventos ou a presença de interrupções não é um veredito de fraude."
        }
        _ => {
            "Observed browser lifecycle summary only; absence of events or presence of interruptions is not a cheating verdict."
        }
    }
}

pub async fn load_activity_summary(
    store: &Store,
    attempt_id: &str,
    language: Option<&str>,
) -> Result<ActivitySummary> {
    let rows = sqlx::query(
        "SELECT id, event_kind, duration_ms, occurred_at
         FROM attempt_activity_events
         WHERE attempt_id = $1
         ORDER BY occurred_at ASC, created_at ASC",
    )
    .bind(attempt_id)
    .fetch_all(&store.db)
    .await?;

    let mut focus_lost_count = 0i64;
    let mut page_hidden_count = 0i64;
    let mut page_return_count = 0i64;
    let mut known_away_ms = 0i64;
    let mut reconnect_count = 0i64;
    let mut refresh_count = 0i64;
    let mut unknown_gap_count = 0i64;
    let mut events = Vec::with_capacity(rows.len());

    for r in rows {
        let kind: String = r.get("event_kind");
        let dur: i64 = r.get("duration_ms");
        match kind.as_str() {
            "focus_lost" => focus_lost_count += 1,
            "page_hidden" => page_hidden_count += 1,
            "page_return" => page_return_count += 1,
            "away_duration" => known_away_ms += dur,
            "reconnect" => reconnect_count += 1,
            "refresh" => refresh_count += 1,
            "gap_unknown" => unknown_gap_count += 1,
            _ => {}
        }
        events.push(ActivityEventRecord {
            id: r.get("id"),
            event_kind: kind,
            duration_ms: dur,
            occurred_at: r.get("occurred_at"),
        });
    }

    let completeness = if unknown_gap_count > 0 || reconnect_count > 0 || refresh_count > 0 {
        "partial_with_interruptions"
    } else if events.is_empty() {
        "no_events_recorded"
    } else {
        "complete_observed"
    };

    Ok(ActivitySummary {
        focus_lost_count,
        page_hidden_count,
        page_return_count,
        known_away_ms,
        reconnect_count,
        refresh_count,
        unknown_gap_count,
        completeness: completeness.into(),
        disclaimer: resolve_disclaimer(language).into(),
        events,
    })
}

pub async fn submit_attempt(
    store: &Store,
    caller: &CallerIdentity,
    attempt_id: &str,
) -> Result<AttemptResults> {
    let row = sqlx::query(
        "SELECT owner_id, quiz_id, quiz_version_id, status FROM attempts WHERE id = $1",
    )
    .bind(attempt_id)
    .fetch_optional(&store.db)
    .await?
    .ok_or_else(Error::missing)?;
    let owner_id: String = row.get("owner_id");
    require_owner(caller, &owner_id)?;
    let status: String = row.get("status");
    if status == "completed" {
        return get_results(store, caller, attempt_id).await;
    }

    let quiz_version_id: String = row.get("quiz_version_id");
    let q_rows = sqlx::query(
        "SELECT qver.id AS qv_id, qver.couch_doc_id, aa.selected_option_id
         FROM quiz_version_questions qvq
         JOIN question_versions qver ON qver.id = qvq.question_version_id
         LEFT JOIN attempt_answers aa ON aa.attempt_id = $1 AND aa.question_version_id = qver.id
         WHERE qvq.quiz_version_id = $2
         ORDER BY qvq.position",
    )
    .bind(attempt_id)
    .bind(&quiz_version_id)
    .fetch_all(&store.db)
    .await?;

    let mut score_correct = 0i64;
    let score_total = q_rows.len() as i64;
    let mut answered_count = 0i64;
    let mut updates = Vec::new();

    for qr in q_rows {
        let qv_id: String = qr.get("qv_id");
        let doc_id: String = qr.get("couch_doc_id");
        let selected: Option<String> = qr.try_get("selected_option_id").ok();
        let doc = store.docs.get(&doc_id).await?;
        let correct_id = doc["correct_id"].as_str().unwrap_or("");
        let is_correct = selected.as_deref() == Some(correct_id);
        if selected.is_some() {
            answered_count += 1;
        }
        if is_correct {
            score_correct += 1;
        }
        updates.push((qv_id, if is_correct { 1i64 } else { 0i64 }));
    }

    let ts = now();
    let mut tx = store.db.begin().await?;
    let quiz_id: String = row.get("quiz_id");
    crate::domain::lifecycle::lock_quiz(store, &mut tx, &quiz_id).await?;
    let attempt_lock = if store.postgres() {
        "SELECT status,answer_knowledge_at_start FROM attempts WHERE id=$1 FOR UPDATE"
    } else {
        "SELECT status,answer_knowledge_at_start FROM attempts WHERE id=$1"
    };
    let current = sqlx::query(attempt_lock)
        .bind(attempt_id)
        .fetch_one(&mut *tx)
        .await?;
    if current.get::<String, _>("status") == "completed" {
        tx.rollback().await?;
        return get_results(store, caller, attempt_id).await;
    }
    crate::domain::lifecycle::lock_membership_versions(store, &mut tx, &quiz_version_id).await?;
    crate::domain::lifecycle::observe_attempt_versions(
        &mut tx,
        &caller.user_id,
        &quiz_id,
        &quiz_version_id,
    )
    .await?;
    let start_knowledge: String = current.get("answer_knowledge_at_start");
    let completion_knowledge = if start_knowledge == "known_answers"
        || crate::domain::lifecycle::knowledge(&mut tx, &caller.user_id, &quiz_id).await?
    {
        "known_answers"
    } else if start_knowledge == "legacy_unknown" {
        "legacy_unknown"
    } else {
        "no_recorded_exposure"
    };

    for (qv_id, correct_flag) in updates {
        sqlx::query(
            "UPDATE attempt_answers SET is_correct = $1 WHERE attempt_id = $2 AND question_version_id = $3",
        )
        .bind(correct_flag)
        .bind(attempt_id)
        .bind(qv_id)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "UPDATE attempts SET status = 'completed', score_correct = $1, score_total = $2, completed_at = $3, answer_knowledge_at_completion=$5 WHERE id = $4",
    )
    .bind(score_correct)
    .bind(score_total)
    .bind(ts)
    .bind(attempt_id)
    .bind(completion_knowledge)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE owner_activity
         SET completed_attempts = completed_attempts + 1,
             total_correct = total_correct + $1,
             total_answered = total_answered + $2,
             updated_at = $3
         WHERE owner_id = $4",
    )
    .bind(score_correct)
    .bind(answered_count)
    .bind(ts)
    .bind(&owner_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let activity = load_activity_summary(store, attempt_id, None).await?;
    let _ = ensure_attempt_stats_schema(store).await;
    let doc_id = new_id();
    let stats_payload = json!({
        "score_correct": score_correct,
        "score_total": score_total,
        "completeness": activity.completeness,
    });
    if guardrail::store_validated_document(
        store,
        ATTEMPT_STATS_SCHEMA_NAME,
        ATTEMPT_STATS_SCHEMA_VERSION,
        &doc_id,
        &stats_payload,
    )
    .await
    .is_ok()
    {
        let _ = sqlx::query(
            "INSERT INTO attempt_statistics(id, attempt_id, schema_name, schema_version, couch_doc_id, created_at)
             VALUES($1, $2, $3, $4, $5, $6)",
        )
        .bind(new_id())
        .bind(attempt_id)
        .bind(ATTEMPT_STATS_SCHEMA_NAME)
        .bind(ATTEMPT_STATS_SCHEMA_VERSION)
        .bind(&doc_id)
        .bind(ts)
        .execute(&store.db)
        .await;
    }

    get_results(store, caller, attempt_id).await
}

pub async fn get_results(
    store: &Store,
    caller: &CallerIdentity,
    attempt_id: &str,
) -> Result<AttemptResults> {
    let row = sqlx::query(
        "SELECT id, owner_id, quiz_id, quiz_version_id, status, score_correct, score_total, started_at, completed_at
         FROM attempts WHERE id = $1",
    )
    .bind(attempt_id)
    .fetch_optional(&store.db)
    .await?
    .ok_or_else(Error::missing)?;
    let owner_id: String = row.get("owner_id");
    require_owner(caller, &owner_id)?;
    let status: String = row.get("status");
    if status != "completed" {
        return Err(Error::unprocessable(
            "attempt_not_completed: Results and answer keys are only available after submission",
        ));
    }

    let quiz_version_id: String = row.get("quiz_version_id");
    let q_rows = sqlx::query(
        "SELECT qu.id AS question_id, qver.id AS qv_id, qver.language, qu.origin, qver.couch_doc_id, qver.schema_name, qver.schema_version,
                qvq.source_scope,
                aa.selected_option_id, aa.is_correct, qvs.visual_spec_json
         FROM quiz_version_questions qvq
         JOIN question_versions qver ON qver.id = qvq.question_version_id
         JOIN questions qu ON qu.id = qver.question_id
         LEFT JOIN attempt_answers aa ON aa.attempt_id = $1 AND aa.question_version_id = qver.id
         LEFT JOIN question_version_visual_specs qvs ON qvs.question_version_id = qver.id
         WHERE qvq.quiz_version_id = $2
         ORDER BY qvq.position",
    )
    .bind(attempt_id)
    .bind(&quiz_version_id)
    .fetch_all(&store.db)
    .await?;

    let mut questions = Vec::with_capacity(q_rows.len());
    let mut cortex_correct = 0i64;
    let mut cortex_total = 0i64;
    let mut creator_correct = 0i64;
    let mut creator_total = 0i64;

    for r in q_rows {
        let doc_id: String = r.get("couch_doc_id");
        let origin: String = r.get("origin");
        let source_scope: String = r.get("source_scope");
        let selected: Option<String> = r.try_get("selected_option_id").ok();
        let doc = store.docs.get(&doc_id).await?;
        let question_id: String = r.get("question_id");
        let visuals = attempt_visuals(
            store,
            &doc,
            &question_id,
            &r.get::<String, _>("schema_name"),
            r.get("schema_version"),
        )
        .await?;
        let visual_spec_raw: Option<String> = r.try_get("visual_spec_json").ok().flatten();
        let visual_spec =
            crate::domain::generation_visuals::parse_stored_visual_spec(visual_spec_raw)?;
        let correct_id = doc["correct_id"].as_str().unwrap_or("").to_string();
        let is_correct = selected.as_deref() == Some(correct_id.as_str());

        if origin == ORIGIN_CORTEX {
            cortex_total += 1;
            if is_correct {
                cortex_correct += 1;
            }
        } else if origin == ORIGIN_CREATOR {
            creator_total += 1;
            if is_correct {
                creator_correct += 1;
            }
        }

        questions.push(ReviewedQuestion {
            question_id,
            question_version_id: r.get("qv_id"),
            language: r.get("language"),
            origin,
            prompt: doc["prompt"].as_str().unwrap_or("").to_string(),
            alternatives: crate::domain::question_projection::alternatives(&doc["alternatives"]),
            selected_option_id: selected,
            correct_id,
            is_correct,
            explanation: doc["explanation"].as_str().unwrap_or("").to_string(),
            citation_ref: if source_scope == REUSED_PUBLIC_VERSION {
                String::new()
            } else {
                doc["citation_ref"].as_str().unwrap_or("").to_string()
            },
            visuals,
            visual_spec,
        });
    }

    let score_correct: i64 = row.get("score_correct");
    let score_total: i64 = row.get("score_total");
    let stats = ThreeGroupStats {
        generated_with_cortex: make_stats_group(cortex_correct, cortex_total),
        supplied_by_creator: make_stats_group(creator_correct, creator_total),
        overall: make_stats_group(score_correct, score_total),
    };
    let quiz_lang = questions.first().map(|q| q.language.as_str());
    let activity_summary = load_activity_summary(store, attempt_id, quiz_lang).await?;

    Ok(AttemptResults {
        id: row.get("id"),
        quiz_id: row.get("quiz_id"),
        quiz_version_id,
        status,
        score_correct,
        score_total,
        started_at: row.get("started_at"),
        completed_at: row.try_get("completed_at").ok(),
        stats,
        activity_summary,
        questions,
    })
}

pub async fn get_attempt_question_visual(
    store: &Store,
    caller: &CallerIdentity,
    attempt_id: &str,
    question_version_id: &str,
    visual_id: &str,
) -> Result<(Vec<u8>, String)> {
    let attempt = sqlx::query("SELECT owner_id, quiz_version_id FROM attempts WHERE id = $1")
        .bind(attempt_id)
        .fetch_optional(&store.db)
        .await?
        .ok_or_else(Error::missing)?;
    let owner_id: String = attempt.get("owner_id");
    if owner_id != caller.user_id {
        return Err(Error::missing());
    }
    let quiz_version_id: String = attempt.get("quiz_version_id");
    let pinned = sqlx::query(
        "SELECT qv.question_id, qv.couch_doc_id, qv.schema_name, qv.schema_version FROM quiz_version_questions qvq JOIN question_versions qv ON qv.id = qvq.question_version_id WHERE qvq.quiz_version_id = $1 AND qvq.question_version_id = $2",
    ).bind(&quiz_version_id).bind(question_version_id).fetch_optional(&store.db).await?.ok_or_else(Error::missing)?;
    let question_id: String = pinned.get("question_id");
    let doc_id: String = pinned.get("couch_doc_id");
    let doc = store.docs.get(&doc_id).await?;
    let visuals = attempt_visuals(
        store,
        &doc,
        &question_id,
        &pinned.get::<String, _>("schema_name"),
        pinned.get("schema_version"),
    )
    .await?;
    if !visuals.iter().any(|visual| visual.id == visual_id) {
        return Err(Error::missing());
    }
    let asset = sqlx::query(
        "SELECT v.fsm_ref, v.mime_type FROM question_visuals v JOIN question_versions qv ON qv.id = v.result_question_version_id WHERE v.id = $1 AND v.question_id = $2 AND qv.question_id = $2 AND v.mime_type = 'image/png'",
    )
    .bind(visual_id)
    .bind(&question_id)
    .fetch_optional(&store.db)
    .await?
    .ok_or_else(Error::missing)?;
    let bytes = store
        .fsm
        .get_bytes(&asset.get::<String, _>("fsm_ref"))
        .await?;
    Ok((bytes, asset.get("mime_type")))
}
