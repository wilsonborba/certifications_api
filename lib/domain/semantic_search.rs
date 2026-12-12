//! Derived public retrieval index. Canonical questions and lifecycle remain in
//! their existing stores. Pure embedding requests never replay generation jobs.
use crate::{
    core::{Result, now},
    dal::{AnyQuery, Store, new_id},
    domain::catalog::CatalogQuestionQuery,
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{collections::HashMap, time::Duration};

const MAX_SOURCE_BYTES: usize = 65536;
const MAX_SEMANTIC_RESULTS: usize = 500;
// Conservative floor calibrated against approved public dummy paraphrases.
const MIN_SIMILARITY: f64 = 0.68;

// Recheck current public membership and provenance at dispatch, completion and
// query time, including the authoritative Active lifecycle.
const PUBLIC_MEMBERSHIP: &str = "EXISTS (
  SELECT 1 FROM public_question_search published JOIN quizzes q ON q.id=published.quiz_id
  JOIN quiz_version_questions m ON m.quiz_version_id=q.active_version_id
                              AND m.question_version_id=published.question_version_id
  WHERE published.question_version_id=e.question_version_id AND published.semantic_hash=e.source_hash
    AND q.visibility='public' AND q.lifecycle_status='active' AND q.active_version_id<>''
    AND (m.source_scope<>'reused_public_question_version'
      OR (m.origin_quiz_id IS NOT NULL AND m.origin_quiz_version_id IS NOT NULL
        AND EXISTS (SELECT 1 FROM quiz_versions ov
          JOIN quiz_version_questions om ON om.quiz_version_id=ov.id
          WHERE ov.id=m.origin_quiz_version_id AND ov.quiz_id=m.origin_quiz_id
            AND om.question_version_id=m.question_version_id))))";

pub fn public_source(title: &str, body: &str) -> (String, String, String) {
    if body.trim().is_empty() || title.len().saturating_add(body.len()) > MAX_SOURCE_BYTES {
        return (String::new(), String::new(), String::new());
    }
    let canonical = serde_json::to_vec(&(title, body)).expect("string source encoding");
    (
        title.to_owned(),
        body.to_owned(),
        format!("{:x}", Sha256::digest(canonical)),
    )
}

