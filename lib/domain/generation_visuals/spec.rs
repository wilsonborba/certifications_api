use crate::core::{Error, Result};
use serde_json::{Map, Number, Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_VISUAL_SPEC_BYTES: usize = 16 * 1024;
pub const MAX_SPEC_TITLE_CHARS: usize = 120;
pub const MAX_SPEC_FIELD_NAME_CHARS: usize = 64;
pub const MAX_SPEC_FIELD_LABEL_CHARS: usize = 100;
pub const MAX_SPEC_UNIT_CHARS: usize = 24;
pub const MAX_SPEC_CELL_CHARS: usize = 100;
pub const MAX_SPEC_ROWS: usize = 12;
pub const MAX_DIAGRAM_NODES: usize = 12;

pub const ALLOWED_VISUAL_TYPES: [&str; 10] = [
    "bar",
    "hbar",
    "groupedBar",
    "stackedBar",
    "line",
    "area",
    "donut",
    "table",
    "layeredDag",
    "flowchart",
];

const ALLOWED_FIELD_TYPES: [&str; 6] = [
    "string", "integer", "float", "percent", "date", "datetime",
];

#[derive(Clone, Debug)]
struct SpecField {
    name: String,
    label: String,
    field_type: String,
    role: String,
    unit: Option<String>,
}

impl SpecField {
    fn is_numeric_type(&self) -> bool {
        matches!(self.field_type.as_str(), "integer" | "float" | "percent")
    }

    fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("name".into(), json!(self.name));
        obj.insert("label".into(), json!(self.label));
        obj.insert("type".into(), json!(self.field_type));
        obj.insert("role".into(), json!(self.role));
        if let Some(unit) = &self.unit {
            obj.insert("unit".into(), json!(unit));
        }
        Value::Object(obj)
    }
}

/// Parses bare numbers and formatted numbers such as "$120,000", "R$ 5,400.50",
/// "98.5%", and "1,234" into `(value, had_percent_sign)`.
pub fn parse_formatted_number_with_percent(raw: &str) -> Option<(f64, bool)> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let mut has_percent = false;
    if let Some(stripped) = s.strip_suffix('%') {
        has_percent = true;
        s = stripped.trim_end();
    }
    if s.is_empty() {
        return None;
    }

    let mut negative = false;
    let mut sign_seen = false;
    if let Some(rest) = s.strip_prefix('-') {
        negative = true;
        sign_seen = true;
        s = rest.trim_start();
    } else if let Some(rest) = s.strip_prefix('+') {
        sign_seen = true;
        s = rest.trim_start();
    }

    for prefix in ["US$", "R$", "$", "€", "£", "¥", "฿"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
            break;
        }
    }
    for code in ["USD", "EUR", "BRL", "THB"] {
        if s.len() > code.len()
            && s[..code.len()].eq_ignore_ascii_case(code)
            && s.as_bytes()[code.len()].is_ascii_whitespace()
        {
            s = s[code.len()..].trim_start();
            break;
        }
    }

    if !sign_seen {
        if let Some(rest) = s.strip_prefix('-') {
            negative = true;
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix('+') {
            s = rest.trim_start();
        }
    }

    for suffix in ["USD", "EUR", "BRL", "THB"] {
        if s.len() > suffix.len()
            && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
            && s.as_bytes()[s.len() - suffix.len() - 1].is_ascii_whitespace()
        {
            s = s[..s.len() - suffix.len()].trim_end();
            break;
        }
    }
    for suffix in ["฿", "€", "£", "¥", "$"] {
        if let Some(rest) = s.strip_suffix(suffix) {
            s = rest.trim_end();
            break;
        }
    }
    if !has_percent && let Some(stripped) = s.strip_suffix('%') {
        has_percent = true;
        s = stripped.trim_end();
    }

    let parsed = parse_number_core(s)?;
    let value = if negative { -parsed } else { parsed };
    value.is_finite().then_some((value, has_percent))
}

pub fn parse_formatted_number(raw: &str) -> Option<f64> {
    parse_formatted_number_with_percent(raw).map(|(value, _)| value)
}

