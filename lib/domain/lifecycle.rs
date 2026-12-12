//! Quiz readiness is independent of study retention and public discoverability.
use crate::{
    core::{Error, Result, now},
    dal::Store,
    domain::auth::{CallerIdentity, require_owner},
};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::{Any, Row, Transaction};

#[derive(Clone, Debug, Serialize)]
pub struct QuizLifecycle {
    pub quiz_id: String,
    pub quiz_version_id: Option<String>,
    pub quiz_lifecycle: String,
    pub visibility: String,
    pub can_edit: bool,
    pub can_finalize: bool,
    pub can_adopt_draft: bool,
    pub can_publish: bool,
    pub answer_knowledge_known: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionDecision {
    #[serde(deserialize_with = "required_nullable_version")]
    pub expected_quiz_version_id: Option<String>,
}

pub(crate) fn conflict(message: &str) -> Error {
    Error(StatusCode::CONFLICT, message.into())
}

pub(crate) async fn lock_quiz(
    store: &Store,
    tx: &mut Transaction<'_, Any>,
    quiz_id: &str,
) -> Result<sqlx::any::AnyRow> {
    let query = if store.postgres() {
        "SELECT owner_id, study_id, lifecycle_status, active_version_id, visibility FROM quizzes WHERE id=$1 FOR UPDATE"
    } else {
        "SELECT owner_id, study_id, lifecycle_status, active_version_id, visibility FROM quizzes WHERE id=$1"
    };
    sqlx::query(query)
        .bind(quiz_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::missing)
}
pub(crate) async fn require_draft(
    store: &Store,
    tx: &mut Transaction<'_, Any>,
    quiz_id: &str,
) -> Result<()> {
    let row = lock_quiz(store, tx, quiz_id).await?;
    if row.get::<String, _>("lifecycle_status") != "draft" {
        return Err(conflict(
            "quiz_not_editable: Only an explicitly editable draft can be changed",
        ));
    }
    Ok(())
}
pub(crate) async fn knowledge(
    tx: &mut Transaction<'_, Any>,
    actor: &str,
    quiz: &str,
) -> Result<bool> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM quiz_answer_knowledge WHERE actor_id=$1 AND quiz_id=$2",
    )
    .bind(actor)
    .bind(quiz)
    .fetch_one(&mut **tx)
    .await?;
    Ok(count > 0)
}
pub(crate) async fn record_knowledge(
    tx: &mut Transaction<'_, Any>,
    actor: &str,
    quiz: &str,
    reason: &str,
    version: Option<&str>,
) -> Result<()> {
    sqlx::query("INSERT INTO quiz_answer_knowledge(actor_id,quiz_id,recorded_at,reason,question_version_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT(actor_id,quiz_id) DO NOTHING")
        .bind(actor).bind(quiz).bind(now()).bind(reason).bind(version).execute(&mut **tx).await?;
    if let Some(version) = version {
        sqlx::query("INSERT INTO question_answer_knowledge(actor_id,question_version_id,recorded_at,reason) VALUES($1,$2,$3,$4) ON CONFLICT(actor_id,question_version_id) DO NOTHING")
          .bind(actor).bind(version).bind(now()).bind(reason).execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn decide(
    store: &Store,
    caller: &CallerIdentity,
    study_id: &str,
    input: VersionDecision,
    adopt: bool,
) -> Result<QuizLifecycle> {
    let mut tx = store.db.begin().await?;
    let query = if store.postgres() {
        "SELECT owner_id,quiz_id,status,expires_at FROM studies WHERE id=$1 FOR UPDATE"
    } else {
        "SELECT owner_id,quiz_id,status,expires_at FROM studies WHERE id=$1"
    };
    let study = sqlx::query(query)
        .bind(study_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(Error::missing)?;
    require_owner(caller, &study.get::<String, _>("owner_id"))?;
    if study.get::<String, _>("status") == "expired"
        || (study.get::<String, _>("status") == "draft"
            && study
                .get::<Option<i64>, _>("expires_at")
                .is_some_and(|t| t < now()))
    {
        return Err(Error(
            StatusCode::GONE,
            "study_expired: Study draft expired".into(),
        ));
    }
    let quiz: String = study.get("quiz_id");
    if quiz.is_empty() {
        return Err(Error::unprocessable("empty_quiz: No saved quiz to finish"));
    }
    let row = lock_quiz(store, &mut tx, &quiz).await?;
    require_owner(caller, &row.get::<String, _>("owner_id"))?;
    let version: String = row.get("active_version_id");
    if input.expected_quiz_version_id.as_deref().unwrap_or("") != version {
        return Err(conflict(
            "quiz_version_changed: Reload the current quiz before confirming",
        ));
    }
    let jobs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM generation_jobs WHERE study_id=$1 AND status IN ('queued','running')",
    )
    .bind(study_id)
    .fetch_one(&mut *tx)
    .await?;
    if jobs > 0 {
        return Err(conflict(
            "generation_in_progress: Stop or finish generation before this decision",
        ));
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM quiz_version_questions WHERE quiz_version_id=$1")
            .bind(&version)
            .fetch_one(&mut *tx)
            .await?;
    let current: String = row.get("lifecycle_status");
    let next = if adopt {
        if current != "legacy_unclassified" && current != "draft" {
            return Err(conflict(
                "quiz_not_editable: A finalized quiz cannot become a draft",
            ));
        }
        "draft"
    } else {
        if version.is_empty() || count == 0 {
            return Err(Error::unprocessable(
                "empty_quiz: Save at least one question before finishing",
            ));
        }
        "active"
    };
    sqlx::query("UPDATE quizzes SET lifecycle_status=$1,finalized_version_id=CASE WHEN $1='active' THEN active_version_id ELSE finalized_version_id END,finalized_at=CASE WHEN $1='active' THEN COALESCE(finalized_at,$2) ELSE finalized_at END,updated_at=$2 WHERE id=$3")
        .bind(next).bind(now()).bind(&quiz).execute(&mut *tx).await?;
    sqlx::query("UPDATE studies SET status='active',expires_at=NULL,updated_at=$1 WHERE id=$2")
        .bind(now())
        .bind(study_id)
        .execute(&mut *tx)
        .await?;
    lock_membership_versions(store, &mut tx, &version).await?;
    observe_exact_versions(&mut tx, &caller.user_id, &quiz).await?;
    let known = knowledge(&mut tx, &caller.user_id, &quiz).await?;
    let visibility: String = row.get("visibility");
    let result = QuizLifecycle {
        quiz_id: quiz,
        quiz_version_id: (!version.is_empty()).then_some(version),
        quiz_lifecycle: next.into(),
        visibility: visibility.clone(),
        can_edit: next == "draft",
        can_finalize: next == "draft" && count > 0,
        can_adopt_draft: false,
        can_publish: visibility == "private" && count > 0,
        answer_knowledge_known: known,
    };
    tx.commit().await?;
    Ok(result)
}

#[derive(Clone, Debug, Serialize)]
pub struct StudyQuizLifecycle {
    pub quiz_lifecycle: String,
    pub quiz_version_id: Option<String>,
    pub can_edit: bool,
    pub can_finalize: bool,
    pub can_adopt_draft: bool,
    pub can_publish: bool,
    pub answer_knowledge_known: bool,
}
impl Default for StudyQuizLifecycle {
    fn default() -> Self {
        Self {
            quiz_lifecycle: "draft".into(),
            quiz_version_id: None,
            can_edit: true,
            can_finalize: false,
            can_adopt_draft: false,
            can_publish: false,
            answer_knowledge_known: false,
        }
    }
}
/// One owner-filtered query for the page; no per-study ledger/job round trips.
pub(crate) async fn attach(
    store: &Store,
    caller: &CallerIdentity,
    items: &mut [crate::domain::studies::StudySummary],
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut query = crate::dal::AnyQuery::new(
        "SELECT s.id,q.lifecycle_status,q.active_version_id,CASE WHEN k.actor_id IS NOT NULL OR EXISTS(SELECT 1 FROM quiz_version_questions member JOIN question_answer_knowledge exposure ON exposure.question_version_id=member.question_version_id AND exposure.actor_id=s.owner_id WHERE member.quiz_version_id=q.active_version_id) THEN s.owner_id ELSE '' END AS known_actor,q.visibility,(SELECT COUNT(*) FROM quiz_version_questions v WHERE v.quiz_version_id=q.active_version_id) AS question_count, (SELECT COUNT(*) FROM generation_jobs j WHERE j.study_id=s.id AND j.status IN ('queued','running')) AS active_jobs FROM studies s LEFT JOIN quizzes q ON q.id=s.quiz_id AND q.owner_id=s.owner_id LEFT JOIN quiz_answer_knowledge k ON k.quiz_id=q.id AND k.actor_id=s.owner_id WHERE s.owner_id=",
    );
    query
        .push_bind_text(caller.user_id.clone())
        .push(" AND s.id IN (");
    for (n, item) in items.iter().enumerate() {
        if n > 0 {
            query.push(",");
        }
        query.push_bind_text(item.id.clone());
    }
    query.push(")");
    for row in query.query().fetch_all(&store.db).await? {
        if let Some(item) = items
            .iter_mut()
            .find(|i| i.id == row.get::<String, _>("id"))
        {
            let state: Option<String> = row.get("lifecycle_status");
            let version: Option<String> = row.get("active_version_id");
            let jobs: i64 = row.get("active_jobs");
            let count: i64 = row.get("question_count");
            let visibility: Option<String> = row.get("visibility");
            let state = state.unwrap_or_else(|| "draft".into());
            let version = version.filter(|v| !v.is_empty());
            item.lifecycle = StudyQuizLifecycle {
                can_edit: state == "draft",
                can_finalize: state == "draft" && version.is_some() && count > 0 && jobs == 0,
                can_adopt_draft: state == "legacy_unclassified" && jobs == 0,
                can_publish: state != "legacy_unclassified"
                    && version.is_some()
                    && count > 0
                    && jobs == 0
                    && visibility.as_deref() == Some("private"),
                answer_knowledge_known: !row.get::<String, _>("known_actor").is_empty(),
                quiz_lifecycle: state,
                quiz_version_id: version,
            };
        }
    }
    Ok(())
}

/// Serialize admission with owner finalization; callers already authorized the study.
pub(crate) async fn lock_editable_study(
    store: &Store,
    tx: &mut Transaction<'_, Any>,
    study_id: &str,
    caller: &CallerIdentity,
) -> Result<Option<String>> {
    let sql = if store.postgres() {
        "SELECT owner_id,quiz_id,status,expires_at FROM studies WHERE id=$1 FOR UPDATE"
    } else {
        "SELECT owner_id,quiz_id,status,expires_at FROM studies WHERE id=$1"
    };
    let row = sqlx::query(sql)
        .bind(study_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(Error::missing)?;
    require_owner(caller, &row.get::<String, _>("owner_id"))?;
    if row.get::<String, _>("status") == "expired"
        || (row.get::<String, _>("status") == "draft"
            && row
                .get::<Option<i64>, _>("expires_at")
                .is_some_and(|t| t < now()))
    {
        return Err(Error(
            StatusCode::GONE,
            "study_expired: Study draft expired".into(),
        ));
    }
    let quiz: String = row.get("quiz_id");
    if quiz.is_empty() {
        Ok(None)
    } else {
        require_draft(store, tx, &quiz).await?;
        Ok(Some(quiz))
    }
}

fn required_nullable_version<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

/// Transfer only proven exact-version advance knowledge; never compare text,
/// question families, ordinary submitted feedback, or another actor's ledger.
pub(crate) async fn observe_exact_versions(
    tx: &mut Transaction<'_, Any>,
    actor: &str,
    quiz: &str,
) -> Result<()> {
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM quizzes quiz JOIN quiz_version_questions item ON item.quiz_version_id=quiz.active_version_id JOIN question_answer_knowledge known ON known.question_version_id=item.question_version_id AND known.actor_id=$2 WHERE quiz.id=$1").bind(quiz).bind(actor).fetch_one(&mut **tx).await?;
    if count > 0 {
        record_knowledge(tx, actor, quiz, "exact_version_exposure", None).await?;
    }
    Ok(())
}

/// Cross-quiz disclosure and grading synchronize on the same immutable versions.
/// All callers acquire their quiz first, then these IDs in ascending order.
pub(crate) async fn lock_versions(
    store: &Store,
    tx: &mut Transaction<'_, Any>,
    versions: &[String],
) -> Result<()> {
    if versions.is_empty() {
        return Ok(());
    }
    let mut query = crate::dal::AnyQuery::new("SELECT id FROM question_versions WHERE id IN (");
    for (index, version) in versions.iter().enumerate() {
        if index > 0 {
            query.push(",");
        }
        query.push_bind_text(version.clone());
    }
    query.push(") ORDER BY id");
    if store.postgres() {
        query.push(" FOR UPDATE");
    }
    query.query().fetch_all(&mut **tx).await?;
    Ok(())
}
pub(crate) async fn lock_membership_versions(
    store: &Store,
    tx: &mut Transaction<'_, Any>,
    quiz_version: &str,
) -> Result<()> {
    let versions:Vec<String>=sqlx::query_scalar("SELECT question_version_id FROM quiz_version_questions WHERE quiz_version_id=$1 ORDER BY question_version_id").bind(quiz_version).fetch_all(&mut **tx).await?;
    lock_versions(store, tx, &versions).await
}
pub(crate) async fn observe_attempt_versions(
    tx: &mut Transaction<'_, Any>,
    actor: &str,
    quiz: &str,
    version: &str,
) -> Result<()> {
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM quiz_version_questions item JOIN question_answer_knowledge known ON known.question_version_id=item.question_version_id AND known.actor_id=$2 WHERE item.quiz_version_id=$1").bind(version).bind(actor).fetch_one(&mut **tx).await?;
    if count > 0 {
        record_knowledge(tx, actor, quiz, "exact_version_exposure", None).await?;
    }
    Ok(())
}
