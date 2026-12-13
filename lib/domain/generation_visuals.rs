//! Finite source-grounded visuals offered to the existing question-generation turn.
//! Values and presentation metadata are supplied by the authorized source adapter,
//! never by the model. The model can select a stable reference, not invent a chart.
mod raster;
mod spec;

pub use spec::{
    ALLOWED_VISUAL_TYPES, MAX_VISUAL_SPEC_BYTES, parse_formatted_number,
    parse_formatted_number_with_percent, sanitize_citation_ref,
    synthesize_visual_spec_for_question, synthesize_visual_spec_from_grounded_source,
    synthesize_visual_spec_from_grounded_source_with_text, validate_and_normalize_visual_spec,
    visual_specs_equivalent,
};
pub(crate) use spec::{
    copy_visual_spec_in_tx, parse_stored_visual_spec, persist_visual_spec_in_tx,
};

use crate::{
    core::{Error, Result},
    dal::fsm::sha256_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_VISUAL_SOURCE_BYTES: usize = 256 * 1024;
pub const MAX_VISIBLE_ROWS: usize = 12;
pub const MAX_VISIBLE_FIELDS: usize = 5;
pub const MAX_CANDIDATES_PER_SOURCE: usize = 2;
pub const MAX_VISUAL_PROMPT_BYTES: usize = 8 * 1024;
pub const MAX_VISUAL_CANDIDATES: usize = 8;
pub const MAX_GENERATED_VISUAL_BYTES: usize = 4 * 1024 * 1024;
pub const VISUAL_WIDTH: u32 = 1024;
pub const VISUAL_HEIGHT: u32 = 640;

pub use crate::dal::reports::{ReportSourceField as SourceField, ReportVisualContext};

/// Server-created after ownership/selection/snapshot checks. Never an HTTP DTO.
#[derive(Clone, Debug)]
pub struct GroundedSource {
    pub source_id: String,
    pub snapshot_sha256: String,
    pub is_restricted: bool,
    pub report_external_ref: Option<String>,
    pub fields: Vec<SourceField>,
    pub rows: Vec<Value>,
    pub context: Value,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VisualKind {
    Bar,
    Table,
    Relations,
}

/// Uses Reports' familiar fields/rows/mapping/config representation. It is fed
/// privately to Cortex; the learner receives only the persisted PNG reference.
#[derive(Clone, Debug, Serialize)]
pub struct VisualCandidate {
    pub visual_ref: String,
    pub source_id: String,
    pub source_sha256: String,
    pub visual: VisualKind,
    pub renderer_template: String,
    pub renderer_version: u32,
    pub fields: Vec<SourceField>,
    pub rows: Vec<Value>,
    pub mapping: BTreeMap<String, Vec<String>>,
    pub config: Value,
}
#[derive(Clone, Debug)]
pub struct PreparedVisual {
    pub candidate: VisualCandidate,
    pub png: Vec<u8>,
    pub payload_sha256: String,
    pub is_restricted: bool,
    pub report_external_ref: Option<String>,
}

impl GroundedSource {
    pub fn from_report(
        source_id: &str,
        source_hash: &str,
        rows: &[Value],
        context: &ReportVisualContext,
        is_restricted: bool,
        external_ref: &str,
    ) -> Result<Self> {
        let context_value = serde_json::to_value(context).map_err(|_| Error::unavailable())?;
        let result = Self {
            source_id: source_id.into(),
            snapshot_sha256: source_hash.into(),
            is_restricted,
            report_external_ref: Some(external_ref.into()),
            fields: context.fields.clone(),
            rows: rows.to_vec(),
            context: context_value,
        };
        result.validate()?;
        Ok(result)
    }
    /// Strict bounded CSV/Markdown-table support. Plain prose and ambiguous or
    /// unsupported tables deliberately produce no visual, never guessed facts.
    pub fn from_table_text(source_id: &str, bytes: &[u8]) -> Option<Self> {
        Self::all_from_table_text(source_id, bytes)
            .into_iter()
            .next()
    }

    /// Extracts all valid bounded tables from a Markdown document (up to 4) or
    /// a single strict CSV table. Invalid or oversized tables are skipped cleanly.
    pub fn all_from_table_text(source_id: &str, bytes: &[u8]) -> Vec<Self> {
        if bytes.len() > MAX_VISUAL_SOURCE_BYTES {
            return Vec::new();
        }
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Vec::new();
        };
        let md_tables = extract_all_markdown_tables(text);
        if !md_tables.is_empty() {
            return md_tables
                .into_iter()
                .filter_map(|(title, parsed)| {
                    Self::build_from_parsed_table(source_id, bytes, true, title, &parsed)
                })
                .take(4)
                .collect();
        }
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        if !(3..=MAX_VISIBLE_ROWS + 1).contains(&lines.len()) {
            return Vec::new();
        }
        let Some(csv) = lines
            .iter()
            .map(|line| parse_csv_line(line))
            .collect::<Option<Vec<_>>>()
        else {
            return Vec::new();
        };
        Self::build_from_parsed_table(source_id, bytes, false, None, &csv)
            .into_iter()
            .collect()
    }

    fn build_from_parsed_table(
        source_id: &str,
        bytes: &[u8],
        markdown: bool,
        title: Option<String>,
        parsed: &[Vec<String>],
    ) -> Option<Self> {
        let headers = parsed.first()?;
        if !(2..=MAX_VISIBLE_FIELDS).contains(&headers.len())
            || headers.iter().any(|s| !bounded_text(s, 80))
        {
            return None;
        }
        if headers.iter().collect::<BTreeSet<_>>().len() != headers.len() {
            return None;
        }
        let cells = &parsed[1..];
        if cells.is_empty()
            || cells.len() > MAX_VISIBLE_ROWS
            || cells
                .iter()
                .any(|row| row.len() != headers.len() || row.iter().any(|v| !bounded_text(v, 80)))
        {
            return None;
        }
        let mut fields = Vec::new();
        for (index, name) in headers.iter().enumerate() {
            let parsed_nums: Option<Vec<(f64, bool)>> = cells
                .iter()
                .map(|row| spec::parse_formatted_number_with_percent(&row[index]))
                .collect();
            let numeric = parsed_nums.is_some();
            let all_percent = parsed_nums
                .as_ref()
                .is_some_and(|vals| vals.iter().all(|(_, pct)| *pct));
            let role = match name.as_str() {
                "source" => "edge_source",
                "target" => "edge_target",
                "relation" => "label",
                _ if numeric => "measure",
                _ => "dimension",
            };
            fields.push(SourceField {
                name: name.clone(),
                label: name.clone(),
                field_type: if numeric { "float" } else { "string" }.into(),
                role: role.into(),
                unit: if all_percent { Some("%".into()) } else { None },
                decimals: None,
                missing_means: "no_data".into(),
                denominator_field: None,
                denominator_text: None,
            });
        }
        let rows = cells
            .iter()
            .map(|row| {
                Value::Object(
                    headers
                        .iter()
                        .enumerate()
                        .map(|(i, name)| {
                            let value = if fields[i].field_type == "float" {
                                json!(number(&row[i])?)
                            } else {
                                json!(row[i])
                            };
                            Some((name.clone(), value))
                        })
                        .collect::<Option<serde_json::Map<_, _>>>()
                        .unwrap_or_default(),
                )
            })
            .collect();
        let mut context = json!({
            "kind": if markdown { "markdown_table" } else { "csv" },
            "aggregation": "none",
            "selection": "complete_table",
        });
        if let Some(clean_title) = title.filter(|t| bounded_text(t, 120)) {
            context["title"] = json!(clean_title);
        }
        let result = Self {
            source_id: source_id.into(),
            snapshot_sha256: sha256_hex(bytes),
            is_restricted: false,
            report_external_ref: None,
            fields,
            rows,
            context,
        };
        result.validate().ok()?;
        Some(result)
    }
    fn validate(&self) -> Result<()> {
        if self.source_id.trim().is_empty()
            || self.snapshot_sha256.len() != 64
            || !self.snapshot_sha256.bytes().all(|v| v.is_ascii_hexdigit())
            || self.rows.is_empty()
            || self.rows.len() > MAX_VISIBLE_ROWS
            || self.fields.len() < 2
            || self.fields.len() > MAX_VISIBLE_FIELDS
        {
            return Err(Error::unprocessable(
                "visual_source_insufficient: Source has no bounded useful visible table",
            ));
        }
        let mut names = BTreeSet::new();
        for field in &self.fields {
            if !names.insert(&field.name)
                || !bounded_text(&field.name, 80)
                || !bounded_text(&field.label, 100)
                || answer_bearing(&field.name)
                || answer_bearing(&field.label)
                || field.unit.as_ref().is_some_and(|u| !bounded_text(u, 32))
                || field
                    .denominator_text
                    .as_ref()
                    .is_some_and(|t| !bounded_text(t, 100))
            {
                return Err(Error::unprocessable(
                    "invalid_visual_fields: Labels or units are unavailable or exceed visual bounds",
                ));
            }
        }
        for row in &self.rows {
            let object = row.as_object().ok_or_else(|| {
                Error::unprocessable("invalid_visual_rows: Expected source objects")
            })?;
            for field in &self.fields {
                let value = object.get(&field.name).ok_or_else(|| {
                    Error::unprocessable(
                        "missing_visual_value: Do not invent missing source values",
                    )
                })?;
                if !matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
                    || value.as_str().is_some_and(|s| !bounded_text(s, 100))
                {
                    return Err(Error::unprocessable(
                        "invalid_visual_value: Only complete finite source scalars can be drawn",
                    ));
                }
            }
        }
        let size = serde_json::to_vec(
            &json!({"fields":self.fields,"rows":self.rows,"context":self.context}),
        )
        .map_err(|_| Error::unavailable())?
        .len();
        if size > MAX_VISUAL_SOURCE_BYTES {
            return Err(Error::unprocessable(
                "visual_source_too_large: Visible source context exceeds bound",
            ));
        }
        Ok(())
    }
}

pub fn prepare(source: &GroundedSource) -> Vec<PreparedVisual> {
    if source.validate().is_err() {
        return Vec::new();
    }
    let mut kinds = Vec::new();
    if relation_columns(source).is_some() {
        kinds.push(VisualKind::Relations);
    } else if bar_columns(source).is_some() {
        kinds.push(VisualKind::Bar);
    }
    kinds.push(VisualKind::Table);
    kinds.into_iter().take(MAX_CANDIDATES_PER_SOURCE).filter_map(|kind|{
        let mapping=match kind {
            VisualKind::Bar=>{let (category,value)=bar_columns(source)?;BTreeMap::from([("category".into(),vec![category.name.clone()]),("value".into(),vec![value.name.clone()])])},
            VisualKind::Relations=>{let (from,to,label)=relation_columns(source)?;let mut m=BTreeMap::from([("edge_source".into(),vec![from.name.clone()]),("edge_target".into(),vec![to.name.clone()])]);if let Some(label)=label{m.insert("label".into(),vec![label.name.clone()]);}m},
            VisualKind::Table=>BTreeMap::from([("columns".into(),source.fields.iter().map(|f|f.name.clone()).collect())]),
        };
        let template=match kind{VisualKind::Bar=>"certifications-source-bar",VisualKind::Table=>"certifications-source-table",VisualKind::Relations=>"certifications-source-relations"};
        let identity=json!({"source_id":source.source_id,"source_sha256":source.snapshot_sha256,"visual":kind,"renderer_template":template,"renderer_version":1,"fields":source.fields,"rows":source.rows,"mapping":mapping,"context":source.context,"is_restricted":source.is_restricted,"report_external_ref":source.report_external_ref});
        let digest=sha256_hex(&serde_json::to_vec(&identity).ok()?);
        let candidate=VisualCandidate{visual_ref:format!("cert-visual-v1:{digest}"),source_id:source.source_id.clone(),source_sha256:source.snapshot_sha256.clone(),visual:kind,renderer_template:template.into(),renderer_version:1,fields:source.fields.clone(),rows:source.rows.iter().map(|row|Value::Object(source.fields.iter().map(|field|(field.name.clone(),row[&field.name].clone())).collect())).collect(),mapping,config:json!({})};
        let png=raster::render(&candidate).ok()?;
        if png.len()>MAX_GENERATED_VISUAL_BYTES{return None;}
        Some(PreparedVisual{payload_sha256:sha256_hex(&png),candidate,png,is_restricted:source.is_restricted,report_external_ref:source.report_external_ref.clone()})
    }).collect()
}

/// A finite optional context budget, not a new source upload/storage quota.
/// Only retained candidates are offered or accepted by reference validation.
pub fn prepare_bounded(sources: &[GroundedSource]) -> Vec<PreparedVisual> {
    let mut offered = Vec::new();
    let mut size = 2usize;
    for source in sources {
        for visual in prepare(source) {
            let Ok(encoded) = serde_json::to_vec(&visual.candidate) else {
                continue;
            };
            if size.saturating_add(encoded.len() + 1) > MAX_VISUAL_PROMPT_BYTES {
                continue;
            }
            size += encoded.len() + 1;
            offered.push(visual);
            if offered.len() == MAX_VISUAL_CANDIDATES {
                return offered;
            }
        }
    }
    offered
}

/// The only accepted model contribution is an exact offered ID for the same
/// cited source. Arbitrary chart specs, URLs, values and answer styling never enter.
pub fn select<'a>(
    source_id: &str,
    references: &[String],
    offered: &'a [PreparedVisual],
) -> Result<Vec<&'a PreparedVisual>> {
    if references.len() > 1 {
        return Err(Error::unprocessable(
            "invalid_visual_reference: At most one offered visual per generated question",
        ));
    }
    let mut selected = Vec::new();
    for reference in references {
        let visual=offered.iter().find(|v|v.candidate.visual_ref==*reference && v.candidate.source_id==source_id).ok_or_else(||Error::unprocessable("invalid_visual_reference: Model selected an unavailable or unrelated source visual"))?;
        selected.push(visual);
    }
    Ok(selected)
}

