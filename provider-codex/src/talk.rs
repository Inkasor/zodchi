use crate::{failure, Wire};
use serde_json::{json, Map, Number, Value};
use std::{
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use zodchi_contract::{Event, Failure, FailureKind as K, Parts, Spent, Usage};

pub(super) const MAX_LINE: usize = 33_554_432;
const MAX_TOTAL: usize = 268_435_456;

// Reason and next step of a protocol failure; no text of the request or the server.
type Fault = (&'static str, &'static str);
const BUDGET: Fault = (
    "The Codex conversation used up its total byte budget",
    "Use fewer or smaller reference images and check whether the turn already spent money before asking again",
);
const FRAME: Fault = (
    "A Codex frame exceeds the size limit of one message",
    "Use smaller images or ask for a shorter answer",
);
const JSON: Fault = (
    "A Codex frame is not valid JSON",
    "Check the version of the Codex app-server",
);

const STARTUP: Fault = (
    "The Codex app-server closed during startup before any paid turn was submitted",
    "Check that the host allows the official Codex client to initialize its own writable profile",
);
const BASE: &str = "You answer one request of the lead agent of a project. Work only from the material in the request, do exactly what it asks and ask no follow-up questions.";
const WEB: &str = "You answer one request of the lead agent of a project. Work from the material in the request and from web search where it is needed, do exactly what it asks and ask no follow-up questions.";

pub(super) struct Link<W> {
    wire: W,
    line: usize,
    left: usize,
    id: u64,
}

impl<W> Link<W> {
    pub(super) fn new(wire: W, line: usize, total: usize) -> Self {
        Self {
            wire,
            line: line.min(MAX_LINE),
            left: total.min(MAX_TOTAL),
            id: 0,
        }
    }
}

struct Frame(Vec<u8>);

impl Write for Frame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_LINE.saturating_sub(self.0.len()) {
            return Err(io::Error::other("Codex frame limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Exchange<'a, W> {
    link: &'a mut Link<W>,
    cancel: &'a AtomicBool,
    pub(super) note: &'a mut dyn FnMut(Event),
    started: Instant,
    timeout: Duration,
    pub(super) place: &'static str,
    code: Option<Number>,
    pub(super) spent: Spent,
    image: bool,
    pub(super) payload: usize,
    pub(super) previous: Option<Usage>,
    pub(super) current: Usage,
    fault: Option<Fault>,
}

impl<'a, W: Wire> Exchange<'a, W> {
    pub(super) fn new(
        link: &'a mut Link<W>,
        cancel: &'a AtomicBool,
        note: &'a mut dyn FnMut(Event),
        started: Instant,
        timeout: Duration,
        previous: Option<Usage>,
        image: bool,
    ) -> Self {
        Self {
            link,
            cancel,
            note,
            started,
            timeout,
            place: "Codex conversation settings",
            code: None,
            spent: Spent::No,
            previous,
            image,
            payload: 0,
            current: Usage::default(),
            fault: None,
        }
    }

    pub(super) fn check(&self) -> Result<(), K> {
        if self.cancel.load(Ordering::SeqCst) {
            Err(K::Cancelled)
        } else if self.started.elapsed() >= self.timeout {
            Err(K::Timeout)
        } else {
            Ok(())
        }
    }

    pub(super) fn failure(&self, kind: K) -> Failure {
        let mut result = failure(kind, self.place);
        result.spent = self.spent;
        if self.current != Usage::default() {
            result.usage = Some(self.usage());
        }
        let applied = match kind {
            K::Protocol => self.fault,
            K::Closed => self.fault.filter(|fault| *fault == STARTUP),
            _ => None,
        };
        if let Some((reason, next)) = applied {
            result.reason = reason.into();
            result.next = next.into();
        }
        if let Some(code) = &self.code {
            result.reason.push_str(&format!(" (RPC code {code})"));
        }
        result
    }

    fn send(&mut self, value: &Value, turn: bool) -> Result<(), K> {
        self.check()?;
        let mut frame = Frame(Vec::new());
        serde_json::to_writer(&mut frame, value).map_err(|_| K::Protocol)?;
        frame.write_all(b"\n").map_err(|_| K::Protocol)?;
        self.check()?;
        if turn {
            self.spent = Spent::Unknown;
        }
        let sent = self.link.wire.send(&frame.0);
        if turn && sent.is_ok() {
            (self.note)(Event::Sent);
        }
        self.check()?;
        sent.map_err(|_| K::Closed)
    }

    fn read(&mut self) -> Result<Value, K> {
        loop {
            self.check()?;
            let cap = self.link.line.saturating_add(self.payload).min(MAX_LINE);
            let limit = cap.min(self.link.left);
            let over = if self.link.left < cap { BUDGET } else { FRAME };
            if limit == 0 {
                self.fault = Some(over);
                return Err(K::Protocol);
            }
            let read = self.link.wire.line(limit);
            self.check()?;
            let bytes = match read {
                Ok(line) => line.ok_or(K::Closed)?,
                // A tick of a silent program: only the clock and the cancel were due.
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    self.fault = Some(over);
                    return Err(K::Protocol);
                }
                Err(_) => return Err(K::Closed),
            };
            if bytes.len() > limit {
                self.fault = Some(over);
                return Err(K::Protocol);
            }
            self.link.left = self.link.left.saturating_sub(bytes.len());
            let text = std::str::from_utf8(&bytes).map_err(|_| {
                self.fault = Some(JSON);
                K::Protocol
            })?;
            if text.trim().is_empty() {
                continue;
            }
            let frame = zodchi_json::parse(text, limit).map_err(|_| {
                self.fault = Some(JSON);
                K::Protocol
            })?;
            if bytes.len() > self.link.line {
                // Kept only if one of the checks below refuses the long frame.
                self.fault = Some(FRAME);
                let item = frame.pointer("/params/item").ok_or(K::Protocol)?;
                let payload = match (string(&frame, "method"), string(item, "type")) {
                    (Some("item/completed"), Some("imageGeneration"))
                        if item["fileId"].is_null() =>
                    {
                        string(item, "result").map_or(0, str::len)
                    }
                    (Some("item/started" | "item/completed"), Some("userMessage")) => item
                        ["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|x| x["type"] == "image")
                        .filter_map(|x| string(x, "url"))
                        .map(str::len)
                        .sum(),
                    _ => 0,
                };
                if payload > self.payload || bytes.len().saturating_sub(payload) > self.link.line {
                    return Err(K::Protocol);
                }
                self.fault = None;
            }
            self.check()?;
            return Ok(frame);
        }
    }

    // Server requests share the stream but never consume a client request id.
    fn receive(&mut self, waiting: Option<u64>) -> Result<Value, K> {
        loop {
            let mut frame = self.read()?;
            if let Some(method) = frame.get("method") {
                let method = method.as_str().ok_or(K::Protocol)?;
                if self.spent != Spent::No {
                    (self.note)(Event::Alive);
                    self.check()?;
                }
                if let Some(id) = frame.get("id").filter(|id| !id.is_null()) {
                    self.send(&denial(method, id), false)?;
                } else if waiting.is_none() {
                    return Ok(frame);
                } else if self.image && matches!(method, "item/completed" | "turn/completed") {
                    // Before the start reply we cannot establish ownership.
                    return Err(K::Protocol);
                }
                continue;
            }

            let id = frame.get("id").and_then(Value::as_u64).ok_or(K::Protocol)?;
            if waiting != Some(id) {
                return Err(K::Protocol);
            }
            if let Some(error) = frame.get("error").filter(|error| !error.is_null()) {
                self.code = error.get("code").and_then(Value::as_number).cloned();
                return Err(classify(error)
                    .or_else(|| error.get("data").and_then(classify))
                    .unwrap_or(K::Refused));
            }
            let result = frame.get_mut("result").ok_or(K::Protocol)?.take();
            if !result.is_object() {
                return Err(K::Protocol);
            }
            return Ok(result);
        }
    }

    pub(super) fn call(&mut self, method: &'static str, params: Value) -> Result<Value, K> {
        self.place = method;
        self.check()?;
        let id = self.link.id.checked_add(1).ok_or(K::Protocol)?;
        self.link.id = id;
        let mut frame = Map::new();
        frame.insert("id".into(), id.into());
        frame.insert("method".into(), method.into());
        frame.insert("params".into(), params);
        self.send(&Value::Object(frame), method == "turn/start")?;
        self.receive(Some(id))
    }

    pub(super) fn notification(&mut self) -> Result<Value, K> {
        self.place = "Codex turn notifications";
        self.receive(None)
    }

    fn persistent(&mut self, model: &str) -> Result<(), K> {
        let mut cursors = Vec::<String>::new();
        for _ in 0..8 {
            let mut params = Map::new();
            params.insert("limit".into(), 100.into());
            params.insert("includeHidden".into(), true.into());
            if let Some(cursor) = cursors.last() {
                params.insert("cursor".into(), cursor.as_str().into());
            }
            let page = self.call("model/list", Value::Object(params))?;
            let rows = page
                .get("data")
                .and_then(Value::as_array)
                .ok_or(K::Protocol)?;
            if let Some(row) = rows.iter().find(|row| string(row, "model") == Some(model)) {
                let supported = row
                    .get("supportedReasoningEfforts")
                    .and_then(Value::as_array)
                    .is_some_and(|efforts| {
                        efforts
                            .iter()
                            .any(|effort| string(effort, "reasoningEffort") == Some("persistent"))
                    });
                return if supported {
                    Ok(())
                } else {
                    Err(K::Unsupported)
                };
            }
            let Some(cursor) = nonempty(&page, "nextCursor") else {
                break;
            };
            if cursors.iter().any(|old| old == cursor) {
                break;
            }
            cursors.push(cursor.to_owned());
        }
        Err(K::Unsupported)
    }

    fn config(&mut self, cwd: &str, window: usize) -> Result<Value, K> {
        let result = self.call("config/read", json!({"cwd": cwd}))?;
        let config = result
            .get("config")
            .and_then(Value::as_object)
            .ok_or(K::Protocol)?;
        let mut disabled = Map::new();
        if let Some(servers) = config.get("mcp_servers") {
            for name in servers.as_object().ok_or(K::Protocol)?.keys() {
                if name.is_empty()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                {
                    return Err(K::Unsupported);
                }
                disabled.insert(format!("mcp_servers.{name}.enabled"), false.into());
            }
        }
        disabled.insert("model_context_window".into(), window.into());
        Ok(Value::Object(disabled))
    }

    pub(super) fn open(
        &mut self,
        parts: &Parts,
        cwd: &str,
        window: usize,
    ) -> Result<(String, Option<bool>), K> {
        let mut hello = json!({"clientInfo": {
            "name": "zodchi",
            "version": env!("CARGO_PKG_VERSION")
        }});
        if let (true, Some(fields)) = (self.image, hello.as_object_mut()) {
            // The start echo repeats the reference images; the completed items are still needed.
            fields.insert(
                "capabilities".into(),
                json!({"optOutNotificationMethods": ["item/started"]}),
            );
        }
        let initialized = self.call("initialize", hello);
        if matches!(initialized, Err(K::Closed)) {
            self.fault = Some(STARTUP);
        }
        initialized?;
        self.send(&json!({"method": "initialized", "params": {}}), false)?;
        if parts.effort.as_deref() == Some("persistent") {
            self.persistent(&parts.model)?;
        }
        let config = self.config(cwd, window)?;
        let mut params = Map::new();
        params.insert("model".into(), parts.model.as_str().into());
        params.insert("cwd".into(), cwd.into());
        params.insert("approvalPolicy".into(), "never".into());
        params.insert("sandbox".into(), "read-only".into());
        params.insert("ephemeral".into(), true.into());
        params.insert("serviceName".into(), "zodchi".into());
        params.insert("config".into(), config);
        let instructions = if parts.web { WEB } else { BASE };
        params.insert("baseInstructions".into(), instructions.into());
        if !parts.instructions.is_empty() {
            params.insert(
                "developerInstructions".into(),
                parts.instructions.as_str().into(),
            );
        }
        if parts.fast {
            params.insert("serviceTier".into(), "fast".into());
        }
        let result = self.call("thread/start", Value::Object(params))?;
        let thread = result
            .get("thread")
            .and_then(|thread| nonempty(thread, "id"))
            .ok_or(K::Protocol)?;
        let fast = match result.get("serviceTier") {
            None | Some(Value::Null) => None,
            Some(Value::String(tier)) => Some(matches!(tier.as_str(), "fast" | "priority")),
            Some(_) => return Err(K::Protocol),
        };
        if string(&result, "approvalPolicy") != Some("never")
            || result.get("sandbox").and_then(|v| string(v, "type")) != Some("readOnly")
            || string(&result, "model") != Some(parts.model.as_str())
            || (parts.fast && fast != Some(true))
        {
            return Err(K::Unsupported);
        }
        Ok((thread.to_owned(), fast))
    }
}

pub(super) fn string<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name)?.as_str()
}

pub(super) fn nonempty<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    string(value, name).filter(|text| !text.is_empty())
}

