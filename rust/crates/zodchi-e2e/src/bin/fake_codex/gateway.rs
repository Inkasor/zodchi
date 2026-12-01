use serde_json::{json, Value};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
    process,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TURN_DELAY: Duration = Duration::from_millis(10);
const RELEASE_POLL: Duration = Duration::from_millis(25);
const LOGIN_DELAY: Duration = Duration::from_millis(300);
const CANCEL_DELAY: Duration = Duration::from_secs(1);
const EXIT_DELAY: Duration = Duration::from_millis(1500);
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJ";

struct Gateway<W> {
    home: String,
    stdout: W,
    pending: Vec<Pending>,
    image_thread: bool,
    reject_auth_at: Option<String>,
    deletion_process: bool,
}

struct Turn {
    thread_id: Option<Value>,
    schema: bool,
    failed: bool,
}

enum Action {
    Send(Value),
    CompleteLogin(String),
    FinishTurn(Turn),
}

struct Pending {
    due: Instant,
    release: Option<String>,
    action: Action,
}

enum Input {
    Line(Vec<u8>),
    Eof(Vec<u8>),
}

pub fn run() -> io::Result<()> {
    let (send, input) = mpsc::channel();
    thread::spawn(move || {
        if let Err(error) = read_input(io::stdin().lock(), &send) {
            let _ = send.send(Err(error));
        }
    });
    let home = env::var("CODEX_HOME").unwrap_or_default();
    let reject_auth_at = match fs::read_to_string(join_home(&home, "fake-auth-rpc-fault")) {
        Ok(method) if matches!(method.as_str(), "account/read" | "thread/start") => Some(method),
        Ok(_) => return Err(io::Error::other("unknown auth RPC fixture method")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let mut gateway = Gateway {
        home,
        reject_auth_at,
        stdout: io::stdout().lock(),
        pending: Vec::new(),
        image_thread: false,
        deletion_process: false,
    };
    let mut close_at = None;
    loop {
        let next = gateway
            .pending
            .iter()
            .enumerate()
            .map(|(index, pending)| (index, pending.due))
            .min_by_key(|&(_, due)| due);
        let received = match (close_at, next) {
            (Some(exit), next) => {
                // During slow close the Node fixture still runs timers due before exit.
                let due = next.map_or(exit, |(_, due)| due.min(exit));
                thread::sleep(due.saturating_duration_since(Instant::now()));
                if due == exit {
                    return gateway.exit();
                }
                Err(RecvTimeoutError::Timeout)
            }
            (None, Some((_, due))) => {
                input.recv_timeout(due.saturating_duration_since(Instant::now()))
            }
            (None, None) => input.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(Ok(Input::Line(line))) => gateway.request(&line)?,
            Ok(Ok(Input::Eof(last_line))) => {
                if !last_line.is_empty() {
                    gateway.request(&last_line)?;
                }
                if gateway.deletion_process || !gateway.file("fake-slow-exit").exists() {
                    return gateway.exit();
                }
                gateway.append("fake-closing", &format!("{}\n", process::id()))?;
                close_at = Some(Instant::now() + EXIT_DELAY);
            }
            Ok(Err(error)) => return Err(error),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("stdin reader disconnected before EOF"));
            }
            Err(RecvTimeoutError::Timeout) => {
                let mut pending = gateway.pending.remove(next.expect("timer deadline").0);
                if pending
                    .release
                    .as_ref()
                    .is_none_or(|name| gateway.file(name).exists())
                {
                    gateway.execute(pending.action)?;
                } else {
                    pending.due = Instant::now() + RELEASE_POLL;
                    gateway.pending.push(pending);
                }
            }
        }
    }
}

// Keep stdin independent of timers. Like readline, accept LF, CRLF, and a final unterminated line.
fn read_input(mut input: impl Read, send: &Sender<io::Result<Input>>) -> io::Result<()> {
    let mut buf = [0; 8192];
    let mut line = Vec::new();
    let mut after_cr = false;
    loop {
        let read = input.read(&mut buf)?;
        if read == 0 {
            let _ = send.send(Ok(Input::Eof(line)));
            return Ok(());
        }
        for &byte in &buf[..read] {
            if (byte == b'\r' || byte == b'\n') && !(after_cr && byte == b'\n') {
                if send
                    .send(Ok(Input::Line(std::mem::take(&mut line))))
                    .is_err()
                {
                    return Ok(());
                }
            } else if byte != b'\n' {
                line.push(byte);
            }
            after_cr = byte == b'\r';
        }
    }
}