fn bounded_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= limit
        && !text.chars().any(|c| c.is_control())
}
fn number(text: &str) -> Option<f64> {
    spec::parse_formatted_number(text)
}
fn strip_markdown_emphasis(cell: &str) -> String {
    let mut s = cell.trim();
    loop {
        if let Some(inner) = s.strip_prefix("**").and_then(|v| v.strip_suffix("**"))
            && !inner.trim().is_empty()
        {
            s = inner.trim();
            continue;
        }
        if let Some(inner) = s.strip_prefix("__").and_then(|v| v.strip_suffix("__"))
            && !inner.trim().is_empty()
        {
            s = inner.trim();
            continue;
        }
        if let Some(inner) = s.strip_prefix('`').and_then(|v| v.strip_suffix('`'))
            && !inner.trim().is_empty()
        {
            s = inner.trim();
            continue;
        }
        break;
    }
    s.to_string()
}
fn split_markdown_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') || (!trimmed.starts_with('|') && !trimmed.ends_with('|')) {
        return None;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cells: Vec<String> = inner.split('|').map(strip_markdown_emphasis).collect();
    (cells.len() >= 2).then_some(cells)
}
fn is_markdown_separator(line: &str, expected_cols: usize) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || !trimmed.contains('-')
        || !trimmed
            .chars()
            .all(|c| c.is_whitespace() || matches!(c, '|' | '-' | ':'))
    {
        return false;
    }
    let Some(cells) = split_markdown_row(trimmed) else {
        return false;
    };
    cells.len() == expected_cols
        && cells
            .iter()
            .all(|cell| !cell.is_empty() && cell.contains('-') && cell.chars().all(|c| matches!(c, '-' | ':')))
}
fn extract_all_markdown_tables(text: &str) -> Vec<(Option<String>, Vec<Vec<String>>)> {
    let raw_lines: Vec<&str> = text.lines().collect();
    let mut tables = Vec::new();
    let mut last_heading: Option<String> = None;
    let mut i = 0;
    while i < raw_lines.len() {
        let trimmed = raw_lines[i].trim();
        if trimmed.starts_with('#') {
            let heading = strip_markdown_emphasis(trimmed.trim_start_matches('#'));
            if !heading.is_empty() {
                last_heading = Some(heading);
            }
            i += 1;
            continue;
        }
        if i + 2 < raw_lines.len()
            && let Some(headers) = split_markdown_row(raw_lines[i])
            && is_markdown_separator(raw_lines[i + 1], headers.len())
        {
            let mut rows = vec![headers];
            let mut j = i + 2;
            while j < raw_lines.len() {
                if raw_lines[j].trim().is_empty() {
                    break;
                }
                let Some(cells) = split_markdown_row(raw_lines[j]) else {
                    break;
                };
                rows.push(cells);
                j += 1;
            }
            if rows.len() >= 2 {
                tables.push((last_heading.clone(), rows));
            }
            i = j;
            continue;
        }
        i += 1;
    }
    tables
}
fn scalar_text(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string())
}
fn parse_csv_line(line: &str) -> Option<Vec<String>> {
    let mut values = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut closed = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' if quoted => {
                quoted = false;
                closed = true;
            }
            '"' if cell.is_empty() && !closed => quoted = true,
            ',' if !quoted => {
                values.push(cell.trim().to_string());
                cell.clear();
                closed = false;
            }
            _ if closed && !c.is_whitespace() => return None,
            _ => cell.push(c),
        }
    }
    if quoted {
        return None;
    }
    values.push(cell.trim().to_string());
    Some(values)
}
fn bar_columns(source: &GroundedSource) -> Option<(&SourceField, &SourceField)> {
    if source.fields.len() != 2 || source.rows.len() < 2 {
        return None;
    }
    let category = source
        .fields
        .iter()
        .find(|f| f.role == "dimension" && f.field_type == "string")?;
    let value = source.fields.iter().find(|f| {
        f.role == "measure" && matches!(f.field_type.as_str(), "float" | "integer" | "number")
    })?;
    let mut labels = BTreeSet::new();
    for row in &source.rows {
        if !labels.insert(scalar_text(&row[&category.name]))
            || row[&value.name]
                .as_f64()
                .is_none_or(|n| !n.is_finite() || n < 0.0)
        {
            return None;
        }
    }
    Some((category, value))
}
fn relation_columns(
    source: &GroundedSource,
) -> Option<(&SourceField, &SourceField, Option<&SourceField>)> {
    if source.rows.len() > 6 {
        return None;
    }
    let from = source.fields.iter().find(|f| f.role == "edge_source")?;
    let to = source.fields.iter().find(|f| f.role == "edge_target")?;
    let label = source.fields.iter().find(|f| f.role == "label");
    let mut nodes = BTreeSet::new();
    for row in &source.rows {
        for field in [from, to] {
            let text = row[&field.name].as_str()?;
            if !bounded_text(text, 32) {
                return None;
            }
            nodes.insert(text);
        }
        if row[&from.name] == row[&to.name] {
            return None;
        }
    }
    if !(2..=6).contains(&nodes.len()) {
        return None;
    }
    graph_levels(&source.rows, &from.name, &to.name)?;
    Some((from, to, label))
}