pub(super) fn classify(error: &Value) -> Option<K> {
    const SAFETY: &str = "This content was flagged for possible cybersecurity risk.";
    if string(error, "message").is_some_and(|text| text.trim_start().starts_with(SAFETY)) {
        return Some(K::Safety);
    }
    let info = error.get("codexErrorInfo")?;
    let has = |name: &str| info.as_str() == Some(name) || info.get(name).is_some();
    if has("usageLimitExceeded") || has("rateLimitExceeded") || has("sessionBudgetExceeded") {
        Some(K::Limited)
    } else if has("unauthorized") {
        Some(K::Auth)
    } else {
        None
    }
}

fn denial(method: &str, id: &Value) -> Value {
    let result = match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({"decision": "decline"})
        }
        "item/permissions/requestApproval" => json!({"permissions": {}}),
        "mcpServer/elicitation/request" => json!({"action": "decline"}),
        "item/tool/requestUserInput" => json!({"answers": {}}),
        "item/tool/call" => json!({"contentItems": [], "success": false}),
        "applyPatchApproval" | "execCommandApproval" => json!({"decision": "denied"}),
        _ => {
            return json!({
                "id": id,
                "error": {"code": -32601, "message": "not supported"}
            });
        }
    };
    json!({"id": id, "result": result})
}