fn parse_number_core(core: &str) -> Option<f64> {
    if core.is_empty() {
        return None;
    }
    let bytes = core.as_bytes();
    if !bytes.first()?.is_ascii_digit() || !bytes.last()?.is_ascii_digit() {
        return None;
    }

    if core.contains(['e', 'E']) {
        if core.contains(',') {
            return None;
        }
        let n = core.parse::<f64>().ok()?;
        return n.is_finite().then_some(n);
    }

    if !bytes
        .iter()
        .all(|b| b.is_ascii_digit() || *b == b'.' || *b == b',')
    {
        return None;
    }

    let has_comma = core.contains(',');
    let has_dot = core.contains('.');
    let normalized = match (has_comma, has_dot) {
        (false, false) => core.to_string(),
        (false, true) => {
            let parts: Vec<&str> = core.split('.').collect();
            if parts.len() == 2 {
                if parts[0].is_empty() || parts[1].is_empty() {
                    return None;
                }
                core.to_string()
            } else if is_valid_thousands_groups(&parts) {
                parts.concat()
            } else {
                return None;
            }
        }
        (true, false) => {
            let parts: Vec<&str> = core.split(',').collect();
            if is_valid_thousands_groups(&parts) {
                parts.concat()
            } else if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
                format!("{}.{}", parts[0], parts[1])
            } else {
                return None;
            }
        }
        (true, true) => {
            let last_comma = core.rfind(',')?;
            let last_dot = core.rfind('.')?;
            if last_dot > last_comma {
                if core.matches('.').count() != 1 {
                    return None;
                }
                let (int_part, frac_part) = core.split_once('.')?;
                let groups: Vec<&str> = int_part.split(',').collect();
                if frac_part.is_empty() || !is_valid_thousands_groups(&groups) {
                    return None;
                }
                format!("{}.{}", groups.concat(), frac_part)
            } else {
                if core.matches(',').count() != 1 {
                    return None;
                }
                let (int_part, frac_part) = core.split_once(',')?;
                let groups: Vec<&str> = int_part.split('.').collect();
                if frac_part.is_empty() || !is_valid_thousands_groups(&groups) {
                    return None;
                }
                format!("{}.{}", groups.concat(), frac_part)
            }
        }
    };

    let n = normalized.parse::<f64>().ok()?;
    n.is_finite().then_some(n)
}

fn is_valid_thousands_groups(groups: &[&str]) -> bool {
    groups.len() >= 2
        && (1..=3).contains(&groups[0].len())
        && groups[0].bytes().all(|b| b.is_ascii_digit())
        && groups[1..]
            .iter()
            .all(|g| g.len() == 3 && g.bytes().all(|b| b.is_ascii_digit()))
}

fn contains_url(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("javascript:")
        || lower.contains("data:")
}

fn contains_answer_leak_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    let normalized = lower.replace(['_', '-'], " ");
    [
        "correct answer",
        "correct option",
        "correct choice",
        "correct id",
        "answer key",
        "gabarito",
        "resposta correta",
        "alternativa correta",
        "opção correta",
        "opcao correta",
        "คำตอบที่ถูก",
        "เฉลย",
    ]
    .iter()
    .any(|phrase| normalized.contains(phrase))
}

fn is_answer_key_field(text: &str) -> bool {
    if contains_answer_leak_text(text) {
        return true;
    }
    let key = text.trim().to_lowercase().replace([' ', '-'], "_");
    matches!(
        key.as_str(),
        "correct"
            | "is_correct"
            | "iscorrect"
            | "answer"
            | "answers"
            | "correct_id"
            | "correct_answer"
            | "correct_choice"
            | "correct_option"
            | "answer_key"
            | "explanation"
            | "solution"
            | "gabarito"
            | "resposta_correta"
            | "highlight"
            | "highlighted"
            | "selected"
            | "คำตอบ"
            | "เฉลย"
    )
}

fn valid_bounded_text(text: &str, max_chars: usize) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > max_chars
        || trimmed.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(trimmed.to_string())
}

#[derive(Default)]
struct SourceNumbers {
    plain: Vec<f64>,
    percents: Vec<f64>,
}

fn extract_source_numbers(source_text: &str) -> SourceNumbers {
    let mut out = SourceNumbers::default();
    let non_empty: Vec<&str> = source_text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    let csv_rows = if non_empty.len() >= 2
        && !non_empty[0].starts_with('{')
        && !non_empty[0].starts_with('[')
        && !non_empty.iter().any(|l| l.starts_with('|'))
    {
        let parsed: Option<Vec<Vec<String>>> = non_empty
            .iter()
            .map(|line| super::parse_csv_line(line))
            .collect();
        parsed.filter(|rows| {
            let width = rows[0].len();
            width >= 2 && rows.iter().all(|row| row.len() == width)
        })
    } else {
        None
    };

    if let Some(rows) = csv_rows {
        for row in rows {
            for cell in row {
                scan_numbers_in_segment(&cell, &mut out);
            }
        }
    } else {
        for line in source_text.lines() {
            scan_numbers_in_segment(line, &mut out);
        }
    }
    out
}