fn answer_bearing(text: &str) -> bool {
    let key = text.to_lowercase().replace([' ', '-'], "_");
    matches!(
        key.as_str(),
        "answer"
            | "answers"
            | "correct_id"
            | "correct_answer"
            | "correct_choice"
            | "answer_key"
            | "explanation"
            | "solution"
            | "gabarito"
            | "resposta_correta"
            | "คำตอบ"
            | "เฉลย"
    )
}

fn graph_levels(rows: &[Value], from: &str, to: &str) -> Option<BTreeMap<String, usize>> {
    let mut incoming = BTreeMap::<String, usize>::new();
    let mut outgoing = BTreeMap::<String, BTreeSet<String>>::new();
    let mut edges = BTreeSet::new();
    for row in rows {
        let a = row[from].as_str()?.to_string();
        let b = row[to].as_str()?.to_string();
        if a == b || !edges.insert((a.clone(), b.clone())) {
            return None;
        }
        incoming.entry(a.clone()).or_default();
        *incoming.entry(b.clone()).or_default() += 1;
        outgoing.entry(a).or_default().insert(b);
    }
    let mut ready: BTreeSet<String> = incoming
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(n, _)| n.clone())
        .collect();
    let mut levels = BTreeMap::<String, usize>::new();
    let mut visited = 0;
    while let Some(node) = ready.pop_first() {
        visited += 1;
        let current = *levels.entry(node.clone()).or_default();
        if let Some(targets) = outgoing.get(&node) {
            for target in targets {
                let level = levels.entry(target.clone()).or_default();
                *level = (*level).max(current + 1);
                let remaining = incoming.get_mut(target)?;
                *remaining -= 1;
                if *remaining == 0 {
                    ready.insert(target.clone());
                }
            }
        }
    }
    if visited != incoming.len() || edges.iter().any(|(a, b)| levels[b] != levels[a] + 1) {
        return None;
    }
    Some(levels)
}

