//! One-shot expert call through `codex app-server`, spoken to as JSON-RPC lines over stdio.
//! The thread is ephemeral and read-only in an empty working directory, without shell, tools, MCP or approvals.

use base64::Engine;
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

const CLIENT: &str = "zodchi-gateway";
const LINE_LIMIT: usize = 32 << 20;
const TOTAL_LIMIT: usize = 256 << 20;
const IMAGE_LIMIT: u64 = 64 << 20;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_TIMEOUT_MIN: f64 = 1440.0;
const GRACE: Duration = Duration::from_secs(2);
const INVALID: &str = "codex: invalid frame";
const SAFETY: &str = "This content was flagged for possible cybersecurity risk.";
const LIMIT_CODES: [&str; 3] = [
    "usageLimitExceeded",
    "rateLimitExceeded",
    "sessionBudgetExceeded",
];
const NOTICES: [&str; 5] = [
    "item/completed",
    "thread/tokenUsage/updated",
    "turn/completed",
    "error",
    "model/rerouted",
];
const SETTINGS: [&str; 6] = [
    r#"approval_policy="never""#,
    r#"sandbox_mode="read-only""#,
    r#"forced_login_method="chatgpt""#,
    r#"model_provider="openai""#,
    "notify=[]",
    "project_doc_max_bytes=0",
];
const DISABLED: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "apps",
    "hooks",
    "multi_agent",
    "goals",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "remote_plugin",
    "memories",
    "plugins",
    "skill_search",
    "sleep_tool",
    "in_app_browser",
    "in_app_local_automation",
    "guardian_approval",
    "mentions_v2",
    "image_generation",
    "shell_snapshot",
    "skill_mcp_dependency_install",
    "plugin_discovery_prefetch",
    "context_management",
];
const IMAGE_FEATURES: [&str; 2] = ["image_generation", "code_mode_host"];
const ENV_KEEP: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "PATHEXT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "CODEX_HOME",
];
const INSTRUCTIONS: &str = "You answer one request of the lead agent of a project. Work only from the material in the request, do exactly what it asks and ask no follow-up questions.";
const WEB_INSTRUCTIONS: &str = "You answer one request of the lead agent of a project. Work from the material in the request and from web search where it is needed, do exactly what it asks and ask no follow-up questions.";
const IMAGE_INSTRUCTIONS: &str = "Make the requested image once with the image generation tool, following the request as written. Attached images are references. After the image is made, reply with an empty message.";

#[derive(Debug, PartialEq)]
enum Frame {
    Response {
        id: u64,
        reply: Result<Value, Value>,
    },
    Request {
        id: Value,
        method: String,
    },
    Notice {
        method: String,
        params: Value,
    },
}

#[derive(Debug, PartialEq)]
enum Event {
    Frame(Frame),
    End(&'static str),
}

struct Done {
    thread: String,
    turn: String,
    model: String,
    elapsed_ms: Option<u64>,
}

pub fn call(dir: &Path, request: &Value) -> crate::Res<Value> {
    let role = request
        .get("role")
        .filter(|role| role.is_object())
        .ok_or("codex: role missing")?;
    if !request["resume"].is_null() {
        return Err("codex: resume unsupported".into());
    }
    let model = role["model"]
        .as_str()
        .filter(|model| !model.is_empty())
        .ok_or("codex: model missing")?;
    let prompt = request["prompt"].as_str().ok_or("codex: prompt missing")?;
    let schema = role.get("outputSchema").cloned().unwrap_or(Value::Null);
    let input = turn_input(dir, prompt, &request["images"])?;
    let cwd = dir.join("codex-cwd");
    let cwd = fs::create_dir_all(&cwd)
        .and_then(|()| std::path::absolute(&cwd))
        .map_err(|_| "codex: cannot prepare cwd")?;
    let limit = timeout(role)?;
    let mut session = Session::start(&binary()?, &cwd, role, limit)?;
    let done = session.converse(role, model, &cwd, input, &schema)?;
    session.clean = true;
    let notes = std::mem::take(&mut session.notes);
    drop(session);
    let (text, tokens, models) = outcome(&notes, &done);
    let data = if role["kind"] == "image" {
        let items = mine(&notes, "item/completed", &done)
            .map(|params| &params["item"])
            .filter(|item| item["type"] == "imageGeneration");
        save_images(dir, items)?
    } else if text.trim().is_empty() {
        return Err("codex: empty answer".into());
    } else {
        super::schema::answer(&text, &schema)?
    };
    let mut result = json!({ "text": text, "data": data, "turns": [receipt(&notes, &done)] });
    if role["kind"] == "image" {
        result["images"] = result["data"]["images"].clone();
    }
    Ok(json!({
        "result": result,
        "tokens": tokens,
        "actualModels": models
    }))
}

struct Session {
    child: Child,
    input: Option<Sender<Vec<u8>>>,
    events: Receiver<Event>,
    deadline: Instant,
    next: u64,
    notes: Vec<(String, Value)>,
    clean: bool,
}

impl Session {
    fn start(bin: &Path, cwd: &Path, role: &Value, timeout: Duration) -> crate::Res<Session> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or("codex: invalid timeout")?;
        let mut command = Command::new(bin);
        command.arg("app-server");
        for setting in settings(role) {
            command.arg("-c").arg(setting);
        }
        command
            .current_dir(cwd)
            .env_clear()
            .envs(
                ENV_KEEP
                    .iter()
                    .filter_map(|k| std::env::var_os(k).map(|v| (*k, v))),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command
            .spawn()
            .map_err(|_| "codex: cannot start the client")?;
        let pipes = (child.stdin.take(), child.stdout.take());
        let (sink, events) = channel();
        let (input, lines) = channel();
        let session = Session {
            child,
            input: Some(input),
            events,
            deadline,
            next: 0,
            notes: Vec::new(),
            clean: false,
        };
        let (Some(stdin), Some(stdout)) = pipes else {
            return Err("codex: client pipes missing".into());
        };
        let writer = sink.clone();
        thread::Builder::new()
            .spawn(move || write_lines(stdin, lines, writer))
            .map_err(|_| "codex: cannot start the writer")?;
        thread::Builder::new()
            .spawn(move || read_frames(stdout, sink, LINE_LIMIT, TOTAL_LIMIT))
            .map_err(|_| "codex: cannot start the reader")?;
        Ok(session)
    }