fn scan_numbers_in_segment(segment: &str, out: &mut SourceNumbers) {
    let bytes = segment.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        // Skip digits attached to an identifier prefix such as "Q1" or "col2".
        if i > 0 && (bytes[i - 1].is_ascii_alphabetic() || bytes[i - 1] == b'_') {
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            continue;
        }
        let negative = if i > 0 && bytes[i - 1] == b'-' {
            i == 1 || !(bytes[i - 2].is_ascii_alphanumeric() || bytes[i - 2] == b'_')
        } else if i >= 2 && bytes[i - 1] == b' ' && bytes[i - 2] == b'-' {
            i == 2 || !(bytes[i - 3].is_ascii_alphanumeric() || bytes[i - 3] == b'_')
        } else {
            false
        };
        let preceded_by_comma = i > 0 && bytes[i - 1] == b',';

        let start = i;
        while i < len {
            let b = bytes[i];
            if b.is_ascii_digit()
                || ((b == b',' || b == b'.')
                    && i + 1 < len
                    && bytes[i + 1].is_ascii_digit())
            {
                i += 1;
            } else if (b == b'e' || b == b'E') && !segment[start..i].contains(',') {
                let mut exp = i + 1;
                if exp < len && (bytes[exp] == b'+' || bytes[exp] == b'-') {
                    exp += 1;
                }
                if exp < len && bytes[exp].is_ascii_digit() {
                    i = exp + 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    break;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let end = i;
        let token = &segment[start..end];

        let mut pct_idx = end;
        while pct_idx < len && bytes[pct_idx] == b' ' {
            pct_idx += 1;
        }
        let has_percent = pct_idx < len && bytes[pct_idx] == b'%';

        if let Some(parsed) = parse_number_core(token) {
            let signed = if negative { -parsed } else { parsed };
            out.plain.push(signed);
            if has_percent {
                out.percents.push(signed);
            }
        }
        if preceded_by_comma && token.contains(',') && !token.contains('.') {
            for part in token.split(',') {
                if let Ok(part_val) = part.parse::<f64>()
                    && part_val.is_finite()
                {
                    out.plain.push(part_val);
                }
            }
        }
    }
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6_f64.max(b.abs() * 1e-4)
}

fn is_number_grounded(value: f64, is_percent_field: bool, source: &SourceNumbers) -> bool {
    if source.plain.iter().any(|&s| approx_eq(value, s)) {
        return true;
    }
    if source
        .percents
        .iter()
        .any(|&p| approx_eq(value, p) || approx_eq(value, p / 100.0))
    {
        return true;
    }
    if is_percent_field && source.plain.iter().any(|&s| approx_eq(value, s * 100.0)) {
        return true;
    }
    false
}

fn parse_slot_list(raw: &Value) -> std::result::Result<Vec<String>, &'static str> {
    match raw {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("invalid_mapping");
            }
            Ok(vec![trimmed.to_string()])
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            let mut seen = BTreeSet::new();
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err("invalid_mapping");
                };
                let trimmed = s.trim();
                if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
                    return Err("invalid_mapping");
                }
                out.push(trimmed.to_string());
            }
            Ok(out)
        }
        _ => Err("invalid_mapping"),
    }
}

fn take_single_slot(
    raw_slots: &mut BTreeMap<String, Vec<String>>,
    aliases: &[&str],
) -> std::result::Result<Option<Vec<String>>, &'static str> {
    let mut found = None;
    for alias in aliases {
        if let Some(values) = raw_slots.remove(*alias) {
            if found.is_some() {
                return Err("duplicate_mapping_slot");
            }
            found = Some(values);
        }
    }
    Ok(found)
}