#[derive(Clone, Debug)]
pub(crate) struct StagedVisual {
    pub id: String,
    pub fsm_ref: String,
    pub payload_sha256: String,
    pub source_id: String,
    pub report_external_ref: Option<String>,
    pub source_material_sha256: String,
    pub source_visual_ref: String,
    pub renderer_template: String,
    pub renderer_version: u32,
}

pub(crate) async fn recheck_source(
    store: &crate::dal::Store,
    caller: &crate::domain::auth::CallerIdentity,
    study_id: &str,
    source: &crate::domain::studies::SourceSummary,
    expected_lineage: &str,
) -> Result<()> {
    use sqlx::Row;
    let row=sqlx::query("SELECT s.owner_id,s.status,s.source_kind,s.sha256,s.fsm_ref,s.selection_kind,s.selection_spec,s.external_ref,s.is_restricted,s.report_lineage_sha256,st.owner_id AS study_owner FROM sources s JOIN studies st ON st.id=s.study_id WHERE s.id=$1 AND s.study_id=$2")
        .bind(&source.id).bind(study_id).fetch_optional(&store.db).await?.ok_or_else(Error::missing)?;
    if row.get::<String, _>("owner_id") != caller.user_id
        || row.get::<String, _>("study_owner") != caller.user_id
        || row.get::<String, _>("status") != "ready"
        || row.get::<String, _>("sha256") != source.sha256
        || row.get::<String, _>("fsm_ref") != source.fsm_ref
        || row.get::<String, _>("source_kind") != source.source_kind
        || row.get::<String, _>("selection_kind") != source.selection_kind
        || row.get::<String, _>("selection_spec") != source.selection_spec
        || row.get::<String, _>("external_ref") != source.external_ref
        || (row.get::<i64, _>("is_restricted") != 0) != source.is_restricted
        || row.get::<String, _>("report_lineage_sha256") != expected_lineage
    {
        return Err(Error::conflict(
            "visual_source_changed: Selected source changed before artifact persistence",
        ));
    }
    if source.source_kind == "report" {
        let (project, report, dataset) =
            crate::domain::studies::parse_report_external_ref(&source.external_ref)?;
        let access = store
            .reports
            .check_report_access(&caller.user_id, project, report)
            .await?;
        let material = store
            .reports
            .fetch_report_dataset(&caller.user_id, project, report, dataset)
            .await?;
        if (access.is_restricted || material.is_restricted) != source.is_restricted
            || !material.matches_snapshot_lineage(expected_lineage)
            || sha256_hex(&material.bytes) != source.sha256
        {
            return Err(Error::conflict(
                "visual_source_changed: Authorized report values or field meaning changed before persistence",
            ));
        }
    } else {
        crate::domain::studies::ensure_source_blob_readable(store, caller, study_id, source)
            .await?;
    }
    Ok(())
}

