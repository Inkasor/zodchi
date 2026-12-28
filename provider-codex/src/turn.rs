use crate::{
    talk::{classify, nonempty, string, Exchange, MAX_LINE},
    Wire,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{Map, Value};
use std::{collections::HashSet, time::Instant};
use zodchi_contract::{Answer, Event, FailureKind as K, Format, Request, Spent, Usage};

fn artifact(item: &Value, limit: usize) -> Result<zodchi_contract::Artifact, K> {
    use zodchi_contract::Artifact;
    if nonempty(item, "id").is_none_or(|id| id.trim().is_empty())
        || item["status"] != "completed"
        || !item["failure"].is_null()
    {
        return Err(K::Image);
    }
    if !item["fileId"].is_null() {
        return Artifact::reference(string(item, "fileId").ok_or(K::Image)?).map_err(|_| K::Image);
    }
    let data = nonempty(item, "result").ok_or(K::Image)?;
    if data.len() > base64::encoded_len(limit.min(MAX_LINE), true).ok_or(K::Image)? {
        return Err(K::Image);
    }
    Artifact::inline(STANDARD.decode(data).map_err(|_| K::Image)?, limit).map_err(|_| K::Image)
}

fn input_item(kind: &str, field: &str, content: String) -> Value {
    let mut item = Map::new();
    item.insert("type".into(), kind.into());
    item.insert(field.into(), Value::String(content));
    Value::Object(item)
}

fn matches_id(params: &Value, key: &str, expected: &str) -> bool {
    params
        .get(key)
        .is_none_or(|value| value.as_str() == Some(expected))
}

// A real answer may pause for a while; a model that cannot close its JSON prints blanks forever.
const BLANKS: usize = 65_536;

// Blank characters at the end of the stream after this piece.
fn blanks(before: usize, piece: &str) -> usize {
    let tail = piece
        .chars()
        .rev()
        .take_while(|c| c.is_whitespace())
        .count();
    if tail == piece.chars().count() {
        before.saturating_add(tail)
    } else {
        tail
    }
}

impl<W: Wire> Exchange<'_, W> {
    fn params(&self, request: &Request, thread: &str) -> Result<Value, K> {
        self.check()?;
        let parts = request.parts();
        let prompt = request.prompt();
        let mut remaining = MAX_LINE.checked_sub(prompt.len()).ok_or(K::Protocol)?;
        let mut input = vec![input_item("text", "text", prompt)];
        for image in &parts.images {
            self.check()?;
            let mime = match image.format() {
                Format::Png => "image/png",
                Format::Jpeg => "image/jpeg",
                Format::Webp => "image/webp",
            };
            let mut url = format!("data:{mime};base64,");
            let length = base64::encoded_len(image.bytes().len(), true).ok_or(K::Protocol)?;
            remaining = remaining
                .checked_sub(url.len())
                .and_then(|left| left.checked_sub(length))
                .ok_or(K::Protocol)?;
            STANDARD.encode_string(image.bytes(), &mut url);
            input.push(input_item("image", "url", url));
        }
        let mut params = Map::new();
        params.insert("threadId".into(), thread.into());
        params.insert("model".into(), parts.model.as_str().into());
        params.insert("input".into(), Value::Array(input));
        if let Some(effort) = &parts.effort {
            params.insert("effort".into(), effort.as_str().into());
        }
        if let Some(schema) = &parts.schema {
            self.check()?;
            let value = zodchi_json::parse(schema.text(), remaining).map_err(|_| K::Protocol)?;
            params.insert("outputSchema".into(), value);
        }
        Ok(Value::Object(params))
    }

    pub(super) fn total(&self) -> Usage {
        self.current
    }

    pub(super) fn usage(&self) -> Usage {
        let now = self.current;
        let Some(old) = self.previous else {
            return now;
        };
        let difference = |new: Option<u64>, previous: Option<u64>| new?.checked_sub(previous?);
        Usage {
            input: difference(now.input, old.input),
            output: difference(now.output, old.output),
            cached: difference(now.cached, old.cached),
            cache_write: difference(now.cache_write, old.cache_write),
            write_5m: None,
            write_1h: None,
            reasoning: difference(now.reasoning, old.reasoning),
        }
    }

    fn update(&mut self, params: &Value) {
        let Some(total) = params.get("tokenUsage").and_then(|v| v.get("total")) else {
            return;
        };
        let current = &mut self.current;
        for (name, slot) in [
            ("inputTokens", &mut current.input),
            ("outputTokens", &mut current.output),
            ("cachedInputTokens", &mut current.cached),
            ("cacheWriteInputTokens", &mut current.cache_write),
            ("reasoningOutputTokens", &mut current.reasoning),
        ] {
            if let Some(number) = total.get(name).and_then(Value::as_u64) {
                *slot = Some(number);
                self.spent = Spent::Yes;
            }
        }
    }

    pub(super) fn turn(
        &mut self,
        request: &Request,
        thread: &str,
        fast: Option<bool>,
    ) -> Result<Answer, K> {
        let params = self.params(request, thread)?;
        if request.generates_image() {
            // Budget inline output and echoed references separately from envelope text.
            let echoed = params
                .get("input")
                .ok_or(K::Protocol)?
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|i| string(i, "url"))
                .map(str::len)
                .sum();
            self.payload = base64::encoded_len(request.image_limit().min(MAX_LINE), true)
                .ok_or(K::Protocol)?
                .max(echoed);
        }
        let result = self.call("turn/start", params)?;
        let id = result
            .get("turn")
            .and_then(|turn| nonempty(turn, "id"))
            .ok_or(K::Protocol)?
            .to_owned();
        let accepted = Instant::now();
        (self.note)(Event::Accepted);
        self.check()?;

        let generating = request.generates_image();
        let mut output = None;
        let mut started = None;
        let mut text = String::new();
        let mut models = vec![request.parts().model.clone()];
        let mut seen = HashSet::from([request.parts().model.clone()]);
        let mut last_error = K::Refused;
        let mut blank = 0;
        loop {
            let frame = self.notification()?;
            let method = string(&frame, "method").ok_or(K::Protocol)?;
            if generating {
                let p = frame.get("params").ok_or(K::Protocol)?;
                if !matches_id(p, "threadId", thread)
                    || !matches_id(p, "turnId", &id)
                    || (method.starts_with("item/")
                        && (p["threadId"] != thread || p["turnId"] != id))
                    || (matches!(method, "turn/started" | "turn/completed")
                        && (p["threadId"] != thread
                            || p.get("turn").and_then(|v| string(v, "id")) != Some(id.as_str())))
                {
                    return Err(K::Protocol);
                }
                if matches!(method, "item/started" | "item/completed") {
                    match string(&p["item"], "type") {
                        Some("imageGeneration") if method == "item/started" => {
                            let item_id = nonempty(&p["item"], "id").ok_or(K::Protocol)?;
                            if started.is_some() || output.is_some() {
                                return Err(K::Protocol);
                            }
                            started = Some(item_id.to_owned());
                        }
                        Some("imageGeneration") => {
                            self.spent = Spent::Yes;
                            if output.is_some()
                                || started
                                    .as_deref()
                                    .is_some_and(|s| Some(s) != string(&p["item"], "id"))
                            {
                                return Err(K::Protocol);
                            }
                            output = Some(artifact(&p["item"], request.image_limit())?);
                        }
                        Some("userMessage" | "reasoning" | "agentMessage") => {}
                        _ => return Err(K::Protocol),
                    }
                }
            }
            let Some(params) = frame.get("params") else {
                continue;
            };
            if !matches_id(params, "threadId", thread) || !matches_id(params, "turnId", &id) {
                continue;
            }
            match string(&frame, "method") {
                Some("item/agentMessage/delta") => {
                    if let Some(delta) = string(params, "delta") {
                        if !delta.is_empty() {
                            self.spent = Spent::Yes;
                        }
                        (self.note)(Event::Piece(delta.chars().count()));
                        blank = blanks(blank, delta);
                        if blank > BLANKS {
                            self.place = "Codex answer that turned into endless blanks";
                            return Err(K::Protocol);
                        }
                    }
                }
                Some("item/completed") => {
                    let Some(item) = params.get("item") else {
                        continue;
                    };
                    if string(item, "type") == Some("agentMessage") {
                        if let Some(content) = nonempty(item, "text") {
                            self.spent = Spent::Yes;
                            if !generating && string(item, "phase") != Some("commentary") {
                                text.clear();
                                text.push_str(content);
                            }
                        }
                    }
                }
                Some("model/rerouted") => {
                    if let Some(model) = nonempty(params, "toModel") {
                        if seen.insert(model.to_owned()) {
                            models.push(model.to_owned());
                        }
                    }
                }
                Some("thread/tokenUsage/updated") => self.update(params),
                Some("error") => {
                    if params.get("willRetry").and_then(Value::as_bool) != Some(true) {
                        if let Some(error) = params.get("error").filter(|v| !v.is_null()) {
                            last_error = classify(error).unwrap_or(K::Refused);
                        }
                    }
                }
                Some("turn/completed") => {
                    let Some(turn) = params.get("turn") else {
                        continue;
                    };
                    if string(turn, "id") != Some(id.as_str()) {
                        continue;
                    }
                    let elapsed = accepted.elapsed();
                    self.check()?;
                    let status = string(turn, "status").ok_or(K::Protocol)?;
                    if status == "interrupted" {
                        return Err(K::Interrupted);
                    }
                    if let Some(error) = turn.get("error").filter(|v| !v.is_null()) {
                        return Err(classify(error).unwrap_or(K::Refused));
                    }
                    if status != "completed" {
                        return Err(last_error);
                    }
                    self.spent = Spent::Yes;
                    if generating && output.is_none() || !generating && text.is_empty() {
                        return Err(K::Protocol);
                    }
                    return Ok(Answer {
                        artifact: output,
                        text,
                        models,
                        usage: self.usage(),
                        fast,
                        elapsed,
                    });
                }
                _ => {}
            }
        }
    }
}
