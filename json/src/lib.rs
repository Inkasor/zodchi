//! Strict JSON: no duplicate keys, no unknown fields, every refusal names the place.
use serde_json::{Map, Value};
use std::{collections::HashSet, fmt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub place: String,
    pub reason: String,
    pub next: String,
}

impl Fault {
    pub fn new(place: &str, reason: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            place: place.into(),
            reason: reason.into(),
            next: next.into(),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.place.is_empty() {
            write!(f, "{}: ", self.place)?;
        }
        write!(f, "{}. {}", self.reason, self.next)
    }
}

impl std::error::Error for Fault {}

pub type Result<T> = std::result::Result<T, Fault>;

/// Bytes as lowercase hexadecimal digits, the way every record keeps a digest.
pub fn hex(bytes: &[u8]) -> String {
    use fmt::Write as _;

    let mut text = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        // Formatting into a String cannot fail.
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn members(value: &Value) -> usize {
    match value {
        Value::Object(map) => map
            .values()
            .map(members)
            .fold(map.len(), usize::saturating_add),
        Value::Array(items) => items.iter().map(members).fold(0, usize::saturating_add),
        _ => 0,
    }
}

pub fn parse(text: &str, limit: usize) -> Result<Value> {
    let value = any(text, limit)?;
    Node::root(&value).map()?;
    Ok(value)
}

/// The same strict reading when the root need not be an object.
pub fn any(text: &str, limit: usize) -> Result<Value> {
    if text.len() > limit {
        return Err(Fault::new(
            "",
            format!("The text exceeds {limit} bytes"),
            "Shorten the text",
        ));
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|e| Fault::new("", e.to_string(), "Correct the JSON syntax"))?;
    // A duplicate loses at least one member when decoded into a map.
    let (mut quoted, mut escaped, mut count) = (false, false, 0usize);
    for byte in text.bytes() {
        if escaped {
            escaped = false;
        } else if quoted && byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            quoted = !quoted;
        } else if !quoted && byte == b':' {
            count = count.saturating_add(1);
        }
    }
    if members(&value) != count {
        return Err(Fault::new("", "Duplicate JSON key", "Keep each key once"));
    }
    Ok(value)
}

pub fn slug(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// How the reason about an unknown field goes on; the fields that are known follow.
pub const UNKNOWN: &str = "one of the fields";

pub struct Node<'a> {
    pub value: &'a Value,
    pub place: String,
}

impl<'a> Node<'a> {
    pub fn root(value: &'a Value) -> Self {
        Self {
            value,
            place: String::new(),
        }
    }

    pub fn bad(&self, expected: &str) -> Fault {
        Fault::new(
            &self.place,
            format!("Expected {expected}"),
            "Correct the value",
        )
    }

    pub fn key(&self, key: &str) -> Self {
        let place = if self.place.is_empty() {
            key.into()
        } else {
            format!("{}.{key}", self.place)
        };
        Self {
            value: self.value.get(key).unwrap_or(&Value::Null),
            place,
        }
    }

    pub fn has(&self, key: &str) -> bool {
        self.value.get(key).is_some()
    }

    pub fn map(&self) -> Result<&'a Map<String, Value>> {
        self.value
            .as_object()
            .filter(|m| m.len() <= 1024)
            .ok_or_else(|| self.bad("an object with at most 1024 members"))
    }

    pub fn fields(&self, required: &str, optional: &str) -> Result<()> {
        let map = self.map()?;
        for key in map.keys() {
            if !required
                .split_whitespace()
                .chain(optional.split_whitespace())
                .any(|k| k == key)
            {
                let known = [required, optional].join(" ");
                return Err(self.key(key).bad(&format!("{UNKNOWN} {}", known.trim())));
            }
        }
        for key in required.split_whitespace() {
            if !map.contains_key(key) {
                return Err(self.key(key).bad("a required field"));
            }
        }
        Ok(())
    }

    pub fn items(&self) -> Result<Vec<Self>> {
        let items = self
            .value
            .as_array()
            .filter(|a| a.len() <= 4096)
            .ok_or_else(|| self.bad("an array with at most 4096 items"))?;
        Ok(items
            .iter()
            .enumerate()
            .map(|(i, value)| Self {
                value,
                place: format!("{}[{i}]", self.place),
            })
            .collect())
    }

    pub fn text(&self) -> Result<&'a str> {
        self.value
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| self.bad("a nonblank string"))
    }

    pub fn optional(&self, key: &str) -> Result<Option<String>> {
        self.has(key)
            .then(|| self.key(key).text().map(str::to_owned))
            .transpose()
    }

    pub fn number(&self, min: u64, max: u64) -> Result<u64> {
        self.value
            .as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| self.bad(&format!("an integer from {min} to {max}")))
    }

    pub fn strings(&self, valid: impl Fn(&str) -> bool) -> Result<Vec<String>> {
        let mut seen = HashSet::new();
        self.items()?
            .into_iter()
            .map(|item| {
                let s = item.text()?;
                if !valid(s) || !seen.insert(s) {
                    return Err(item.bad("a valid, distinct name"));
                }
                Ok(s.to_owned())
            })
            .collect()
    }
}