pub(crate) async fn stage(
    store: &crate::dal::Store,
    visual: &PreparedVisual,
) -> Result<StagedVisual> {
    if visual.png.len() > MAX_GENERATED_VISUAL_BYTES
        || visual.payload_sha256 != sha256_hex(&visual.png)
    {
        return Err(Error::unprocessable(
            "invalid_generated_png: Artifact integrity failed",
        ));
    }
    let id = crate::dal::new_id();
    let fsm_ref = store
        .fsm
        .put_bytes(&format!("visuals/{id}.png"), &visual.png)
        .await?;
    Ok(StagedVisual {
        id,
        fsm_ref,
        payload_sha256: visual.payload_sha256.clone(),
        source_id: visual.candidate.source_id.clone(),
        report_external_ref: visual.report_external_ref.clone(),
        source_material_sha256: visual.candidate.source_sha256.clone(),
        source_visual_ref: visual.candidate.visual_ref.clone(),
        renderer_template: visual.candidate.renderer_template.clone(),
        renderer_version: visual.candidate.renderer_version,
    })
}

pub(crate) struct VisualPlacement<'a> {
    pub owner: &'a str,
    pub study: &'a str,
    pub quiz: &'a str,
    pub question: &'a str,
    pub question_version: &'a str,
    pub quiz_version: &'a str,
    pub created_at: i64,
}
pub(crate) async fn persist_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    visual: &StagedVisual,
    placement: VisualPlacement<'_>,
) -> Result<()> {
    let VisualPlacement {
        owner,
        study,
        quiz,
        question,
        question_version,
        quiz_version,
        created_at,
    } = placement;
    sqlx::query("INSERT INTO question_visuals(id,question_version_id,fsm_ref,mime_type,created_at,owner_id,study_id,quiz_id,question_id,prepared_question_version_id,result_question_version_id,result_quiz_version_id,payload_sha256,generated_source_id,source_material_sha256,source_visual_ref,renderer_template,renderer_version) VALUES($1,$2,$3,'image/png',$4,$5,$6,$7,$8,$2,$2,$9,$10,$11,$12,$13,$14,$15)")
        .bind(&visual.id).bind(question_version).bind(&visual.fsm_ref).bind(created_at).bind(owner).bind(study).bind(quiz).bind(question).bind(quiz_version).bind(&visual.payload_sha256).bind(&visual.source_id).bind(&visual.source_material_sha256).bind(&visual.source_visual_ref).bind(&visual.renderer_template).bind(i64::from(visual.renderer_version)).execute(&mut **tx).await?;
    sqlx::query(
        "INSERT INTO question_version_visual_refs(question_version_id,visual_id) VALUES($1,$2)",
    )
    .bind(question_version)
    .bind(&visual.id)
    .execute(&mut **tx)
    .await?;
    if let Some(reference) = &visual.report_external_ref {
        sqlx::query("INSERT INTO question_visual_report_sources(visual_id,source_id,source_external_ref) VALUES($1,$2,$3)").bind(&visual.id).bind(&visual.source_id).bind(reference).execute(&mut **tx).await?;
    }
    Ok(())
}

pub(crate) async fn compensate(store: &crate::dal::Store, visuals: &[StagedVisual]) {
    for visual in visuals {
        // The existing helper checks all live references first (including an
        // uncertain successful commit) and uses non-forcing scoped FSM cleanup.
        if crate::domain::cleanup::delete_fsm_or_queue(store, &visual.fsm_ref)
            .await
            .is_err()
        {
            tracing::warn!(
                module = "generation_visuals",
                "Generated artifact cleanup deferred; reference safety preserved"
            );
        }
    }
}
