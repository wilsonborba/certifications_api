//! Finite source-grounded visuals offered to the existing question-generation turn.
//! Values and presentation metadata are supplied by the authorized source adapter,
//! never by the model. The model can select a stable reference, not invent a chart.
mod raster;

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
pub const MAX_GENERATED_VISUAL_BYTES: usize = 4 * 1024 * 1024;
pub const VISUAL_WIDTH: u32 = 1024;
pub const VISUAL_HEIGHT: u32 = 640;

/// The existing Reports FieldInfo meaning, with no model-generated labels/units.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SourceField {
    pub name: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decimals: Option<u32>,
    #[serde(default = "missing_means")]
    pub missing_means: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denominator_field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denominator_text: Option<String>,
}
fn missing_means() -> String {
    "no_data".into()
}

/// Captured alongside the rows. Metadata is evidence, not layout instructions.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ReportVisualContext {
    pub fields: Vec<SourceField>,
    pub title: String,
    pub description: String,
    pub equation: Option<String>,
    pub language: String,
    pub applied_filters: Value,
    pub visual: Option<Value>,
}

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
        if bytes.len() > MAX_VISUAL_SOURCE_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        if !(3..=MAX_VISIBLE_ROWS + 2).contains(&lines.len()) {
            return None;
        }
        let markdown = lines[0].trim().starts_with('|')
            && lines[1]
                .chars()
                .all(|c| c.is_whitespace() || matches!(c, '|' | '-' | ':'));
        let parsed: Option<Vec<Vec<String>>> = if markdown {
            Some(
                lines
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != 1)
                    .map(|(_, line)| {
                        line.trim()
                            .trim_matches('|')
                            .split('|')
                            .map(|cell| cell.trim().to_string())
                            .collect()
                    })
                    .collect(),
            )
        } else {
            lines.iter().map(|line| parse_csv_line(line)).collect()
        };
        let parsed = parsed?;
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
        if cells.len() > MAX_VISIBLE_ROWS
            || cells
                .iter()
                .any(|row| row.len() != headers.len() || row.iter().any(|v| !bounded_text(v, 80)))
        {
            return None;
        }
        let mut fields = Vec::new();
        for (index, name) in headers.iter().enumerate() {
            let numeric = cells.iter().all(|row| number(&row[index]).is_some());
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
                unit: None,
                decimals: None,
                missing_means: missing_means(),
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
        let result = Self {
            source_id: source_id.into(),
            snapshot_sha256: sha256_hex(bytes),
            is_restricted: false,
            report_external_ref: None,
            fields,
            rows,
            context: json!({"kind":if markdown{"markdown_table"}else{"csv"},"aggregation":"none","selection":"complete_table"}),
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
    let n = text.trim().parse::<f64>().ok()?;
    n.is_finite().then_some(n)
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