    fn converse(
        &mut self,
        role: &Value,
        requested: &str,
        cwd: &Path,
        input: Vec<Value>,
        schema: &Value,
    ) -> crate::Res<Done> {
        let info =
            json!({ "clientInfo": { "name": CLIENT, "version": env!("CARGO_PKG_VERSION") } });
        if !self.request("initialize", info)?.is_object() {
            return Err("codex: invalid initialize reply".into());
        }
        self.send(&json!({ "method": "initialized", "params": {} }))?;
        let cwd = cwd.display().to_string();
        let read = self.request("config/read", json!({ "cwd": cwd }))?;
        let mut config = Map::new();
        if let Some(servers) = read["config"]["mcp_servers"].as_object() {
            for name in servers.keys() {
                let plain = name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                if name.is_empty() || !plain {
                    return Err("codex: an MCP server cannot be disabled by name".into());
                }
                config.insert(format!("mcp_servers.{name}.enabled"), Value::Bool(false));
            }
        }
        let image = role["kind"] == "image";
        let extra: Vec<&str> = [
            image.then_some(IMAGE_INSTRUCTIONS),
            role["instructions"].as_str(),
        ]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
        .collect();
        let base = if web_search(role) {
            WEB_INSTRUCTIONS
        } else {
            INSTRUCTIONS
        };
        let mut params = json!({
            "model": requested,
            "cwd": cwd,
            "approvalPolicy": "never",
            "sandbox": "read-only",
            "config": config,
            "baseInstructions": base,
            "ephemeral": true,
            "serviceName": CLIENT
        });
        if !extra.is_empty() {
            params["developerInstructions"] = json!(extra.join("\n\n"));
        }
        let opened = self.request("thread/start", params)?;
        let thread = id_of(&opened["thread"]).ok_or("codex: thread/start without id")?;
        let open_policy = opened
            .get("approvalPolicy")
            .is_some_and(|policy| *policy != "never");
        let writable = matches!(
            opened["sandbox"]["type"].as_str(),
            Some("workspaceWrite" | "dangerFullAccess")
        );
        if open_policy || writable {
            return Err("codex: thread is not read-only".into());
        }
        let observed = opened["model"]
            .as_str()
            .filter(|model| !model.is_empty())
            .map_or_else(|| requested.to_string(), String::from);
        let mut params = json!({ "threadId": thread, "input": input, "model": requested });
        if let Some(effort) = role["effort"].as_str() {
            params["effort"] = json!(effort);
        }
        if !schema.is_null() {
            params["outputSchema"] = schema.clone();
        }
        let started = self.request("turn/start", params)?;
        let accepted = Instant::now();
        let turn = id_of(&started["turn"]).ok_or("codex: turn/start without id")?;
        let mut done = Done {
            thread,
            turn,
            model: observed,
            elapsed_ms: None,
        };
        let ended = self.wait_turn(&done)?;
        done.elapsed_ms = u64::try_from(accepted.elapsed().as_millis()).ok();
        if ended["status"] == "completed" && ended["error"].is_null() {
            return Ok(done);
        }
        if ended["status"] == "interrupted" {
            return Err("codex: turn interrupted".into());
        }
        let error = if ended["error"].is_null() {
            mine(&self.notes, "error", &done)
                .filter(|params| params["willRetry"] != true)
                .last()
                .map_or(Value::Null, |params| params["error"].clone())
        } else {
            ended["error"].clone()
        };
        Err(format!(
            "codex: {}",
            classify(&error).unwrap_or("turn failed")
        ))
    }

    fn wait_turn(&mut self, done: &Done) -> crate::Res<Value> {
        let mut seen = 0;
        loop {
            let found = mine(&self.notes[seen..], "turn/completed", done)
                .find(|params| params["turn"]["id"] == done.turn.as_str());
            if let Some(params) = found {
                return Ok(params["turn"].clone());
            }
            seen = self.notes.len();
            if self.pump()?.is_some() {
                return Err("codex: unexpected response".into());
            }
        }
    }

