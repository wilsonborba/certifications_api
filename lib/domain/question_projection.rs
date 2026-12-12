//! Public/learner options are text choices, never arbitrary canonical document objects.
use serde_json::{Value, json};

/// Preserve canonical choice identity/text and discard every other field,
/// including legacy answer flags and nested source/answer metadata. Plain
/// legacy strings stay text strings; no identities are invented for them.
/// Invalid objects are never rendered as debug strings.
pub fn alternatives(value: &Value) -> Value {
    Value::Array(
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|choice| {
                if let Some(text) = choice.as_str() {
                    return Some(Value::String(text.to_string()));
                }
                let id = choice.get("id")?.as_str()?;
                let text = choice.get("text")?.as_str()?;
                Some(json!({"id": id, "text": text}))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_answer_and_nested_private_fields_are_never_projected() {
        let input = json!([{"id":"a","text":"First","correct":true,"is_correct":true,
            "correct_id":"a","explanation":"private answer","metadata":{"source":"private","answer":true}},
            {"id":"b","text":"Second","answer":false,"citation_ref":"private"}]);
        assert_eq!(
            alternatives(&input),
            json!([{"id":"a","text":"First"},{"id":"b","text":"Second"}])
        );
        assert!(input[0]["correct"].as_bool().unwrap());
    }
    #[test]
    fn plain_legacy_text_is_preserved_without_inventing_identity() {
        assert_eq!(alternatives(&json!(["A", "B"])), json!(["A", "B"]));
    }
    #[test]
    fn malformed_choices_do_not_gain_invented_authority_or_debug_payloads() {
        assert_eq!(
            alternatives(
                &json!([null,{"id":"a"},{"text":"missing identity"}, {"id":1,"text":"wrong identity"}])
            ),
            json!([])
        );
        assert_eq!(alternatives(&json!({"correct":"secret"})), json!([]));
    }
}