fn is_dag_acyclic(edges: &[(String, String)]) -> bool {
    let mut indegree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut outgoing: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (src, dst) in edges {
        indegree.entry(src.as_str()).or_insert(0);
        *indegree.entry(dst.as_str()).or_insert(0) += 1;
        outgoing
            .entry(src.as_str())
            .or_default()
            .push(dst.as_str());
    }
    let mut ready: Vec<&str> = indegree
        .iter()
        .filter(|(_, deg)| **deg == 0)
        .map(|(&node, _)| node)
        .collect();
    let mut visited = 0usize;
    while let Some(node) = ready.pop() {
        visited += 1;
        if let Some(targets) = outgoing.get(node) {
            for &target in targets {
                if let Some(deg) = indegree.get_mut(target) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.push(target);
                    }
                }
            }
        }
    }
    visited == indegree.len()
}

/// Strictly validates and normalizes a model-supplied `reports_view` `visual_spec`.
/// Returns `Ok(normalized_json)` or `Err(reason_code)` so callers can log a
/// structured reason without dumping untrusted content and degrade to text-only.
pub fn validate_and_normalize_visual_spec(
    raw: &Value,
    source_text: Option<&str>,
) -> std::result::Result<Value, &'static str> {
    let Some(obj) = raw.as_object() else {
        return Err("spec_not_object");
    };
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "visual" | "title" | "fields" | "rows" | "mapping"
        ) {
            return Err("unknown_top_level_key");
        }
    }

    let Some(visual) = obj.get("visual").and_then(Value::as_str) else {
        return Err("missing_visual");
    };
    if !ALLOWED_VISUAL_TYPES.contains(&visual) {
        return Err("unsupported_visual");
    }

    let Some(raw_title) = obj.get("title").and_then(Value::as_str) else {
        return Err("invalid_title");
    };
    let Some(title) = valid_bounded_text(raw_title, MAX_SPEC_TITLE_CHARS) else {
        return Err("invalid_title");
    };
    if contains_url(&title) {
        return Err("title_url_forbidden");
    }
    if contains_answer_leak_text(&title) {
        return Err("answer_leak_title");
    }

    let Some(raw_fields) = obj.get("fields").and_then(Value::as_array) else {
        return Err("invalid_fields");
    };
    if !(2..=super::MAX_VISIBLE_FIELDS).contains(&raw_fields.len()) {
        return Err("invalid_field_count");
    }

    let mut fields = Vec::with_capacity(raw_fields.len());
    let mut field_index: BTreeMap<String, usize> = BTreeMap::new();
    for raw_field in raw_fields {
        let Some(fobj) = raw_field.as_object() else {
            return Err("invalid_fields");
        };
        for key in fobj.keys() {
            if !matches!(key.as_str(), "name" | "label" | "type" | "role" | "unit") {
                return Err("unknown_field_key");
            }
        }
        let Some(name_raw) = fobj.get("name").and_then(Value::as_str) else {
            return Err("invalid_field_name");
        };
        let Some(name) = valid_bounded_text(name_raw, MAX_SPEC_FIELD_NAME_CHARS) else {
            return Err("invalid_field_name");
        };
        if contains_url(&name) {
            return Err("field_url_forbidden");
        }
        if is_answer_key_field(&name) {
            return Err("answer_leak_field");
        }
        if field_index.contains_key(&name) {
            return Err("duplicate_field_name");
        }

        let Some(label_raw) = fobj.get("label").and_then(Value::as_str) else {
            return Err("invalid_field_label");
        };
        let Some(label) = valid_bounded_text(label_raw, MAX_SPEC_FIELD_LABEL_CHARS) else {
            return Err("invalid_field_label");
        };
        if contains_url(&label) {
            return Err("field_url_forbidden");
        }
        if is_answer_key_field(&label) {
            return Err("answer_leak_field");
        }

        let Some(field_type) = fobj.get("type").and_then(Value::as_str) else {
            return Err("invalid_field_type");
        };
        if !ALLOWED_FIELD_TYPES.contains(&field_type) {
            return Err("invalid_field_type");
        }

        let Some(role) = fobj.get("role").and_then(Value::as_str) else {
            return Err("invalid_field_role");
        };
        if !matches!(role, "dimension" | "measure") {
            return Err("invalid_field_role");
        }
        if role == "measure" && !matches!(field_type, "integer" | "float" | "percent") {
            return Err("non_numeric_measure");
        }

        let unit = match fobj.get("unit") {
            None | Some(Value::Null) => None,
            Some(Value::String(u)) if u.trim().is_empty() => None,
            Some(Value::String(u)) => {
                let Some(clean_unit) = valid_bounded_text(u, MAX_SPEC_UNIT_CHARS) else {
                    return Err("invalid_field_unit");
                };
                if contains_url(&clean_unit) {
                    return Err("field_url_forbidden");
                }
                if contains_answer_leak_text(&clean_unit) {
                    return Err("answer_leak_field");
                }
                Some(clean_unit)
            }
            Some(_) => return Err("invalid_field_unit"),
        };

        field_index.insert(name.clone(), fields.len());
        fields.push(SpecField {
            name,
            label,
            field_type: field_type.into(),
            role: role.into(),
            unit,
        });
    }

    let Some(raw_mapping_obj) = obj.get("mapping").and_then(Value::as_object) else {
        return Err("invalid_mapping");
    };
    let mut raw_slots: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (slot_key, slot_val) in raw_mapping_obj {
        let names = parse_slot_list(slot_val)?;
        for name in &names {
            if !field_index.contains_key(name) {
                return Err("mapping_unknown_field");
            }
        }
        raw_slots.insert(slot_key.clone(), names);
    }

    let lookup_field = |name: &str| -> &SpecField { &fields[field_index[name]] };
    let mut normalized_mapping: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut donut_value_field: Option<String> = None;
    let mut diagram_slots: Option<(String, String, Option<String>)> = None;

    match visual {
        "bar" | "hbar" | "donut" => {
            let cat_aliases: &[&str] = if visual == "donut" {
                &["category", "x", "label"]
            } else {
                &["category", "x"]
            };
            let Some(category) = take_single_slot(&mut raw_slots, cat_aliases)? else {
                return Err("missing_mapping_slot");
            };
            let Some(value) = take_single_slot(&mut raw_slots, &["value", "y", "values"])? else {
                return Err("missing_mapping_slot");
            };
            if !raw_slots.is_empty() {
                return Err("unknown_mapping_slot");
            }
            if category.len() != 1 || value.len() != 1 {
                return Err("invalid_mapping_cardinality");
            }
            if lookup_field(&category[0]).role != "dimension"
                || lookup_field(&value[0]).role != "measure"
            {
                return Err("invalid_mapping_role");
            }
            if visual == "donut" {
                donut_value_field = Some(value[0].clone());
            }
            normalized_mapping.insert("category".into(), category);
            normalized_mapping.insert("value".into(), value);
        }
        "groupedBar" | "stackedBar" => {
            let Some(category) = take_single_slot(&mut raw_slots, &["category", "x"])? else {
                return Err("missing_mapping_slot");
            };
            let Some(values) = take_single_slot(&mut raw_slots, &["values", "measures", "y"])?
            else {
                return Err("missing_mapping_slot");
            };
            if !raw_slots.is_empty() {
                return Err("unknown_mapping_slot");
            }
            if category.len() != 1 || !(2..=4).contains(&values.len()) {
                return Err("invalid_mapping_cardinality");
            }
            if lookup_field(&category[0]).role != "dimension"
                || values.iter().any(|m| lookup_field(m).role != "measure")
            {
                return Err("invalid_mapping_role");
            }
            normalized_mapping.insert("category".into(), category);
            normalized_mapping.insert("values".into(), values);
        }
        "line" | "area" => {
            let Some(x) = take_single_slot(&mut raw_slots, &["x", "category"])? else {
                return Err("missing_mapping_slot");
            };
            let Some(values) =
                take_single_slot(&mut raw_slots, &["values", "value", "y", "measures"])?
            else {
                return Err("missing_mapping_slot");
            };
            if !raw_slots.is_empty() {
                return Err("unknown_mapping_slot");
            }
            if x.len() != 1 || !(1..=3).contains(&values.len()) {
                return Err("invalid_mapping_cardinality");
            }
            if lookup_field(&x[0]).role != "dimension"
                || values.iter().any(|m| lookup_field(m).role != "measure")
            {
                return Err("invalid_mapping_role");
            }
            normalized_mapping.insert("x".into(), x);
            normalized_mapping.insert("values".into(), values);
        }
        "table" => {
            let Some(columns) = take_single_slot(&mut raw_slots, &["columns"])? else {
                return Err("missing_mapping_slot");
            };
            if !raw_slots.is_empty() {
                return Err("unknown_mapping_slot");
            }
            if !(2..=super::MAX_VISIBLE_FIELDS).contains(&columns.len()) {
                return Err("invalid_mapping_cardinality");
            }
            normalized_mapping.insert("columns".into(), columns);
        }
        "layeredDag" | "flowchart" => {
            let Some(source) = take_single_slot(&mut raw_slots, &["source", "edge_source"])? else {
                return Err("missing_mapping_slot");
            };
            let Some(target) = take_single_slot(&mut raw_slots, &["target", "edge_target"])? else {
                return Err("missing_mapping_slot");
            };
            let label = take_single_slot(&mut raw_slots, &["label"])?;
            if !raw_slots.is_empty() {
                return Err("unknown_mapping_slot");
            }
            if source.len() != 1 || target.len() != 1 || source[0] == target[0] {
                return Err("invalid_mapping_cardinality");
            }
            let src_field = lookup_field(&source[0]);
            let tgt_field = lookup_field(&target[0]);
            if src_field.role != "dimension"
                || tgt_field.role != "dimension"
                || src_field.field_type != "string"
                || tgt_field.field_type != "string"
            {
                return Err("invalid_mapping_role");
            }
            let optional_label = if let Some(lbl) = label {
                if lbl.is_empty() {
                    None
                } else if lbl.len() == 1
                    && lbl[0] != source[0]
                    && lbl[0] != target[0]
                    && lookup_field(&lbl[0]).field_type == "string"
                {
                    normalized_mapping.insert("label".into(), lbl.clone());
                    Some(lbl[0].clone())
                } else {
                    return Err("invalid_mapping_role");
                }
            } else {
                None
            };
            diagram_slots = Some((source[0].clone(), target[0].clone(), optional_label));
            normalized_mapping.insert("source".into(), source);
            normalized_mapping.insert("target".into(), target);
        }
        _ => return Err("unsupported_visual"),
    }

    let Some(raw_rows) = obj.get("rows").and_then(Value::as_array) else {
        return Err("invalid_rows");
    };
    let min_rows = if diagram_slots.is_some() { 1 } else { 2 };
    if !(min_rows..=MAX_SPEC_ROWS).contains(&raw_rows.len()) {
        return Err("invalid_row_count");
    }

    let grounded_numbers = source_text.map(extract_source_numbers);
    let optional_label_field = diagram_slots
        .as_ref()
        .and_then(|(_, _, lbl)| lbl.as_deref());

    let mut normalized_rows = Vec::with_capacity(raw_rows.len());
    let mut donut_sum = 0.0_f64;
    let mut edges: Vec<(String, String)> = Vec::new();
    let mut diagram_nodes: BTreeSet<String> = BTreeSet::new();

    for raw_row in raw_rows {
        let Some(row_obj) = raw_row.as_object() else {
            return Err("invalid_rows");
        };
        for key in row_obj.keys() {
            if !field_index.contains_key(key) {
                return Err("unknown_row_key");
            }
        }
        let mut clean_row = Map::new();
        for field in &fields {
            let cell = row_obj.get(&field.name);
            if optional_label_field == Some(field.name.as_str()) {
                match cell {
                    None | Some(Value::Null) => {
                        clean_row.insert(field.name.clone(), json!(""));
                    }
                    Some(Value::String(text)) => {
                        let trimmed = text.trim();
                        if trimmed.chars().count() > MAX_SPEC_CELL_CHARS
                            || trimmed.chars().any(|c| c.is_control())
                        {
                            return Err("invalid_row_string");
                        }
                        if contains_url(trimmed) {
                            return Err("row_url_forbidden");
                        }
                        if contains_answer_leak_text(trimmed) {
                            return Err("answer_leak_row");
                        }
                        clean_row.insert(field.name.clone(), json!(trimmed));
                    }
                    Some(_) => return Err("invalid_row_string"),
                }
                continue;
            }

            let Some(cell) = cell else {
                return Err("missing_row_value");
            };
            if field.role == "measure" || field.is_numeric_type() {
                let numeric = match cell {
                    Value::Number(num) => num.as_f64().filter(|n| n.is_finite()),
                    Value::String(text) => parse_formatted_number(text),
                    _ => None,
                };
                let Some(val) = numeric else {
                    return Err("invalid_numeric_value");
                };
                if let Some(source_nums) = grounded_numbers.as_ref()
                    && !is_number_grounded(val, field.field_type == "percent", source_nums)
                {
                    return Err("ungrounded_number");
                }
                if donut_value_field.as_deref() == Some(field.name.as_str()) {
                    if val < 0.0 {
                        return Err("negative_donut_value");
                    }
                    donut_sum += val;
                }
                let normalized_num = if field.field_type == "integer"
                    && (val - val.round()).abs() < 1e-9
                    && val.abs() <= 9_007_199_254_740_991.0
                {
                    json!(val.round() as i64)
                } else {
                    let Some(num) = Number::from_f64(val) else {
                        return Err("invalid_numeric_value");
                    };
                    Value::Number(num)
                };
                clean_row.insert(field.name.clone(), normalized_num);
            } else {
                let Some(text) = cell.as_str() else {
                    return Err("invalid_row_string");
                };
                let Some(clean) = valid_bounded_text(text, MAX_SPEC_CELL_CHARS) else {
                    return Err("invalid_row_string");
                };
                if contains_url(&clean) {
                    return Err("row_url_forbidden");
                }
                if contains_answer_leak_text(&clean) {
                    return Err("answer_leak_row");
                }
                clean_row.insert(field.name.clone(), json!(clean));
            }
        }

        if let Some((src_field, tgt_field, _)) = &diagram_slots {
            let src = clean_row[src_field].as_str().unwrap_or("");
            let tgt = clean_row[tgt_field].as_str().unwrap_or("");
            if src == tgt {
                return Err("diagram_self_loop");
            }
            diagram_nodes.insert(src.to_string());
            diagram_nodes.insert(tgt.to_string());
            edges.push((src.to_string(), tgt.to_string()));
        }

        normalized_rows.push(Value::Object(clean_row));
    }

    if donut_value_field.is_some() && donut_sum <= 0.0 {
        return Err("non_positive_donut_total");
    }
    if diagram_slots.is_some() {
        if diagram_nodes.len() > MAX_DIAGRAM_NODES {
            return Err("diagram_too_many_nodes");
        }
        if visual == "layeredDag" && !is_dag_acyclic(&edges) {
            return Err("dag_cycle");
        }
    }

    let normalized = json!({
        "visual": visual,
        "title": title,
        "fields": fields.iter().map(SpecField::to_json).collect::<Vec<_>>(),
        "rows": normalized_rows,
        "mapping": normalized_mapping,
    });

    let encoded = serde_json::to_vec(&normalized).map_err(|_| "spec_encode_failed")?;
    if encoded.len() > MAX_VISUAL_SPEC_BYTES {
        return Err("spec_too_large");
    }
    Ok(normalized)
}