fn current_source_sql() -> String {
    let eligible = PUBLIC_MEMBERSHIP
        .replace("e.question_version_id", "p.question_version_id")
        .replace("e.source_hash", "p.semantic_hash");
    format!("SELECT DISTINCT p.question_version_id,p.semantic_title,p.semantic_body,p.semantic_hash
       FROM public_question_search p WHERE p.semantic_hash<>'' AND p.semantic_body<>'' AND {eligible}")
}

/// Claims are atomic across API processes. A withdrawn/replaced source cannot
/// be resurrected by a delayed provider response.
pub async fn index_one(store: &Store) -> Result<bool> {
    let Some(profile) = store.embeddings.profile() else {
        return Ok(false);
    };
    let profile = profile.to_owned();
    let timestamp = now();
    let query = format!(
        "{} AND NOT EXISTS (
      SELECT 1 FROM public_question_embeddings e WHERE e.question_version_id=p.question_version_id
        AND e.model_version=$1 AND e.source_hash=p.semantic_hash
        AND (e.status='ready' OR e.lease_until>$2 OR e.retry_at>$2))
      ORDER BY p.question_version_id LIMIT 1",
        current_source_sql()
    );
    let Some(row) = sqlx::query(&query)
        .bind(&profile)
        .bind(timestamp)
        .fetch_optional(&store.db)
        .await?
    else {
        return Ok(false);
    };
    let id: String = row.get("question_version_id");
    let hash: String = row.get("semantic_hash");
    let title: String = row.get("semantic_title");
    let body: String = row.get("semantic_body");
    let claim = new_id();
    let claimed = sqlx::query("INSERT INTO public_question_embeddings
      (question_version_id,model_version,source_hash,status,claim_id,lease_until,updated_at)
      VALUES($1,$2,$3,'processing',$4,$5,$6)
      ON CONFLICT(question_version_id,model_version) DO UPDATE SET
        source_hash=excluded.source_hash,embedding=NULL,status='processing',claim_id=excluded.claim_id,
        lease_until=excluded.lease_until,retry_at=0,updated_at=excluded.updated_at
      WHERE public_question_embeddings.source_hash<>excluded.source_hash
         OR (public_question_embeddings.status<>'ready'
             AND public_question_embeddings.lease_until<=$6 AND public_question_embeddings.retry_at<=$6)")
      .bind(&id).bind(&profile).bind(&hash).bind(&claim).bind(timestamp+60).bind(timestamp)
      .execute(&store.db).await?;
    if claimed.rows_affected() == 0 {
        return Ok(false);
    }
    // A concurrent withdrawal can happen between selection and claim insertion.
    let gate = format!("SELECT COUNT(*) FROM public_question_embeddings e
        WHERE e.question_version_id=$1 AND e.model_version=$2 AND e.claim_id=$3 AND {PUBLIC_MEMBERSHIP}");
    let eligible: i64 = sqlx::query_scalar(&gate)
        .bind(&id)
        .bind(&profile)
        .bind(&claim)
        .fetch_one(&store.db)
        .await?;
    if eligible == 0 {
        sqlx::query("DELETE FROM public_question_embeddings WHERE question_version_id=$1 AND model_version=$2 AND claim_id=$3")
        .bind(&id).bind(&profile).bind(&claim).execute(&store.db).await?;
        return Ok(true);
    }
    let vector = store.embeddings.document(&title, &body).await;
    if let Some(vector) = vector.filter(|vector| valid_vector(vector)) {
        let encoded = serde_json::to_string(&vector).expect("finite vector encoding");
        let value = if store.postgres() {
            "CAST($1 AS vector)"
        } else {
            "$1"
        };
        let finish = format!(
            "UPDATE public_question_embeddings AS e SET embedding={value},status='ready',
        claim_id='',lease_until=0,retry_at=0,updated_at=$2
        WHERE e.question_version_id=$3 AND e.model_version=$4 AND e.claim_id=$5
          AND e.source_hash=$6 AND {PUBLIC_MEMBERSHIP}"
        );
        sqlx::query(&finish)
            .bind(encoded)
            .bind(now())
            .bind(&id)
            .bind(&profile)
            .bind(&claim)
            .bind(&hash)
            .execute(&store.db)
            .await?;
    } else {
        sqlx::query("UPDATE public_question_embeddings SET status='failed',claim_id='',lease_until=0,retry_at=$1,updated_at=$2
        WHERE question_version_id=$3 AND model_version=$4 AND claim_id=$5 AND source_hash=$6")
        .bind(now()+60).bind(now()).bind(&id).bind(&profile).bind(&claim).bind(&hash)
        .execute(&store.db).await?;
    }
    Ok(true)
}

pub async fn run_worker(store: Store) {
    if store.embeddings.profile().is_none() {
        return;
    }
    loop {
        let progressed = index_one(&store).await.unwrap_or(false);
        tokio::time::sleep(if progressed {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(3)
        })
        .await;
    }
}

fn valid_vector(vector: &[f64]) -> bool {
    let norm = vector.iter().map(|value| value * value).sum::<f64>();
    vector.len() == crate::dal::embeddings::DIMENSIONS
        && vector.iter().all(|value| value.is_finite())
        && norm.is_finite()
        && (norm - 1.0).abs() <= 0.001
}

/// Semantic candidates augment, rather than replace, exact public search.
/// Provider/index failure always leaves the original lexical query usable.
pub async fn ranked_versions(store: &Store, input: &CatalogQuestionQuery) -> Vec<String> {
    let Some(query) = input
        .q
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Vec::new();
    };
    let Some(profile) = store.embeddings.profile().map(str::to_owned) else {
        return Vec::new();
    };
    let Some(vector) = store
        .embeddings
        .query(query)
        .await
        .filter(|vector| valid_vector(vector))
    else {
        return Vec::new();
    };
    ranked_inner(store, input, &profile, &vector)
        .await
        .unwrap_or_default()
}

async fn ranked_inner(
    store: &Store,
    input: &CatalogQuestionQuery,
    profile: &str,
    vector: &[f64],
) -> Result<Vec<String>> {
    let mut sql = AnyQuery::new(if store.postgres() {
        "SELECT e.question_version_id,(e.embedding <=> CAST("
    } else {
        "SELECT e.question_version_id,e.embedding FROM public_question_embeddings e
      JOIN question_versions v ON v.id=e.question_version_id
      JOIN questions question ON question.id=v.question_id WHERE e.model_version="
    });
    let encoded = serde_json::to_string(vector).expect("finite query encoding");
    if store.postgres() {
        sql.push_bind_text(encoded.clone());
        sql.push(
            " AS vector)) AS distance FROM public_question_embeddings e
        JOIN question_versions v ON v.id=e.question_version_id
        JOIN questions question ON question.id=v.question_id WHERE e.model_version=",
        );
    }
    sql.push_bind_text(profile);
    sql.push(" AND e.status='ready' AND e.embedding IS NOT NULL AND ");
    sql.push(PUBLIC_MEMBERSHIP);
    if let Some(language) = input.language.as_deref() {
        sql.push(" AND v.language=");
        sql.push_bind_text(language);
    }
    if let Some(origin) = input.origin.as_deref() {
        sql.push(" AND question.origin=");
        sql.push_bind_text(origin);
    }
    if store.postgres() {
        sql.push(" ORDER BY e.embedding <=> CAST(");
        sql.push_bind_text(encoded);
        sql.push(" AS vector) LIMIT ");
        sql.push_bind_i64(MAX_SEMANTIC_RESULTS as i64);
    } else {
        // SQLite is an isolated test adapter; production uses indexed pgvector.
        sql.push(" ORDER BY e.question_version_id LIMIT 10000");
    }
    let rows = if store.postgres() {
        let mut transaction = store.db.begin().await?;
        sqlx::query("SET LOCAL statement_timeout='2000ms'")
            .execute(&mut *transaction)
            .await?;
        sqlx::query("SET LOCAL hnsw.ef_search=1000")
            .execute(&mut *transaction)
            .await?;
        let rows = sql.query().fetch_all(&mut *transaction).await?;
        transaction.commit().await?;
        rows
    } else {
        sql.query().fetch_all(&store.db).await?
    };
    let mut scores = HashMap::<String, f64>::new();
    for row in rows {
        let id: String = row.get("question_version_id");
        let similarity = if store.postgres() {
            1.0 - row.get::<f64, _>("distance")
        } else {
            let value: String = row.get("embedding");
            let Ok(stored) = serde_json::from_str::<Vec<f64>>(&value) else {
                continue;
            };
            if !valid_vector(&stored) {
                continue;
            }
            stored.iter().zip(vector).map(|(a, b)| a * b).sum()
        };
        if similarity.is_finite() && similarity >= MIN_SIMILARITY {
            scores.insert(id, similarity);
        }
    }
    let mut sorted = scores.into_iter().collect::<Vec<_>>();
    sorted.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(sorted
        .into_iter()
        .take(MAX_SEMANTIC_RESULTS)
        .map(|(id, _)| id)
        .collect())
}
