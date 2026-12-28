use serde_json::Value;
use std::collections::HashSet;
use zodchi_contract::{Event, FailureKind as K, Usage};

#[derive(Default)]
pub(super) struct Response {
    pub(super) usage: Usage,
    pub(super) evidence: bool,
    init: Option<String>,
    assistants: Vec<String>,
    seen: HashSet<String>,
}

pub(super) enum Step {
    Progress(Event),
    Done(String, Vec<String>),
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn nonempty(value: &str) -> bool {
    !value.trim().is_empty()
}

fn delta(row: &Value) -> Option<usize> {
    if string(row, "type") != Some("stream_event") {
        return None;
    }
    let event = row.get("event")?;
    if string(event, "type") != Some("content_block_delta") {
        return None;
    }
    let delta = event.get("delta")?;
    let field = match string(delta, "type")? {
        "text_delta" => "text",
        "input_json_delta" => "partial_json",
        _ => return None,
    };
    let text = string(delta, field)?;
    (!text.is_empty()).then_some(text.len())
}

fn denial(row: &Value, result: bool) -> Option<K> {
    match row.get("api_error_status").and_then(Value::as_u64) {
        Some(401 | 403) => return Some(K::Auth),
        Some(429) => return Some(K::Limited),
        _ => {}
    }
    if string(row, "type") == Some("rate_limit_event")
        && row.get("rate_limit_info").and_then(|v| string(v, "status")) == Some("rejected")
    {
        return Some(K::Limited);
    }
    if result {
        if string(row, "stop_reason") == Some("refusal")
            || row.get("refusal").is_some_and(|v| !v.is_null())
        {
            return Some(K::Safety);
        }
        if row.get("is_error").and_then(Value::as_bool) == Some(true)
            || row
                .get("subtype")
                .is_some_and(|v| v.as_str() != Some("success"))
        {
            return Some(K::Refused);
        }
    }
    None
}

fn counter(value: Option<&Value>, invalid: &mut bool) -> Option<u64> {
    let value = value?;
    let count = value.as_u64();
    if count.is_none() {
        *invalid = true;
    }
    count
}

impl Response {
    pub(super) fn known_usage(&self) -> Option<Usage> {
        (self.usage != Usage::default()).then_some(self.usage)
    }

    fn read_usage(&mut self, row: &Value) -> Result<(), K> {
        let Some(usage) = row.get("usage") else {
            return Ok(());
        };
        let usage = usage.as_object().ok_or(K::Protocol)?;
        let details = usage.get("output_tokens_details");
        let mut invalid = details.is_some_and(|v| !v.is_object());
        let split = usage.get("cache_creation").filter(|v| !v.is_null());
        invalid |= split.is_some_and(|v| !v.is_object());
        // Preserve valid counters even if another counter is corrupt.
        self.usage = Usage {
            input: counter(usage.get("input_tokens"), &mut invalid),
            output: counter(usage.get("output_tokens"), &mut invalid),
            cached: counter(usage.get("cache_read_input_tokens"), &mut invalid),
            cache_write: counter(usage.get("cache_creation_input_tokens"), &mut invalid),
            write_5m: counter(
                split.and_then(|v| v.get("ephemeral_5m_input_tokens")),
                &mut invalid,
            ),
            write_1h: counter(
                split.and_then(|v| v.get("ephemeral_1h_input_tokens")),
                &mut invalid,
            ),
            reasoning: counter(details.and_then(|v| v.get("thinking_tokens")), &mut invalid),
        };
        self.evidence |= self.known_usage().is_some();
        if invalid {
            Err(K::Protocol)
        } else {
            Ok(())
        }
    }

    fn remember_model(&mut self, row: &Value) {
        match string(row, "type") {
            Some("system") if string(row, "subtype") == Some("init") => {
                self.init = string(row, "model")
                    .filter(|s| nonempty(s))
                    .map(String::from);
            }
            Some("assistant") => {
                if let Some(model) = row
                    .get("message")
                    .and_then(|v| string(v, "model"))
                    .filter(|s| nonempty(s))
                {
                    if self.seen.insert(model.to_owned()) {
                        self.assistants.push(model.to_owned());
                    }
                }
            }
            _ => {}
        }
    }

    fn models(&mut self, row: &Value) -> Vec<String> {
        if let Some(map) = row.get("modelUsage").and_then(Value::as_object) {
            let mut names: Vec<_> = map.keys().filter(|s| nonempty(s)).cloned().collect();
            if !names.is_empty() {
                names.sort_unstable();
                return names;
            }
        }
        if self.assistants.is_empty() {
            self.init.take().into_iter().collect()
        } else {
            std::mem::take(&mut self.assistants)
        }
    }

    pub(super) fn accept(&mut self, mut row: Value, schema: bool) -> Result<Step, K> {
        let result = string(&row, "type") == Some("result");
        let piece = delta(&row);
        self.evidence |= piece.is_some();
        if result {
            let diagnostic = row.get("is_error").and_then(Value::as_bool) == Some(true);
            self.evidence |= !diagnostic && string(&row, "result").is_some_and(nonempty);
            self.evidence |= row.get("structured_output").is_some_and(Value::is_object);
            self.read_usage(&row)?;
        }
        if let Some(kind) = denial(&row, result) {
            return Err(kind);
        }
        if !result {
            self.remember_model(&row);
            return Ok(Step::Progress(piece.map_or(Event::Alive, Event::Piece)));
        }
        let text = if schema {
            let output = row
                .get_mut("structured_output")
                .filter(|v| v.is_object())
                .ok_or(K::Protocol)?;
            output.sort_all_objects();
            serde_json::to_string(output).map_err(|_| K::Protocol)?
        } else {
            string(&row, "result")
                .filter(|s| nonempty(s))
                .ok_or(K::Protocol)?
                .to_owned()
        };
        Ok(Step::Done(text, self.models(&row)))
    }
}
