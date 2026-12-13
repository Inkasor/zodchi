//! Validation of a structured answer against the supported subset of JSON Schema.

use serde_json::{Map, Value};

/// Returns null for a null schema, otherwise the parsed answer that follows the schema.
/// Errors never carry any part of the answer or of the schema.
pub fn answer(text: &str, schema: &Value) -> crate::Res<Value> {
    if schema.is_null() {
        return Ok(Value::Null);
    }
    let data = parse(text).ok_or_else(|| String::from("the answer is not valid JSON"))?;
    if conforms(&data, schema) {
        Ok(data)
    } else {
        Err(String::from(
            "the answer does not follow the response schema",
        ))
    }
}

/// Bare JSON, or JSON inside one code fence.
fn parse(text: &str) -> Option<Value> {
    let text = text.trim();
    if let Ok(value) = serde_json::from_str(text) {
        return Some(value);
    }
    let fenced = text.strip_prefix("```")?.strip_suffix("```")?;
    let inner = fenced.strip_prefix("json").unwrap_or(fenced);
    serde_json::from_str(inner.trim()).ok()
}

/// A malformed supported keyword rejects the answer. Other keywords are not checked.
fn conforms(value: &Value, schema: &Value) -> bool {
    let rules = match schema {
        Value::Bool(allowed) => return *allowed,
        Value::Object(rules) => rules,
        _ => return false,
    };
    rules.iter().all(|(keyword, rule)| match keyword.as_str() {
        "type" => type_matches(value, rule),
        "enum" => rule.as_array().is_some_and(|list| list.contains(value)),
        "const" => value == rule,
        "required" => has_required(value, rule),
        "properties" => rule.as_object().is_some_and(|properties| {
            properties
                .iter()
                .all(|(name, rule)| value.get(name).into_iter().all(|v| conforms(v, rule)))
        }),
        "additionalProperties" => extras_conform(value, rules, rule),
        "items" => {
            let mut items = value.as_array().into_iter().flatten();
            items.all(|item| conforms(item, rule))
        }
        _ => true,
    })
}

fn type_matches(value: &Value, rule: &Value) -> bool {
    match rule {
        Value::String(name) => is_type(value, name),
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .any(|name| is_type(value, name)),
        _ => false,
    }
}

fn is_type(value: &Value, name: &str) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        _ => false,
    }
}

fn has_required(value: &Value, rule: &Value) -> bool {
    rule.as_array().is_some_and(|names| {
        names.iter().all(|name| {
            name.as_str()
                .is_some_and(|name| !value.is_object() || value.get(name).is_some())
        })
    })
}

fn extras_conform(value: &Value, rules: &Map<String, Value>, rule: &Value) -> bool {
    if !(rule.is_boolean() || rule.is_object()) {
        return false;
    }
    let known = rules.get("properties").and_then(Value::as_object);
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| !known.is_some_and(|known| known.contains_key(*name)))
        .all(|(_, child)| conforms(child, rule))
}

#[cfg(test)]
mod tests {
    use super::answer;
    use serde_json::{json, Value};

    fn accepts(text: &str, schema: Value) -> bool {
        answer(text, &schema).is_ok()
    }

    #[test]
    fn null_schema_returns_null() {
        assert_eq!(answer("plain text", &Value::Null), Ok(Value::Null));
    }

    #[test]
    fn accepts_bare_and_single_fenced_json() {
        let schema = json!({ "type": "object" });
        for text in ["{}", "```json\n{}\n```", "```\n{}\n```"] {
            assert_eq!(answer(text, &schema), Ok(json!({})));
        }
    }

    #[test]
    fn rejects_surrounding_text_and_two_fences() {
        let schema = json!({ "type": "object" });
        assert!(!accepts("here {}", schema.clone()));
        assert!(!accepts("```json\n{}\n```\n```json\n{}\n```", schema));
    }

    #[test]
    fn checks_object_keywords() {
        let schema = json!({
            "type": "object",
            "required": ["a"],
            "properties": { "a": { "type": "integer" } },
            "additionalProperties": false
        });
        assert!(accepts(r#"{"a":1}"#, schema.clone()));
        for text in ["{}", r#"{"a":1.5}"#, r#"{"a":1,"b":2}"#, "[]"] {
            assert!(!accepts(text, schema.clone()));
        }
    }

    #[test]
    fn checks_typed_extras_and_items() {
        let schema = json!({
            "additionalProperties": { "type": "array", "items": { "type": "string" } }
        });
        assert!(accepts(r#"{"a":["x"]}"#, schema.clone()));
        assert!(!accepts(r#"{"a":[1]}"#, schema));
    }

    #[test]
    fn checks_enum_const_and_type_lists() {
        assert!(accepts("null", json!({ "type": ["string", "null"] })));
        assert!(!accepts("1", json!({ "type": ["string", "null"] })));
        assert!(!accepts("2", json!({ "enum": [1] })));
        assert!(!accepts("2", json!({ "const": 1 })));
    }

    #[test]
    fn rejects_malformed_schemas() {
        for schema in [
            json!(false),
            json!(1),
            json!({ "type": "unknown" }),
            json!({ "enum": 1 }),
            json!({ "required": "a" }),
            json!({ "properties": [] }),
            json!({ "additionalProperties": 1 }),
        ] {
            assert!(!accepts("{}", schema));
        }
    }

    #[test]
    fn errors_do_not_echo_input() {
        let schema = json!({ "type": "object" });
        for text in ["private-marker", r#""private-marker""#] {
            let error = answer(text, &schema).unwrap_err();
            assert!(!error.contains("private-marker"));
        }
    }
}
