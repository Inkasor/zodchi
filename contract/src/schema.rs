use crate::{strict, Fault, Kind};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

const MAX_BYTES: usize = 65_536;
const TYPES: &[&str] = &[
    "object", "array", "string", "integer", "number", "boolean", "null",
];
const KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
    "description",
];

#[derive(Clone, PartialEq, Eq)]
pub struct Schema {
    text: String,
    value: Value,
}

impl Schema {
    pub fn parse(text: &str) -> Result<Self, Fault> {
        if text.len() > MAX_BYTES {
            return Err(Fault::limit("schema"));
        }
        Self::from_value(strict(text, MAX_BYTES, "schema")?)
    }

    pub(super) fn from_value(mut value: Value) -> Result<Self, Fault> {
        value.sort_all_objects();
        let text = value.to_string();
        // Embedded schemas have no separate raw input boundary.
        if text.len() > MAX_BYTES {
            return Err(Fault::limit("schema"));
        }
        check(&value, 1)?;
        Ok(Self { text, value })
    }

    pub(super) fn value(&self) -> &Value {
        &self.value
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn read(&self, text: &str, limit: usize) -> Result<Value, Fault> {
        if text.len() > limit {
            return Err(Fault::limit("response"));
        }
        let body = unfence(text.trim())?;
        let value = strict(body, limit, "response")?;
        validate(&self.value, &value, "")?;
        Ok(value)
    }
}

fn unfence(text: &str) -> Result<&str, Fault> {
    if !text.starts_with("```") {
        return Ok(text);
    }
    let (first, rest) = text
        .split_once('\n')
        .ok_or_else(|| Fault::syntax("response"))?;
    if !matches!(first, "```" | "```json" | "```\r" | "```json\r") {
        return Err(Fault::syntax("response"));
    }
    rest.strip_suffix("\n```")
        .ok_or_else(|| Fault::syntax("response"))
}

fn schema_error(reason: &str) -> Fault {
    Fault::new(
        Kind::Schema,
        "schema",
        reason,
        "Correct the schema and its nested definitions",
    )
}

fn type_names(value: &Value) -> impl Iterator<Item = &str> {
    value.as_str().into_iter().chain(
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}

fn check_types(value: &Value) -> Result<BTreeSet<&str>, Fault> {
    let mut names = BTreeSet::new();
    for name in type_names(value) {
        if !TYPES.contains(&name) || !names.insert(name) {
            return Err(schema_error("Expected distinct supported type names"));
        }
    }
    if names.is_empty() || value.as_array().is_some_and(|a| a.len() != names.len()) {
        return Err(schema_error("Expected a type name or a nonempty type list"));
    }
    Ok(names)
}

fn check(node: &Value, depth: usize) -> Result<(), Fault> {
    if depth > 32 {
        return Err(Fault::limit("schema"));
    }
    let map = node
        .as_object()
        .ok_or_else(|| schema_error("Expected a schema object"))?;
    if map.keys().any(|key| !KEYWORDS.contains(&key.as_str())) {
        return Err(schema_error("The schema contains an unsupported keyword"));
    }
    let types = check_types(
        map.get("type")
            .ok_or_else(|| schema_error("Every schema node requires a type"))?,
    )?;
    if depth == 1 && (types.len() != 1 || !types.contains("object")) {
        return Err(schema_error("Expected only the object type at the root"));
    }
    if map.get("description").is_some_and(|v| !v.is_string()) {
        return Err(schema_error("Expected a string description"));
    }
    if let Some(values) = map.get("enum") {
        if values.as_array().is_none_or(Vec::is_empty) {
            return Err(schema_error("Expected a nonempty enum array"));
        }
    }
    let child_depth = depth.saturating_add(1);
    if types.contains("object") {
        check_object(map, child_depth)?;
    } else if ["properties", "required", "additionalProperties"]
        .iter()
        .any(|key| map.contains_key(*key))
    {
        return Err(schema_error("Object keywords require the object type"));
    }
    match (types.contains("array"), map.get("items")) {
        (true, Some(items)) => check(items, child_depth)?,
        (true, None) => return Err(schema_error("The array type requires an items schema")),
        (false, Some(_)) => return Err(schema_error("The items keyword requires the array type")),
        (false, None) => {}
    }
    Ok(())
}

fn check_object(map: &Map<String, Value>, child_depth: usize) -> Result<(), Fault> {
    let properties = map
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| schema_error("Expected an object of property schemas"))?;
    if map.get("additionalProperties").and_then(Value::as_bool) != Some(false) {
        return Err(schema_error("Expected additionalProperties to be false"));
    }
    let required = map
        .get("required")
        .and_then(Value::as_array)
        .ok_or_else(|| schema_error("Expected an array of required property names"))?;
    let mut seen = BTreeSet::new();
    for entry in required {
        let name = entry
            .as_str()
            .ok_or_else(|| schema_error("Expected a string in required"))?;
        if !properties.contains_key(name) || !seen.insert(name) {
            return Err(schema_error(
                "Expected each property exactly once in required",
            ));
        }
    }
    if seen.len() != properties.len() {
        return Err(schema_error("Every property must be required"));
    }
    for child in properties.values() {
        check(child, child_depth)?;
    }
    Ok(())
}

fn matches_type(name: &str, value: &Value) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn mismatch(path: &str, expected: &str) -> Fault {
    let place = if path.trim().is_empty() {
        "response"
    } else {
        path
    };
    Fault::new(
        Kind::Mismatch,
        place,
        &format!("Expected {expected}"),
        "Correct the response to match the schema",
    )
}

fn field_path(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.into()
    } else {
        format!("{path}.{name}")
    }
}

fn validate(schema: &Value, value: &Value, path: &str) -> Result<(), Fault> {
    let names = schema
        .get("type")
        .ok_or_else(|| schema_error("A type is required"))?;
    if !type_names(names).any(|name| matches_type(name, value)) {
        let expected = type_names(names).collect::<Vec<_>>().join(" or ");
        return Err(mismatch(path, &expected));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
        if !allowed.contains(value) {
            return Err(mismatch(path, "a member of the enum"));
        }
    }
    if schema.get("const").is_some_and(|fixed| fixed != value) {
        return Err(mismatch(path, "the const specified by the schema"));
    }
    if let Some(object) = value.as_object() {
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .ok_or_else(|| schema_error("An object requires properties"))?;
        for (name, rule) in properties {
            let child_path = field_path(path, name);
            let child = object
                .get(name)
                .ok_or_else(|| mismatch(&child_path, "a required property"))?;
            validate(rule, child, &child_path)?;
        }
        // All required keys are present, so a larger object has an unknown key.
        if object.len() != properties.len() {
            return Err(mismatch(path, "only the declared object properties"));
        }
    }
    if let Some(array) = value.as_array() {
        let items = schema
            .get("items")
            .ok_or_else(|| schema_error("An array requires items"))?;
        for (i, child) in array.iter().enumerate() {
            validate(items, child, &format!("{path}[{i}]"))?;
        }
    }
    Ok(())
}
