//! Import exact owner-readable snapshots through Annotations, then own the copy.
use crate::{
    core::{Error, Result},
    dal::{Store, fsm::sha256_hex},
    domain::{
        auth::CallerIdentity,
        quotas::QuotaCache,
        studies::{self, CreateStudyInput, PreparedStudyInput, StudyDetail},
    },
};
use serde_json::Value;

fn spans(value: Option<&Value>, out: &mut String) {
    for span in value.and_then(Value::as_array).into_iter().flatten() {
        if let Some(text) = span.get("text").and_then(Value::as_str) {
            out.push_str(text);
        }
    }
    out.push('\n');
}
fn original(items: &[Value], out: &mut String) {
    for item in items {
        match item.get("kind").and_then(Value::as_str) {
            Some("text") => {
                let mut line = String::new();
                for span in item
                    .get("spans")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(text) = span.get("text").and_then(Value::as_str) {
                        line.push_str(text);
                    }
                }
                if !line.trim().is_empty() {
                    out.push_str(&line);
                    out.push('\n');
                }
            }
            Some("group") => {
                if let Some(items) = item.get("items").and_then(Value::as_array) {
                    original(items, out);
                }
            }
            _ => {}
        }
    }
}
fn note_text(document: &Value, representation: &str) -> Vec<u8> {
    let mut out = String::new();
    if representation == "original" {
        if let Some(items) = document.get("items").and_then(Value::as_array) {
            original(items, &mut out);
        }
    } else {
        for block in document
            .get("blocks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match block.get("kind").and_then(Value::as_str) {
                Some("heading" | "paragraph") => spans(block.get("spans"), &mut out),
                Some("list") => {
                    for item in block
                        .get("items")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        spans(item.get("spans"), &mut out);
                    }
                }
                Some("table") => {
                    for row in block
                        .get("rows")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        for cell in row
                            .get("cells")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            spans(cell.get("spans"), &mut out);
                        }
                    }
                }
                Some("figure") => spans(block.get("caption"), &mut out),
                _ => {}
            }
        }
    }
    out.strip_prefix('\u{feff}')
        .unwrap_or(&out)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\0', "")
        .into_bytes()
}
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

pub async fn import_prepared(
    store: &Store,
    caller: &CallerIdentity,
    input: PreparedStudyInput,
    quotas: &QuotaCache,
) -> Result<StudyDetail> {
    let client = store.annotations.as_ref().ok_or_else(Error::unavailable)?;
    let cfg = quotas.get();
    let max = cfg.max_file_bytes as usize;
    let declared_total = input
        .sources
        .iter()
        .try_fold(0i64, |sum, source| {
            if source.size_bytes < 0 {
                None
            } else {
                sum.checked_add(source.size_bytes)
            }
        })
        .filter(|total| *total >= 0 && *total <= cfg.max_study_bytes)
        .ok_or_else(|| Error::unprocessable("quota_exceeded: Prepared study exceeds byte limit"))?;
    let _ = declared_total;
    let mut snapshots = Vec::new();
    for source in &input.sources {
        let selection = studies::canonicalize_selection(
            &source.selection_kind,
            &source.selection_spec,
            Some(&source.mime_type),
            None,
            None,
        )?;
        if source.external_ref.len() > 255
            || source.sha256.len() != 64
            || !source.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            || source.size_bytes < 0
            || source.size_bytes > cfg.max_file_bytes
        {
            return Err(Error::unprocessable(
                "invalid_source: Invalid source provenance or size",
            ));
        }
        let parts: Vec<_> = source.external_ref.split(':').collect();
        let bytes = match parts.as_slice() {
            ["annotations", "file", id] if identifier(id) => {
                let raw = client
                    .get(&caller.user_id, "files", id, false, 64 * 1024)
                    .await?;
                let metadata: Value =
                    serde_json::from_slice(&raw).map_err(|_| Error::unavailable())?;
                if metadata.get("checksum").and_then(Value::as_str) != Some(source.sha256.as_str())
                    || metadata.get("size").and_then(Value::as_i64) != Some(source.size_bytes)
                    || metadata.get("content_type").and_then(Value::as_str)
                        != Some(source.mime_type.as_str())
                    || metadata.get("status").and_then(Value::as_str) != Some("ready")
                {
                    return Err(Error::conflict("source_changed: Annotations file changed"));
                }
                client.get(&caller.user_id, "files", id, true, max).await?
            }
            ["annotations", "note", id, representation, revision]
                if identifier(id)
                    && identifier(revision)
                    && matches!(*representation, "original" | "typed")
                    && source.mime_type == "text/plain" =>
            {
                let raw = client.get(&caller.user_id, "notes", id, false, max).await?;
                let note: Value = serde_json::from_slice(&raw).map_err(|_| Error::unavailable())?;
                let entry = note
                    .get("representations")
                    .and_then(Value::as_array)
                    .and_then(|entries| {
                        entries.iter().find(|entry| {
                            entry.get("representation").and_then(Value::as_str)
                                == Some(*representation)
                                && entry.get("revision_id").and_then(Value::as_str)
                                    == Some(*revision)
                        })
                    })
                    .ok_or_else(|| {
                        Error::conflict(
                            "source_changed: Requested note revision is no longer current",
                        )
                    })?;
                note_text(&entry["document"], representation)
            }
            _ => {
                return Err(Error::unprocessable(
                    "invalid_source: Annotations provenance is required",
                ));
            }
        };
        if bytes.len() != source.size_bytes as usize
            || sha256_hex(&bytes) != source.sha256.to_ascii_lowercase()
        {
            return Err(Error::conflict(
                "source_changed: Source bytes do not match the prepared snapshot",
            ));
        }
        snapshots.push((bytes, selection));
    }
    let study = studies::create_study(
        store,
        caller,
        CreateStudyInput {
            title: input.title,
            description: input.description,
        },
    )
    .await?;
    let result=async {
        sqlx::query("UPDATE studies SET source_origin='annotations' WHERE id=$1").bind(&study.id).execute(&store.db).await?;
        if let Some(config)=input.config {
            sqlx::query("INSERT INTO study_configs(study_id,language,count,created_at,updated_at) VALUES($1,$2,$3,$4,$4)").bind(&study.id).bind(config.language).bind(config.count).bind(crate::core::now()).execute(&store.db).await?;
        }
        for (source,(bytes,selection)) in input.sources.into_iter().zip(snapshots) {
            let copied=studies::add_source_upload(store,caller,&study.id,&source.filename,&source.mime_type,&bytes,quotas).await?;
            sqlx::query("UPDATE sources SET selection_kind=$1,selection_spec=$2,external_ref=$3 WHERE id=$4")
                .bind(source.selection_kind).bind(selection).bind(source.external_ref).bind(copied.id).execute(&store.db).await?;
        }
        studies::get_study(store,caller,&study.id,quotas).await
    }.await;
    if result.is_err() {
        studies::delete_study(store, caller, &study.id).await?;
    }
    result
}
