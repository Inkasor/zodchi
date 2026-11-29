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

pub enum Error {
    OutOfSlice(&'static str),
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

struct Gateway<W> {
    home: String,
    stdout: W,
    pending: Vec<Turn>,
}

struct Turn {
    thread_id: Option<Value>,
    schema: bool,
    failed: bool,
    release: Option<String>,
    due: Instant,
}

enum Input {
    Line(Vec<u8>),
    Eof(Vec<u8>),
}

pub fn run() -> Result<(), Error> {
    let (send, input) = mpsc::channel();
    thread::spawn(move || {
        if let Err(error) = read_input(io::stdin().lock(), &send) {
            let _ = send.send(Err(error));
        }
    });
    let mut gateway = Gateway {
        home: env::var("CODEX_HOME").unwrap_or_default(),
        stdout: io::stdout().lock(),
        pending: Vec::new(),
    };
    loop {
        let next = gateway
            .pending
            .iter()
            .enumerate()
            .map(|(index, turn)| (index, turn.due))
            .min_by_key(|&(_, due)| due);
        let received = match next {
            Some((_, due)) => input.recv_timeout(due.saturating_duration_since(Instant::now())),
            None => input.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(Ok(Input::Line(line))) => gateway.request(&line)?,
            Ok(Ok(Input::Eof(last_line))) => {
                if !last_line.is_empty() {
                    gateway.request(&last_line)?;
                }
                return gateway.close();
            }
            Ok(Err(error)) => return Err(error.into()),
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("stdin reader disconnected before EOF").into());
            }
            Err(RecvTimeoutError::Timeout) => {
                let mut turn = gateway.pending.remove(next.expect("timer deadline").0);
                if gateway.released(&turn) {
                    gateway.finish(&turn)?;
                } else {
                    turn.due = Instant::now() + RELEASE_POLL;
                    gateway.pending.push(turn);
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

    fn request(&mut self, line: &[u8]) -> Result<(), Error> {
        let Ok(mut msg) = serde_json::from_str::<Value>(&String::from_utf8_lossy(line)) else {
            return Ok(());
        };
        let Some(id) = msg.get_mut("id").filter(|id| !id.is_null()) else {
            return Ok(());
        };
        let id = id.take();
        let params = &msg["params"];
        let method = msg.get("method");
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
            Some("account/login/start") => {
                self.reject_marker("fake-login-mode")?;
                return Err(Error::OutOfSlice("account/login/start"));
            }
            Some("account/login/cancel") => {
                self.reject_marker("fake-slow-cancel")?;
                return Err(Error::OutOfSlice("account/login/cancel"));
            }
            Some("account/logout") => return Err(Error::OutOfSlice("account/logout")),
            Some("config/read") => json!({"config": {}}),
            Some("thread/start") => {
                let instructions = &params["developerInstructions"];
                if truthy(instructions)
                    && instructions
                        .as_str()
                        .is_none_or(|s| s.contains("image job"))
                {
                    return Err(Error::OutOfSlice("image thread"));
                }
                json!({"thread": {"id": "thread-1"}, "sandbox": "read-only", "approvalPolicy": "never", "instructionSources": []})
            }
            Some("mcpServerStatus/list") => json!({"data": [], "nextCursor": null}),
            Some("turn/start") => {
                self.send(json!({"id": id, "result": {"turn": {"id": "turn-1"}}}))?;
                return self.start(params);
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

    fn start(&mut self, params: &Value) -> Result<(), Error> {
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
            "pid": pid, "at": timestamp(), "prompt": prompt, "schema": schema, "image": false,
        })))?;
        let mut release = None;
        if let Some(key) = hold_key(&prompt) {
            let name = format!("fake-entered-{key}");
            let tmp = self.file(&format!(".{name}.{pid}.tmp"));
            fs::write(&tmp, pid.to_string())?;
            fs::rename(tmp, self.file(&name))?;
            release = Some(format!("fake-release-{key}"));
        }

        let delay = if release.is_some() {
            RELEASE_POLL
        } else {
            TURN_DELAY
        };
        let turn = Turn {
            thread_id: params.get("threadId").cloned(),
            schema,
            failed: prompt.contains("FAIL"),
            release,
            due: Instant::now() + delay,
        };
        if turn.release.is_some() && self.released(&turn) {
            self.finish(&turn)?;
        } else {
            self.pending.push(turn);
        }
        Ok(())
    }

    fn released(&self, turn: &Turn) -> bool {
        turn.release
            .as_ref()
            .is_none_or(|name| self.file(name).exists())
    }

    fn finish(&mut self, turn: &Turn) -> io::Result<()> {
        let mut params = json!({});
        if let Some(id) = &turn.thread_id {
            params["threadId"] = id.clone();
        }
        if turn.failed {
            params["turn"] =
                json!({"id": "turn-1", "status": "failed", "error": {"message": "boom"}});
        } else {
            let text = if turn.schema {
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
            };
            let mut item = params.clone();
            item["item"] = json!({"id": "msg-1", "type": "agentMessage", "text": text});
            self.send(json!({"method": "item/completed", "params": item}))?;
            params["turn"] = json!({"id": "turn-1", "status": "completed", "durationMs": 5});
        }
        self.send(json!({"method": "turn/completed", "params": params}))
    }

    fn append(&self, name: &str, data: &str) -> io::Result<()> {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file(name))?
            .write_all(data.as_bytes())
    }

    fn reject_marker(&self, name: &'static str) -> Result<(), Error> {
        if self.file(name).exists() {
            return Err(Error::OutOfSlice(name));
        }
        Ok(())
    }

    fn close(&self) -> Result<(), Error> {
        self.reject_marker("fake-slow-exit")?;
        self.append("fake-exited", &format!("{}\n", process::id()))?;
        Ok(())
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