/// Checks semantic JSON equality of optional `visual_spec` values for
/// language-correction invariance (treating `10` and `10.0` as equal while
/// rejecting any structural, textual, or numeric change).
pub fn visual_specs_equivalent(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(va), Some(vb)) => json_values_equivalent(va, vb),
        _ => false,
    }
}

fn json_values_equivalent(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(xf), Some(yf)) => (xf - yf).abs() <= 1e-12_f64.max(yf.abs() * 1e-12),
            _ => x == y,
        },
        (Value::Array(xs), Value::Array(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| json_values_equivalent(x, y))
        }
        (Value::Object(xm), Value::Object(ym)) => {
            xm.len() == ym.len()
                && xm
                    .iter()
                    .all(|(k, xv)| ym.get(k).is_some_and(|yv| json_values_equivalent(xv, yv)))
        }
        _ => false,
    }
}

pub(crate) fn parse_stored_visual_spec(raw: Option<String>) -> Result<Option<Value>> {
    match raw {
        Some(text) if !text.trim().is_empty() => serde_json::from_str::<Value>(&text)
            .map(Some)
            .map_err(|_| Error::unavailable()),
        _ => Ok(None),
    }
}

pub(crate) async fn persist_visual_spec_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    question_version_id: &str,
    visual_spec_json: &str,
    source_id: Option<&str>,
    created_at: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO question_version_visual_specs(question_version_id, visual_spec_json, source_id, created_at)
         VALUES($1, $2, $3, $4)",
    )
    .bind(question_version_id)
    .bind(visual_spec_json)
    .bind(source_id)
    .bind(created_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn copy_visual_spec_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    from_question_version_id: &str,
    to_question_version_id: &str,
    created_at: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO question_version_visual_specs(question_version_id, visual_spec_json, source_id, created_at)
         SELECT $1, visual_spec_json, source_id, $2
         FROM question_version_visual_specs
         WHERE question_version_id = $3",
    )
    .bind(to_question_version_id)
    .bind(created_at)
    .bind(from_question_version_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