    fn request(&mut self, method: &str, params: Value) -> crate::Res<Value> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({ "id": id, "method": method, "params": params }))?;
        loop {
            if let Some((got, reply)) = self.pump()? {
                if got != id {
                    return Err(format!("codex: unexpected response to {method}"));
                }
                return reply.map_err(|error| rejected(method, &error));
            }
        }
    }

    fn send(&self, message: &Value) -> crate::Res<()> {
        let mut line = serde_json::to_vec(message).map_err(|_| "codex: cannot encode")?;
        line.push(b'\n');
        self.input
            .as_ref()
            .ok_or("codex: input closed")?
            .send(line)
            .map_err(|_| "codex: write failed".into())
    }

    /// One event within the deadline. Requests of Codex are refused at once, notices are kept.
    fn pump(&mut self) -> crate::Res<Option<(u64, Result<Value, Value>)>> {
        let left = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or("codex: timeout")?;
        match self.events.recv_timeout(left) {
            Err(RecvTimeoutError::Timeout) => Err("codex: timeout".into()),
            Err(RecvTimeoutError::Disconnected) => Err("codex: process exited".into()),
            Ok(Event::End(why)) => Err(why.into()),
            Ok(Event::Frame(Frame::Response { id, reply })) => Ok(Some((id, reply))),
            Ok(Event::Frame(Frame::Request { id, method })) => {
                self.send(&answer(id, &method)).map(|()| None)
            }
            Ok(Event::Frame(Frame::Notice { method, params })) => {
                if NOTICES.contains(&method.as_str()) {
                    self.notes.push((method, params));
                }
                Ok(None)
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.input = None;
        if self.clean {
            let until = Instant::now() + GRACE;
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < until {
                thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_lines(mut stdin: ChildStdin, lines: Receiver<Vec<u8>>, events: Sender<Event>) {
    for line in lines {
        if stdin.write_all(&line).and_then(|()| stdin.flush()).is_err() {
            let _ = events.send(Event::End("codex: write failed"));
            return;
        }
    }
}

fn read_frames(source: impl Read, events: Sender<Event>, line_limit: usize, total_limit: usize) {
    let mut reader = BufReader::new(source);
    let mut total = 0usize;
    loop {
        let event = match line(&mut reader, line_limit) {
            Ok(None) => Event::End("codex: process exited"),
            Ok(Some(bytes)) => {
                total = total.saturating_add(bytes.len() + 1);
                if total > total_limit {
                    Event::End("codex: output limit")
                } else if bytes.iter().all(u8::is_ascii_whitespace) {
                    continue;
                } else {
                    frame(&bytes).map_or(Event::End(INVALID), Event::Frame)
                }
            }
            Err(why) => Event::End(why),
        };
        let end = matches!(event, Event::End(_));
        if events.send(event).is_err() || end {
            return;
        }
    }
}

fn line<R: BufRead>(reader: &mut R, limit: usize) -> Result<Option<Vec<u8>>, &'static str> {
    let mut buf = Vec::new();
    let read = Read::take(&mut *reader, limit as u64 + 1)
        .read_until(b'\n', &mut buf)
        .map_err(|_| "codex: read failed")?;
    if read == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if read > limit {
        return Err("codex: output limit");
    }
    Ok(Some(buf))
}

fn frame(bytes: &[u8]) -> crate::Res<Frame> {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice::<Value>(bytes) else {
        return Err(INVALID.into());
    };
    let id = fields.remove("id").filter(|id| !id.is_null());
    match (id, fields.remove("method")) {
        (Some(id), Some(Value::String(method))) => Ok(Frame::Request { id, method }),
        (None, Some(Value::String(method))) => Ok(Frame::Notice {
            method,
            params: fields.remove("params").unwrap_or(Value::Null),
        }),
        (Some(id), None) => {
            let id = id.as_u64().ok_or(INVALID)?;
            match (fields.remove("result"), fields.remove("error")) {
                (_, Some(error)) if !error.is_null() => Ok(Frame::Response {
                    id,
                    reply: Err(error),
                }),
                (Some(result), _) => Ok(Frame::Response {
                    id,
                    reply: Ok(result),
                }),
                _ => Err(INVALID.into()),
            }
        }
        _ => Err(INVALID.into()),
    }
}

/// The gateway approves nothing and runs no tool for Codex.
fn answer(id: Value, method: &str) -> Value {
    let result = match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({ "decision": "decline" })
        }
        "item/permissions/requestApproval" => json!({ "permissions": {} }),
        "mcpServer/elicitation/request" => json!({ "action": "decline" }),
        "item/tool/requestUserInput" => json!({ "answers": {} }),
        "item/tool/call" => json!({ "contentItems": [], "success": false }),
        "applyPatchApproval" | "execCommandApproval" => json!({ "decision": "denied" }),
        _ => return json!({ "id": id, "error": { "code": -32601, "message": "not supported" } }),
    };
    json!({ "id": id, "result": result })
}

fn classify(error: &Value) -> Option<&'static str> {
    let message = error["message"].as_str().unwrap_or("");
    if message.trim_start().starts_with(SAFETY) {
        return Some("safety_blocked");
    }
    let info = &error["codexErrorInfo"];
    let code = info.as_str().or_else(|| {
        info.as_object()
            .and_then(|object| object.keys().next())
            .map(String::as_str)
    });
    match code {
        Some(code) if LIMIT_CODES.contains(&code) => Some("limited"),
        Some("unauthorized") => Some("auth_required"),
        _ => None,
    }
}

fn rejected(method: &str, error: &Value) -> String {
    match classify(error).or_else(|| classify(&error["data"])) {
        Some(kind) => format!("codex: {kind}"),
        None => format!(
            "codex: {method} rejected ({})",
            error["code"].as_i64().unwrap_or(0)
        ),
    }
}

/// `timeoutMin` is in minutes and may be fractional. The default applies only when it is absent.
fn timeout(role: &Value) -> crate::Res<Duration> {
    let Some(value) = role.get("timeoutMin") else {
        return Ok(DEFAULT_TIMEOUT);
    };
    value
        .as_f64()
        .filter(|minutes| (0.0..=MAX_TIMEOUT_MIN).contains(minutes))
        .map(|minutes| Duration::from_secs_f64(minutes * 60.0))
        .ok_or_else(|| "codex: invalid timeout".into())
}

fn web_search(role: &Value) -> bool {
    role["webSearch"] == true || role["webSearch"] == "live"
}

fn settings(role: &Value) -> Vec<String> {
    let image = role["kind"] == "image";
    let web = if web_search(role) { "live" } else { "disabled" };
    let mut all: Vec<String> = SETTINGS.iter().map(|s| s.to_string()).collect();
    all.push(format!(r#"web_search="{web}""#));
    for feature in DISABLED
        .iter()
        .filter(|f| !(image && IMAGE_FEATURES.contains(*f)))
    {
        all.push(format!("features.{feature}=false"));
    }
    if image {
        all.extend(IMAGE_FEATURES.iter().map(|f| format!("features.{f}=true")));
    }
    all
}

/// Platform packages of the OpenAI npm install. The arm64 one comes first, x64 also runs there.
const NPM_PACKAGES: [(&str, &str); 2] = [
    ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
    ("codex-win32-x64", "x86_64-pc-windows-msvc"),
];
const NPM_SUBDIRS: [&str; 2] = ["bin", "codex"];

fn binary() -> crate::Res<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    locate(
        std::env::var_os("ZODCHI_CODEX_BIN"),
        &path,
        cfg!(windows),
        cfg!(target_arch = "aarch64"),
    )
}

fn locate(
    explicit: Option<std::ffi::OsString>,
    path: &std::ffi::OsStr,
    windows: bool,
    arm64: bool,
) -> crate::Res<PathBuf> {
    if let Some(bin) = explicit {
        let bin = PathBuf::from(bin);
        return if bin.is_absolute() && native(&bin) {
            Ok(bin)
        } else {
            Err("codex: ZODCHI_CODEX_BIN is not an absolute native executable".into())
        };
    }
    let name = if windows { "codex.exe" } else { "codex" };
    let dirs = || std::env::split_paths(path).filter(|dir| dir.is_absolute());
    dirs()
        .map(|dir| dir.join(name))
        .find(|file| native(file))
        .or_else(|| {
            dirs()
                .filter(|_| windows)
                .find_map(|dir| npm_client(&dir, arm64))
        })
        .ok_or_else(|| "codex: no native client on PATH".into())
}

/// The native client of an npm install, found by its fixed layout. The `codex.cmd` wrapper is never opened.
fn npm_client(dir: &Path, arm64: bool) -> Option<PathBuf> {
    if !dir.is_absolute() || !dir.join("codex.cmd").is_file() {
        return None;
    }
    let packages = dir
        .join("node_modules")
        .join("@openai")
        .join("codex")
        .join("node_modules")
        .join("@openai");
    NPM_PACKAGES[usize::from(!arm64)..]
        .iter()
        .flat_map(|(package, triple)| {
            let vendor = packages.join(package).join("vendor").join(triple);
            NPM_SUBDIRS.map(|sub| vendor.join(sub).join("codex.exe"))
        })
        .find(|file| native(file))
}

fn native(path: &Path) -> bool {
    let mut head = [0u8; 2];
    let readable = path.is_file()
        && fs::File::open(path)
            .and_then(|mut file| file.read_exact(&mut head))
            .is_ok();
    if cfg!(windows) {
        readable
            && head == *b"MZ"
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    } else {
        readable && head != *b"#!"
    }
}

fn turn_input(dir: &Path, prompt: &str, images: &Value) -> crate::Res<Vec<Value>> {
    let mut input = vec![json!({ "type": "text", "text": prompt })];
    let list = match images {
        Value::Null => return Ok(input),
        Value::Array(list) => list,
        _ => return Err("codex: invalid images".into()),
    };
    for image in list {
        let index = image["index"]
            .as_u64()
            .ok_or("codex: invalid image index")?;
        let ext = image["ext"]
            .as_str()
            .filter(|ext| ["png", "jpg", "jpeg", "webp", "gif"].contains(ext))
            .ok_or("codex: invalid image type")?;
        let path = std::path::absolute(dir.join(format!("in-{index}.{ext}")))
            .map_err(|_| "codex: invalid image path")?;
        let bytes = fs::read(&path).map_err(|_| "codex: attached image missing")?;
        if image["sha256"].as_str() != Some(crate::store::digest(&bytes).as_str()) {
            return Err("codex: attached image does not match".into());
        }
        input.push(json!({ "type": "localImage", "path": path.display().to_string() }));
    }
    Ok(input)
}

fn id_of(value: &Value) -> Option<String> {
    value["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(String::from)
}

/// A field that is present must name this thread or turn.
fn fits(value: &Value, want: &str) -> bool {
    !matches!(value.as_str(), Some(found) if found != want)
}

fn mine<'a>(
    notes: &'a [(String, Value)],
    method: &'a str,
    done: &'a Done,
) -> impl Iterator<Item = &'a Value> + 'a {
    notes
        .iter()
        .filter(move |(name, params)| {
            name == method
                && fits(&params["threadId"], &done.thread)
                && fits(&params["turnId"], &done.turn)
        })
        .map(|(_, params)| params)
}

fn outcome(notes: &[(String, Value)], done: &Done) -> (String, Value, Vec<String>) {
    let text = mine(notes, "item/completed", done)
        .map(|params| &params["item"])
        .filter(|item| item["type"] == "agentMessage" && item["phase"] != "commentary")
        .filter_map(|item| item["text"].as_str())
        .filter(|text| !text.is_empty())
        .last()
        .unwrap_or_default()
        .to_string();
    let usage = total_usage(notes, done);
    let mut tokens = usage.as_object().cloned().unwrap_or_default();
    for key in [
        "inputTokens",
        "outputTokens",
        "cachedInputTokens",
        "cacheWriteInputTokens",
        "reasoningOutputTokens",
        "totalTokens",
    ] {
        tokens.insert(key.into(), json!(usage[key].as_u64()));
    }
    tokens.insert(
        "cacheCreationInputTokens".into(),
        json!(usage["cacheWriteInputTokens"].as_u64()),
    );
    let tokens = Value::Object(tokens);
    let mut models = vec![done.model.clone()];
    for to in mine(notes, "model/rerouted", done).filter_map(|params| params["toModel"].as_str()) {
        if !to.is_empty() && !models.iter().any(|model| model == to) {
            models.push(to.to_string());
        }
    }
    (text, tokens, models)
}

/// Totals are merged over the updates of the turn, so a field omitted later keeps its earlier value.
fn total_usage(notes: &[(String, Value)], done: &Done) -> Value {
    let mut merged = Map::new();
    for total in mine(notes, "thread/tokenUsage/updated", done)
        .filter_map(|params| params["tokenUsage"]["total"].as_object())
    {
        for (key, value) in total {
            if value.is_u64() || !merged.get(key).is_some_and(Value::is_u64) {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(merged)
}

/// The receipt of a completed turn. What was not observed stays null.
fn receipt(notes: &[(String, Value)], done: &Done) -> Value {
    let updates = mine(notes, "thread/tokenUsage/updated", done).count();
    let usage = total_usage(notes, done);
    let unit = |key: &str| usage[key].as_u64();
    let model = mine(notes, "model/rerouted", done)
        .filter_map(|params| params["toModel"].as_str())
        .filter(|model| !model.is_empty())
        .last();
    json!({
        "turnId": done.turn,
        "model": model,
        "actualEffort": null,
        "elapsedMs": done.elapsed_ms,
        "requestCount": (updates > 0).then_some(updates),
        "inputUnits": unit("inputTokens"),
        "cachedInputUnits": unit("cachedInputTokens"),
        "outputUnits": unit("outputTokens"),
        "reasoningUnits": unit("reasoningOutputTokens"),
        "compactions": null,
        "toolRouterFailures": null,
        "endReason": "completed",
        "providerEndReason": "completed",
        "usageSource": (updates > 0).then_some("thread/tokenUsage/updated"),
        "unitKind": (updates > 0).then_some("tokens")
    })
}

fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 16 {
        None
    } else if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

fn typed(bytes: Vec<u8>) -> Option<(Vec<u8>, &'static str)> {
    let ext = image_type(&bytes)?;
    Some((bytes, ext))
}

fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
            std::env::var_os(home).map(|home| PathBuf::from(home).join(".codex"))
        })
}

/// A saved picture is read only from inside the Codex home.
fn saved_image(item: &Value) -> Option<(Vec<u8>, &'static str)> {
    let home = fs::canonicalize(codex_home()?).ok()?;
    let file =
        fs::canonicalize(item["savedPath"].as_str().filter(|path| !path.is_empty())?).ok()?;
    if file == home || !file.starts_with(&home) || fs::metadata(&file).ok()?.len() > IMAGE_LIMIT {
        return None;
    }
    fs::read(&file).ok().and_then(typed)
}

fn image_bytes(item: &Value) -> Option<(Vec<u8>, &'static str)> {
    item["result"]
        .as_str()
        .filter(|inline| !inline.is_empty())
        .and_then(|inline| {
            base64::engine::general_purpose::STANDARD
                .decode(inline)
                .ok()
        })
        .and_then(typed)
        .or_else(|| saved_image(item))
}

fn save_images<'a>(dir: &Path, items: impl Iterator<Item = &'a Value>) -> crate::Res<Value> {
    let mut saved = Vec::new();
    for item in items {
        if !item["failure"].is_null() || item["status"] == "failed" {
            let why = if item["failure"]["type"] == "usageLimitExceeded" {
                "codex: limited"
            } else {
                "codex: image failed"
            };
            return Err(why.into());
        }
        let (bytes, ext) = match image_bytes(item) {
            Some(image) => image,
            None if item["status"] != "completed" => continue,
            None => return Err("codex: image content unreachable".into()),
        };
        let index = saved.len();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(format!("out-{index}.{ext}")))
            .and_then(|mut file| file.write_all(&bytes))
            .map_err(|_| "codex: cannot save image")?;
        saved.push(json!({
            "index": index,
            "ext": ext,
            "bytes": bytes.len(),
            "sha256": crate::store::digest(&bytes),
            "revisedPrompt": item["revisedPrompt"],
            "generationId": item["generationId"]
        }));
    }
    if saved.is_empty() {
        return Err("codex: no image".into());
    }
    Ok(json!({ "images": saved }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frames_are_typed() {
        assert_eq!(
            frame(br#"{"id":3,"result":{"ok":true}}"#),
            Ok(Frame::Response {
                id: 3,
                reply: Ok(json!({ "ok": true }))
            })
        );
        assert_eq!(
            frame(br#"{"id":4,"result":null,"error":{"code":-32600}}"#),
            Ok(Frame::Response {
                id: 4,
                reply: Err(json!({ "code": -32600 }))
            })
        );
        assert_eq!(
            frame(br#"{"id":"s1","method":"item/tool/call","params":{}}"#),
            Ok(Frame::Request {
                id: json!("s1"),
                method: "item/tool/call".into()
            })
        );
        assert_eq!(
            frame(br#"{"id":null,"method":"turn/completed","params":{"turn":{"id":"t"}}}"#),
            Ok(Frame::Notice {
                method: "turn/completed".into(),
                params: json!({ "turn": { "id": "t" } })
            })
        );
        let bad: [&[u8]; 6] = [
            b"[]",
            b"{",
            br#"{"id":"x","result":1}"#,
            br#"{"id":1}"#,
            br#"{"jsonrpc":"2.0"}"#,
            br#"{"method":5}"#,
        ];
        for bytes in bad {
            assert_eq!(frame(bytes), Err(INVALID.to_string()));
        }
    }

    #[test]
    fn lines_are_bounded() {
        let mut reader = Cursor::new(b"ab\ncd".to_vec());
        assert_eq!(line(&mut reader, 4), Ok(Some(b"ab".to_vec())));
        assert_eq!(line(&mut reader, 4), Ok(Some(b"cd".to_vec())));
        assert_eq!(line(&mut reader, 4), Ok(None));
        let mut reader = Cursor::new(b"abcd\n".to_vec());
        assert_eq!(line(&mut reader, 4), Ok(Some(b"abcd".to_vec())));
        let mut reader = Cursor::new(b"abcdef\n".to_vec());
        assert_eq!(line(&mut reader, 4), Err("codex: output limit"));
    }

    #[test]
    fn reader_delivers_frames_then_ends() {
        let text = [
            r#"{"method":"a","params":{}}"#,
            "\r",
            r#"{"id":1,"result":{}}"#,
            "",
        ]
        .join("\n");
        let (tx, rx) = channel();
        read_frames(Cursor::new(text.into_bytes()), tx, 64, 1024);
        let got: Vec<Event> = rx.iter().collect();
        assert_eq!(
            got,
            vec![
                Event::Frame(Frame::Notice {
                    method: "a".into(),
                    params: json!({})
                }),
                Event::Frame(Frame::Response {
                    id: 1,
                    reply: Ok(json!({}))
                }),
                Event::End("codex: process exited"),
            ]
        );
        let (tx, rx) = channel();
        read_frames(Cursor::new(b"garbage\n".to_vec()), tx, 64, 1024);
        assert_eq!(rx.iter().last(), Some(Event::End(INVALID)));
        let text = [r#"{"method":"a"}"#, r#"{"method":"b"}"#, ""].join("\n");
        let (tx, rx) = channel();
        read_frames(Cursor::new(text.into_bytes()), tx, 64, 20);
        assert_eq!(rx.iter().last(), Some(Event::End("codex: output limit")));
    }

    #[test]
    fn requests_of_codex_are_refused() {
        assert_eq!(
            answer(json!(7), "item/commandExecution/requestApproval"),
            json!({ "id": 7, "result": { "decision": "decline" } })
        );
        assert_eq!(
            answer(json!("x"), "item/tool/call"),
            json!({ "id": "x", "result": { "contentItems": [], "success": false } })
        );
        assert_eq!(answer(json!(8), "anything/else")["error"]["code"], -32601);
    }

    #[test]
    fn errors_carry_no_raw_text() {
        let limited = json!({ "message": "x", "codexErrorInfo": "usageLimitExceeded" });
        assert_eq!(classify(&limited), Some("limited"));
        let auth = json!({ "codexErrorInfo": { "unauthorized": null } });
        assert_eq!(classify(&auth), Some("auth_required"));
        let flagged = json!({ "message": format!(" {SAFETY} more") });
        assert_eq!(classify(&flagged), Some("safety_blocked"));
        assert_eq!(classify(&json!({ "message": "boom" })), None);
        let secret = json!({ "code": -32600, "message": "secret prompt" });
        assert_eq!(
            rejected("turn/start", &secret),
            "codex: turn/start rejected (-32600)"
        );
    }

    #[test]
    fn settings_close_tools() {
        let has = |all: &[String], wanted: &str| all.iter().any(|s| s == wanted);
        let text = settings(&json!({ "kind": "text" }));
        assert!(has(&text, r#"web_search="disabled""#));
        assert!(has(&text, r#"approval_policy="never""#));
        assert!(has(&text, "features.shell_tool=false"));
        assert!(has(&text, "features.image_generation=false"));
        let image = settings(&json!({ "kind": "image", "webSearch": true }));
        assert!(has(&image, r#"web_search="live""#));
        assert!(has(&image, "features.image_generation=true"));
        assert!(!has(&image, "features.image_generation=false"));
    }

    #[test]
    fn timeout_is_in_minutes() {
        let valid = [
            (json!({}), DEFAULT_TIMEOUT),
            (json!({ "timeoutMs": 5 }), DEFAULT_TIMEOUT),
            (json!({ "timeoutMin": 0 }), Duration::ZERO),
            (
                json!({ "timeoutMin": 0.0078125 }),
                Duration::from_micros(468_750),
            ),
            (json!({ "timeoutMin": 1.5 }), Duration::from_secs(90)),
            (json!({ "timeoutMin": 1440 }), Duration::from_secs(86_400)),
        ];
        for (role, want) in valid {
            assert_eq!(timeout(&role), Ok(want));
        }
        let invalid = [
            json!(null),
            json!("5"),
            json!(true),
            json!(-0.001),
            json!(1440.001),
        ];
        for value in invalid {
            assert_eq!(
                timeout(&json!({ "timeoutMin": value })),
                Err("codex: invalid timeout".to_string())
            );
        }
    }

    #[test]
    fn only_image_kind_enables_generation() {
        let enabled = |role: &Value| -> Vec<String> {
            settings(role)
                .into_iter()
                .filter(|s| s.ends_with("=true"))
                .collect()
        };
        let others = [
            json!({}),
            json!({ "kind": null }),
            json!({ "kind": "text", "webSearch": true }),
            json!({ "kind": "Image" }),
            json!({ "kind": ["image"] }),
        ];
        for role in others {
            assert!(enabled(&role).is_empty());
            assert!(settings(&role)
                .iter()
                .any(|s| s == "features.image_generation=false"));
        }
        assert_eq!(
            enabled(&json!({ "kind": "image" })),
            [
                "features.image_generation=true",
                "features.code_mode_host=true"
            ]
        );
    }

    #[test]
    fn outcome_keeps_only_this_turn() {
        let done = Done {
            thread: "th".into(),
            turn: "tu".into(),
            model: "m1".into(),
            elapsed_ms: None,
        };
        let note = |method: &str, params: Value| (method.to_string(), params);
        let notes = vec![
            note(
                "item/completed",
                json!({ "threadId": "th", "turnId": "tu", "item": { "type": "agentMessage", "text": "yes" } }),
            ),
            note(
                "item/completed",
                json!({ "threadId": "th", "turnId": "other", "item": { "type": "agentMessage", "text": "no" } }),
            ),
            note(
                "item/completed",
                json!({ "threadId": "th", "turnId": "tu", "item": { "type": "agentMessage", "phase": "commentary", "text": "draft" } }),
            ),
            note(
                "thread/tokenUsage/updated",
                json!({ "threadId": "th", "turnId": "tu", "tokenUsage": { "total": { "inputTokens": 10, "cachedInputTokens": 4, "outputTokens": 3 } } }),
            ),
            note(
                "model/rerouted",
                json!({ "threadId": "th", "turnId": "tu", "toModel": "m2" }),
            ),
        ];
        let (text, tokens, models) = outcome(&notes, &done);
        assert_eq!(text, "yes");
        assert_eq!(
            tokens,
            json!({
                "inputTokens": 10,
                "outputTokens": 3,
                "cachedInputTokens": 4,
                "cacheWriteInputTokens": null,
                "reasoningOutputTokens": null,
                "totalTokens": null,
                "cacheCreationInputTokens": null
            })
        );
        assert_eq!(models, ["m1", "m2"]);
        let turn = receipt(&notes, &done);
        assert_eq!(turn["turnId"], "tu");
        assert_eq!(turn["model"], "m2");
        assert_eq!(turn["requestCount"], 1);
        assert_eq!(turn["inputUnits"], 10);
        assert_eq!(turn["reasoningUnits"], Value::Null);
    }

    #[test]
    fn attachments_are_checked() {
        let dir = Path::new(".");
        assert_eq!(
            turn_input(dir, "p", &Value::Null).map(|input| input.len()),
            Ok(1)
        );
        let exe = json!([{ "index": 0, "ext": "exe" }]);
        assert_eq!(
            turn_input(dir, "p", &exe),
            Err("codex: invalid image type".to_string())
        );
        assert_eq!(
            turn_input(dir, "p", &json!({})),
            Err("codex: invalid images".to_string())
        );
        let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        png.resize(16, 0);
        assert_eq!(image_type(&png), Some("png"));
        assert_eq!(image_type(&png[..8]), None);
    }

    const X64: (&str, &str) = ("codex-win32-x64", "x86_64-pc-windows-msvc");
    const ARM64: (&str, &str) = ("codex-win32-arm64", "aarch64-pc-windows-msvc");

    fn fixture(tag: &str) -> PathBuf {
        let name = format!("zodchi-codex-{}-{tag}", std::process::id());
        std::path::absolute(std::env::temp_dir().join(name)).unwrap()
    }

    fn put(file: &Path, bytes: &[u8]) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }

    fn npm(dir: &Path, (package, triple): (&str, &str), sub: &str) -> PathBuf {
        put(&dir.join("codex.cmd"), b"not parsed");
        let file = dir
            .join("node_modules/@openai/codex/node_modules/@openai")
            .join(package)
            .join("vendor")
            .join(triple)
            .join(sub)
            .join("codex.exe");
        put(&file, b"MZ fixture");
        file
    }

    #[test]
    fn npm_layouts_are_found() {
        let root = fixture("found");
        for (tag, sub) in [("bin", "bin"), ("sub", "codex")] {
            let dir = root.join(tag);
            let want = npm(&dir, X64, sub);
            assert_eq!(npm_client(&dir, false), Some(want.clone()));
            assert_eq!(npm_client(&dir, true), Some(want));
        }
        for (tag, sub) in [("arm-bin", "bin"), ("arm-sub", "codex")] {
            let dir = root.join(tag);
            let arm = npm(&dir, ARM64, sub);
            assert_eq!(npm_client(&dir, true), Some(arm.clone()));
            assert_eq!(npm_client(&dir, false), None);
            let x64 = npm(&dir, X64, sub);
            assert_eq!(npm_client(&dir, true), Some(arm));
            assert_eq!(npm_client(&dir, false), Some(x64));
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn npm_layouts_are_strict() {
        let root = fixture("strict");
        let bare = root.join("bare");
        npm(&bare, X64, "bin");
        fs::remove_file(bare.join("codex.cmd")).unwrap();
        assert_eq!(npm_client(&bare, false), None);
        fs::create_dir(bare.join("codex.cmd")).unwrap();
        assert_eq!(npm_client(&bare, false), None);
        let script = root.join("script");
        let file = npm(&script, X64, "bin");
        put(&file, b"#!x");
        assert_eq!(npm_client(&script, false), None);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert_eq!(npm_client(&script, false), None);
        let unknown = root.join("unknown");
        npm(&unknown, X64, "");
        assert_eq!(npm_client(&unknown, false), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn locate_order_and_overrides() {
        let root = fixture("locate");
        let install = root.join("install");
        let nested = npm(&install, X64, "bin");
        let direct = root.join("direct").join("codex.exe");
        put(&direct, b"MZ fixture");
        let path = std::env::join_paths([&install]).unwrap();
        let dirs = [install.clone(), root.join("direct")];
        let both = std::env::join_paths(dirs).unwrap();
        assert_eq!(locate(None, &path, true, false), Ok(nested));
        assert_eq!(locate(None, &both, true, false), Ok(direct.clone()));
        let none = Err("codex: no native client on PATH".to_string());
        assert_eq!(locate(None, &path, false, false), none.clone());
        let invalid =
            Err("codex: ZODCHI_CODEX_BIN is not an absolute native executable".to_string());
        for bad in [PathBuf::from("codex.exe"), root.join("missing.exe")] {
            let got = locate(Some(bad.into_os_string()), &path, true, false);
            assert_eq!(got, invalid.clone());
        }
        assert_eq!(
            locate(Some(direct.clone().into_os_string()), &path, true, false),
            Ok(direct)
        );
        let relative =
            Path::new("target").join(format!("zodchi-codex-{}-relative", std::process::id()));
        npm(&relative, X64, "bin");
        let path = std::env::join_paths([&relative]).unwrap();
        assert_eq!(npm_client(&relative, false), None);
        assert_eq!(locate(None, &path, true, false), none);
        fs::remove_dir_all(&relative).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }
}