impl<W: Write> Gateway<W> {
    fn file(&self, name: &str) -> PathBuf {
        PathBuf::from(join_home(&self.home, name))
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        write_message(&mut self.stdout, &message)?;
        self.stdout.write_all(b"\n")?;
        self.stdout.flush()
    }

    fn request(&mut self, line: &[u8]) -> io::Result<()> {
        let Ok(mut msg) = serde_json::from_str::<Value>(&String::from_utf8_lossy(line)) else {
            return Ok(());
        };
        let Some(id) = msg.get_mut("id").filter(|id| !id.is_null()) else {
            return Ok(());
        };
        let id = id.take();
        let params = &msg["params"];
        let method = msg.get("method");
        if method.and_then(Value::as_str) == Some("thread/delete") {
            self.deletion_process = true;
            let thread_id = params["threadId"].as_str().unwrap_or("");
            self.append(
                "fake-thread-deletions.jsonl",
                &format!(
                    "{}\n",
                    json!({"method": "thread/delete", "threadId": thread_id})
                ),
            )?;
            let mut state = self.thread_state()?;
            if self.file("fake-thread-delete-error").exists() {
                return self.send(json!({"id": id, "error": {"code": -32603, "message": "fixture deletion failed"}}));
            }
            if self.file("fake-thread-delete-unknown").exists() {
                return self.send(
                    json!({"id": id, "error": {"code": -32601, "message": "unknown method"}}),
                );
            }
            if state[thread_id] != "live" {
                return self.send(json!({"id": id, "error": {"code": -32600,
                    "message": format!("no rollout found for thread id {thread_id}")}}));
            }
            state[thread_id] = json!("deleted");
            fs::write(self.file("fake-thread-state.json"), state.to_string())?;
            return self.send(json!({"id": id, "result": {}}));
        }
        if method.and_then(Value::as_str) == Some("thread/resume") {
            let thread_id = params["threadId"].as_str().unwrap_or("");
            if self.thread_state()?[thread_id] == "deleted" {
                return self.send(json!({"id": id, "error": {"code": -32600,
                    "message": format!("no rollout found for thread id {thread_id}")}}));
            }
        }
        if let Some(fault) = self.reject_auth_at.as_deref() {
            let method = method.and_then(Value::as_str).unwrap_or("");
            let response = match method {
                denied if denied == fault || denied == "thread/start" => {
                    json!({"id": id, "error": {
                        "code": -32000, "message": "Expired private-token-fixture",
                        "data": {"codexErrorInfo": "unauthorized"}
                    }})
                }
                "initialize" => json!({"id": id, "result": {}}),
                "account/read" => json!({"id": id, "result": {"account": {"type": "chatgpt"}}}),
                "account/rateLimits/read" => {
                    json!({"id": id, "result": {"ordinaryUsageAllowed": true}})
                }
                "config/read" => json!({"id": id, "result": {"config": {}}}),
                other => {
                    json!({"id": id, "error": {"code": -32601, "message": format!("Unexpected fixture method {other}")}})
                }
            };
            return self.send(response);
        }
        if let Some(
            verb @ ("thread/start" | "thread/resume" | "thread/archive" | "thread/unarchive"),
        ) = method.and_then(Value::as_str)
        {
            let thread_id = params["threadId"].as_str().unwrap_or("thread-1");
            let path = self.file("fake-thread-events.jsonl");
            let mut archived = false;
            match fs::read_to_string(&path) {
                Ok(contents) => {
                    for row in contents
                        .lines()
                        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    {
                        if row["threadId"] == thread_id {
                            match row["method"].as_str() {
                                Some("thread/archive") => archived = true,
                                Some("thread/unarchive") => archived = false,
                                _ => {}
                            }
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            if matches!(verb, "thread/archive" | "thread/unarchive") || path.exists() {
                self.append(
                    "fake-thread-events.jsonl",
                    &format!("{}\n", json!({"method": verb, "threadId": thread_id})),
                )?;
            }
            if verb == "thread/resume" && archived {
                return self.send(json!({"id": id, "error": {"code": -32600,
                    "message": format!("session {thread_id} is archived. Run `codex unarchive {thread_id}` to unarchive it first.")}}));
            }
        }
        let result = match method.and_then(Value::as_str) {
            Some("initialize") => json!({}),
            Some("account/read") => {
                if self.file("fake-account-error").exists() {
                    let auth_path = join_home(&self.home, "auth.json");
                    self.send(json!({"id": id, "error": {"code": -32000,
                        "message": format!("cannot read {auth_path}: permission denied")}}))?;
                    return Ok(());
                }
                let account = if self.file("fake-auth.json").exists() {
                    json!({
                        "type": "chatgpt",
                        "email": concat!("tester", "@", "example.org"),
                        "planType": "plus",
                    })
                } else {
                    Value::Null
                };
                json!({"account": account})
            }
            Some("account/rateLimits/read") => json!({"ordinaryUsageAllowed": true,
                "rateLimits": {"primary": {"usedPercent": 1}, "credits": {"hasCredits": false, "balance": "0"}}}),
            Some("account/login/start") => return self.start_login(id),
            Some("account/login/cancel") => {
                let login_id = &params["loginId"];
                let login_id = if truthy(login_id) {
                    js_string(login_id)
                } else {
                    String::new()
                };
                self.publish("fake-login-cancelled", &login_id)?;
                if self.file("fake-slow-cancel").exists() {
                    return self.schedule(
                        CANCEL_DELAY,
                        None,
                        Action::Send(json!({"id": id, "result": {}})),
                    );
                }
                json!({})
            }
            Some("account/logout") => {
                let _ = fs::remove_file(self.file("fake-auth.json"));
                json!({})
            }
            Some("config/read") => json!({"config": {}}),
            Some("thread/start") | Some("thread/resume")
                if method.and_then(Value::as_str) == Some("thread/start")
                    || params["threadId"].is_string() =>
            {
                let instructions = &params["developerInstructions"];
                self.image_thread =
                    truthy(instructions) && js_string(instructions).contains("image job");
                if method.and_then(Value::as_str) == Some("thread/start")
                    && params["ephemeral"] != true
                {
                    let mut state = self.thread_state()?;
                    state[params["threadId"].as_str().unwrap_or("thread-1")] = json!("live");
                    fs::write(self.file("fake-thread-state.json"), state.to_string())?;
                }
                json!({"thread": {"id": params["threadId"].as_str().unwrap_or("thread-1")}, "sandbox": "read-only", "approvalPolicy": "never", "instructionSources": []})
            }
            Some("thread/archive") => json!({}),
            Some("thread/unarchive") => json!({"thread": {"id": params["threadId"]}}),
            Some("mcpServerStatus/list") => json!({"data": [], "nextCursor": null}),
            Some("turn/start") => {
                self.send(json!({"id": id, "result": {"turn": {"id": "turn-1"}}}))?;
                return self.start_turn(params);
            }
            _ => {
                let method = method.map_or_else(|| "undefined".into(), js_string);
                self.send(json!({"id": id, "error": {"code": -32601,
                    "message": format!("fake codex: no {method}")}}))?;
                return Ok(());
            }
        };
        self.send(json!({"id": id, "result": result}))?;
        Ok(())
    }

    fn thread_state(&self) -> io::Result<Value> {
        match fs::read(self.file("fake-thread-state.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(json!({})),
            Err(error) => Err(error),
        }
    }

    fn start_login(&mut self, id: Value) -> io::Result<()> {
        let login_id = format!("login-{}", process::id());
        let reply = json!({"id": id, "result": {
            "type": "chatgptDeviceCode",
            "loginId": login_id,
            "verificationUrl": "https://example.invalid/device",
            "userCode": "ABCD-1234",
        }});
        let mode = fs::read(self.file("fake-login-mode")).unwrap_or_default();
        let mode = String::from_utf8_lossy(&mode);
        let mode = mode.trim_matches(js_whitespace);
        self.publish("fake-login-started", &login_id)?;
        match mode {
            "held" => self.schedule(
                RELEASE_POLL,
                Some("fake-login-release".into()),
                Action::Send(reply),
            ),
            "early" => {
                self.complete_login(&login_id)?;
                self.send(reply)
            }
            "never" => self.send(reply),
            _ => {
                self.send(reply)?;
                self.schedule(LOGIN_DELAY, None, Action::CompleteLogin(login_id))
            }
        }
    }

    fn complete_login(&mut self, login_id: &str) -> io::Result<()> {
        fs::write(self.file("fake-auth.json"), "{}")?;
        self.send(json!({"method": "account/login/completed", "params": {
            "loginId": login_id, "success": true, "error": null,
        }}))
    }

    fn start_turn(&mut self, params: &Value) -> io::Result<()> {
        let input = &params["input"];
        let prompt = if truthy(input) {
            let parts = input
                .as_array()
                .ok_or_else(|| io::Error::other("expected an input array"))?;
            parts
                .iter()
                .map(|part| {
                    let text = &part["text"];
                    if truthy(text) {
                        js_string(text)
                    } else {
                        String::new()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            String::new()
        };
        let pid = process::id();
        let schema = truthy(&params["outputSchema"]);
        self.append("fake-turns.jsonl", &format!("{}\n", json!({
            "pid": pid, "at": timestamp(), "prompt": prompt, "schema": schema, "image": self.image_thread,
        })))?;
        let action = Action::FinishTurn(Turn {
            thread_id: params.get("threadId").cloned(),
            schema,
            failed: prompt.contains("FAIL"),
        });
        if let Some(key) = hold_key(&prompt) {
            self.publish(&format!("fake-entered-{key}"), &pid.to_string())?;
            self.schedule(RELEASE_POLL, Some(format!("fake-release-{key}")), action)
        } else {
            self.schedule(TURN_DELAY, None, action)
        }
    }

    fn schedule(
        &mut self,
        delay: Duration,
        release: Option<String>,
        action: Action,
    ) -> io::Result<()> {
        if release
            .as_ref()
            .is_some_and(|name| self.file(name).exists())
        {
            return self.execute(action);
        }
        self.pending.push(Pending {
            due: Instant::now() + delay,
            release,
            action,
        });
        Ok(())
    }

    fn execute(&mut self, action: Action) -> io::Result<()> {
        match action {
            Action::Send(message) => self.send(message),
            Action::CompleteLogin(login_id) => self.complete_login(&login_id),
            Action::FinishTurn(turn) => self.finish_turn(&turn),
        }
    }

    fn finish_turn(&mut self, turn: &Turn) -> io::Result<()> {
        let mut params = json!({});
        if let Some(id) = &turn.thread_id {
            params["threadId"] = id.clone();
        }
        if turn.failed {
            params["turn"] =
                json!({"id": "turn-1", "status": "failed", "error": {"message": "boom"}});
        } else {
            let mut item = params.clone();
            // A later thread/start can change the mode while this turn is waiting.
            item["item"] = if self.image_thread {
                json!({
                    "id": "img-1", "type": "imageGeneration", "status": "completed",
                    "result": PNG_BASE64, "revisedPrompt": "a dot", "generationId": "gen-1",
                })
            } else {
                json!({"id": "msg-1", "type": "agentMessage", "text": self.answer(turn.schema)?})
            };
            self.send(json!({"method": "item/completed", "params": item}))?;
            params["turn"] = json!({"id": "turn-1", "status": "completed", "durationMs": 5});
        }
        self.send(json!({"method": "turn/completed", "params": params}))
    }

    fn answer(&self, schema: bool) -> io::Result<String> {
        Ok(if schema {
            let answer = self.file("fake-answer.json");
            if answer.exists() {
                String::from_utf8_lossy(&fs::read(answer)?)
                    .trim_matches(js_whitespace)
                    .to_owned()
            } else {
                json!({"codexHome": self.home}).to_string()
            }
        } else {
            format!("CODEX_HOME={}", self.home)
        })
    }

    fn publish(&self, name: &str, value: &str) -> io::Result<()> {
        let tmp = self.file(&format!(".{name}.{}.tmp", process::id()));
        fs::write(&tmp, value)?;
        fs::rename(tmp, self.file(name))
    }

    fn append(&self, name: &str, data: &str) -> io::Result<()> {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file(name))?
            .write_all(data.as_bytes())
    }

    fn exit(&self) -> io::Result<()> {
        if self.reject_auth_at.is_some() || self.deletion_process {
            return Ok(());
        }
        self.append("fake-exited", &format!("{}\n", process::id()))
    }
}

fn hold_key(prompt: &str) -> Option<&str> {
    prompt.match_indices("HOLD:").find_map(|(start, prefix)| {
        let rest = &prompt[start + prefix.len()..];
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(rest.len());
        (end != 0).then(|| &rest[..end])
    })
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

// The echoed ID and threadId can contain numbers anywhere inside a JSON value.
fn write_message(out: &mut impl Write, value: &Value) -> io::Result<()> {
    match value {
        Value::Number(number) => out.write_all(js_number(number).as_bytes())?,
        Value::Array(items) => {
            out.write_all(b"[")?;
            for (i, item) in items.iter().enumerate() {
                if i != 0 {
                    out.write_all(b",")?;
                }
                write_message(out, item)?;
            }
            out.write_all(b"]")?;
        }
        Value::Object(fields) => {
            out.write_all(b"{")?;
            // JSON.stringify visits array-index keys first, then other keys in insertion order.
            let mut entries: Vec<_> = fields.iter().collect();
            entries.sort_by_key(|(key, _)| {
                key.parse::<u32>()
                    .ok()
                    .filter(|&index| index != u32::MAX && index.to_string() == key.as_str())
                    .unwrap_or(u32::MAX)
            });
            for (i, (key, value)) in entries.into_iter().enumerate() {
                if i != 0 {
                    out.write_all(b",")?;
                }
                serde_json::to_writer(&mut *out, key)?;
                out.write_all(b":")?;
                write_message(out, value)?;
            }
            out.write_all(b"}")?;
        }
        _ => serde_json::to_writer(out, value)?,
    }
    Ok(())
}

fn js_number(number: &serde_json::Number) -> String {
    let n = number.as_f64().expect("finite JSON number");
    if n == 0.0 {
        "0".into()
    } else if n.abs() >= 1e21 {
        format!("{n:e}").replace('e', "e+")
    } else if n.abs() < 1e-6 {
        format!("{n:e}")
    } else {
        n.to_string()
    }
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::Number(n) => js_number(n),
        _ => value.to_string(),
    }
}

fn js_whitespace(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' |
        '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

// Node path.join normalizes lexically. In particular, neither the error message nor the
// marker paths depend on resolving symlinks or on a skipped component actually existing.
fn join_home(home: &str, name: &str) -> String {
    let sep = std::path::MAIN_SEPARATOR;
    let joined = if home.is_empty() {
        name.to_owned()
    } else {
        format!("{home}{sep}{name}")
    };
    let is_sep = |c| c == sep || (cfg!(windows) && c == '/');
    let (prefix, tail) = if cfg!(windows) {
        windows_prefix(&joined)
    } else {
        (String::new(), joined.as_str())
    };
    let rooted = tail.starts_with(is_sep);
    let mut parts = Vec::new();
    for part in tail.split(is_sep) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if rooted => {}
            _ => parts.push(part),
        }
    }
    let root = if rooted {
        sep.to_string()
    } else {
        String::new()
    };
    format!("{prefix}{root}{}", parts.join(&sep.to_string()))
}

fn windows_prefix(path: &str) -> (String, &str) {
    let is_sep = |c| c == '/' || c == '\\';
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return (path[..2].to_owned(), &path[2..]);
    }
    if path.starts_with(is_sep) && path[1..].starts_with(is_sep) && !path[2..].starts_with(is_sep) {
        if let Some((server, tail)) = path[2..].split_once(is_sep) {
            let tail = tail.trim_start_matches(is_sep);
            let share_end = tail.find(is_sep).unwrap_or(tail.len());
            if share_end != 0 {
                return (
                    format!(r"\\{server}\{}", &tail[..share_end]),
                    &tail[share_end..],
                );
            }
        }
    }
    (String::new(), path)
}

fn timestamp() -> String {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("fixture clock before 1970");
    let secs = elapsed.as_secs();
    // Convert Unix days to the Gregorian calendar by counting 400-year eras from March.
    let days = secs / 86_400 + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let march_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * march_month + 2) / 5 + 1;
    let month = (march_month + 2) % 12 + 1;
    let year = era * 400 + year_of_era + if month <= 2 { 1 } else { 0 };
    let (hour, minute, second) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:03}Z",
        elapsed.subsec_millis()
    )
}
