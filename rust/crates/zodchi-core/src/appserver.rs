//! One `codex app-server` process, spoken to over stdio JSON-RPC, for one gateway job.
//! The role of the call decides what the model may touch. An expert call is a function: a fresh ephemeral thread
//! with no shell, no MCP, no plugins, no hooks and no project files. A work call is Codex working in the checkout
//! under the configuration of the repository, narrowed to what the role lists.

use crate::process::kill_tree;
use base64::Engine;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

pub const CLIENT_NAME: &str = "zodchi-gateway";
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// forced_login_method keeps a job on the ChatGPT account: an API key is never used as a fallback.
const COMMON_CONFIG: [&str; 4] = [
    "approval_policy=\"never\"",
    "forced_login_method=\"chatgpt\"",
    "model_provider=\"openai\"",
    "notify=[]",
];
const EXPERT_CONFIG: [&str; 2] = ["project_doc_max_bytes=0", "web_search=\"disabled\""];
/// Every enabled feature adds tool descriptions to each turn and lets the model act on the machine.
pub const EXPERT_DISABLED: [&str; 23] = [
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
/// Off in a work call unless the role enables them: they reach outside the checkout or write into the user's Codex.
pub const WORK_DISABLED: [&str; 11] = [
    "apps",
    "plugins",
    "remote_plugin",
    "plugin_discovery_prefetch",
    "skill_mcp_dependency_install",
    "browser_use",
    "browser_use_external",
    "computer_use",
    "in_app_browser",
    "in_app_local_automation",
    "memories",
];
/// What an image role needs: the image tool, reached from the `exec` tool of code mode.
pub const IMAGE_FEATURES: [&str; 2] = ["image_generation", "code_mode_host"];
pub const IMAGE_INSTRUCTIONS: &str = "This is an image job. Make the requested image with the image generation tool, exactly once. \
Pass on what the request says about the subject, the style, the format and the background as it is written, and add nothing of your own. \
Attached images are references: the request says what to take from them. Do not answer with text instead of the image. \
After the image is made, reply with an empty message.";
/// Replaces the coding-agent system prompt of Codex in an expert call.
pub const BASE_INSTRUCTIONS: &str = "You are a model called by the lead agent of a project. \
Do exactly what the request asks, from the material in the request alone. Do not ask follow-up questions.";
/// Only these variables reach Codex. OPENAI_API_KEY and NODE_OPTIONS of the caller never do.
const ENV_KEEP: [&str; 27] = [
    "PATH",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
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
];
const LIMIT_CODES: [&str; 3] = [
    "usageLimitExceeded",
    "rateLimitExceeded",
    "sessionBudgetExceeded",
];

pub const SAFETY_BLOCKED: &str = "safety_blocked";
pub const SAFETY_MESSAGE: &str = "Codex flagged this request for possible cybersecurity risk.";

/// How a model call ended when it did not succeed.
#[derive(Debug, Clone)]
pub struct TurnFailed {
    pub code: &'static str,
    pub message: String,
    pub resets_at: Option<Value>,
    /// The JSON-RPC error Codex answered with, when the failure is such an answer.
    pub rpc: Option<Value>,
}

impl TurnFailed {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        TurnFailed {
            code,
            message: message.into(),
            resets_at: None,
            rpc: None,
        }
    }
}

pub type TurnResult<T> = std::result::Result<T, TurnFailed>;

/// Delete a retained thread using a fresh process. The deadline includes process startup,
/// initialization, writes and the reply; cleanup of a stuck process happens in the background.
pub fn delete_thread(codex_bin: &Path, codex_home: &Path, thread_id: &str) -> TurnResult<()> {
    delete_thread_with_timeout(codex_bin, codex_home, thread_id, Duration::from_secs(20))
}

fn delete_thread_with_timeout(
    codex_bin: &Path,
    codex_home: &Path,
    thread_id: &str,
    timeout: Duration,
) -> TurnResult<()> {
    let bin = codex_bin.to_path_buf();
    let home = codex_home.to_path_buf();
    let id = thread_id.to_owned();
    let cancelled = Arc::new(AtomicBool::new(false));
    let child = Arc::new(Mutex::new(None::<Child>));
    let (tx, rx) = channel();
    let worker_child = Arc::clone(&child);
    let worker_cancelled = Arc::clone(&cancelled);
    thread::spawn(move || {
        let result = (|| -> TurnResult<()> {
            let mut command = launcher(&bin);
            command
                .arg("app-server")
                .current_dir(&home)
                .env_clear()
                .envs(environment(&home));
            for setting in COMMON_CONFIG {
                command.arg("-c").arg(setting);
            }
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            no_window(&mut command);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                command.process_group(0);
            }
            let mut process = command
                .spawn()
                .map_err(|e| TurnFailed::new("failed", format!("Cannot start Codex: {e}")))?;
            let mut stdin = process.stdin.take().expect("piped stdin");
            let stdout = process.stdout.take().expect("piped stdout");
            {
                let mut slot = worker_child.lock().unwrap();
                *slot = Some(process);
                if worker_cancelled.load(Ordering::SeqCst) {
                    return Err(TurnFailed::new("timeout", "Thread deletion timed out."));
                }
            }
            let mut reader = BufReader::new(stdout);
            let mut call = |number: u64, method: &str, params: Value| -> TurnResult<Value> {
                if number == 2 {
                    writeln!(stdin, "{}", json!({"method": "initialized", "params": {}}))
                        .and_then(|_| stdin.flush())
                        .map_err(|e| {
                            TurnFailed::new("failed", format!("Cannot initialize Codex: {e}"))
                        })?;
                }
                writeln!(
                    stdin,
                    "{}",
                    json!({"id": number, "method": method, "params": params})
                )
                .and_then(|_| stdin.flush())
                .map_err(|e| TurnFailed::new("failed", format!("Cannot write {method}: {e}")))?;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).map_err(|e| {
                        TurnFailed::new("failed", format!("Cannot read {method}: {e}"))
                    })? == 0
                    {
                        return Err(TurnFailed::new(
                            "failed",
                            "Codex exited during thread deletion.",
                        ));
                    }
                    let Ok(reply) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if reply["id"] != number {
                        continue;
                    }
                    if let Some(error) = reply.get("error") {
                        let mut failed = TurnFailed::new(
                            "failed",
                            format!("{method}: {}", error["message"].as_str().unwrap_or("error")),
                        );
                        failed.rpc = Some(error.clone());
                        return Err(failed);
                    }
                    return Ok(reply["result"].clone());
                }
            };
            call(
                1,
                "initialize",
                json!({"clientInfo": {"name": CLIENT_NAME, "version": CLIENT_VERSION}}),
            )?;
            request_thread_deletion(&id, &mut |method, params| call(2, method, params))
        })();
        let _ = tx.send(result);
        stop_delete_process(&worker_child);
    });
    wait_for_deletion(rx, timeout, cancelled, child)
}

fn wait_for_deletion(
    rx: Receiver<TurnResult<()>>,
    timeout: Duration,
    cancelled: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
) -> TurnResult<()> {
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => {
            cancelled.store(true, Ordering::SeqCst);
            thread::spawn(move || stop_delete_process(&child));
            Err(TurnFailed::new("timeout", "Thread deletion timed out."))
        }
    }
}

fn stop_delete_process(slot: &Mutex<Option<Child>>) {
    if let Some(mut child) = slot.lock().unwrap().take() {
        kill_tree(child.id());
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn delete_reply(result: TurnResult<Value>, thread_id: &str) -> TurnResult<()> {
    match result {
        Ok(_) => Ok(()),
        Err(error)
            if error.rpc.as_ref().is_some_and(|rpc| {
                rpc["code"] == -32600
                    && rpc["message"].as_str()
                        == Some(format!("no rollout found for thread id {thread_id}").as_str())
            }) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn request_thread_deletion(
    thread_id: &str,
    call: &mut impl FnMut(&str, Value) -> TurnResult<Value>,
) -> TurnResult<()> {
    delete_reply(
        call("thread/delete", json!({"threadId": thread_id})),
        thread_id,
    )
}

#[cfg(test)]
mod deletion_tests {
    use super::*;

    #[test]
    fn delete_sends_the_thread_and_accepts_a_missing_rollout() {
        let mut calls = Vec::new();
        let result = request_thread_deletion("fixture-thread", &mut |method, params| {
            calls.push((method.to_owned(), params));
            Ok(json!({}))
        });
        assert!(result.is_ok());
        assert_eq!(
            calls,
            vec![(
                "thread/delete".to_string(),
                json!({"threadId": "fixture-thread"})
            )]
        );
        let mut missing = TurnFailed::new("failed", "missing");
        missing.rpc = Some(
            json!({"code": -32600, "message": "no rollout found for thread id fixture-thread"}),
        );
        assert!(delete_reply(Err(missing.clone()), "fixture-thread").is_ok());
        assert!(delete_reply(Err(missing), "another-thread").is_err());
    }

    #[test]
    fn deletion_preserves_failures_timeouts_and_unsupported_methods() {
        for (code, rpc) in [
            ("failed", None),
            ("timeout", None),
            (
                "failed",
                Some(json!({"code": -32601, "message": "unknown method"})),
            ),
        ] {
            let mut failure = TurnFailed::new(code, "deletion did not complete");
            failure.rpc = rpc;
            let error = request_thread_deletion("fixture-thread", &mut |_, _| Err(failure.clone()))
                .unwrap_err();
            assert_eq!(error.code, code);
            assert_eq!(error.rpc, failure.rpc);
        }
    }

    #[test]
    fn deletion_deadline_does_not_wait_for_a_stuck_connection() {
        let (_sender, receiver) = channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let start = Instant::now();
        let error = wait_for_deletion(
            receiver,
            Duration::from_millis(10),
            Arc::clone(&cancelled),
            child,
        )
        .unwrap_err();
        assert_eq!(error.code, "timeout");
        assert!(cancelled.load(Ordering::SeqCst));
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

pub fn classify_error(error: &Value) -> &'static str {
    // Use the explicit provider error, never the content of a prompt, tool result or assistant answer.
    if error["message"].as_str().is_some_and(|message| {
        message
            .trim_start()
            .starts_with("This content was flagged for possible cybersecurity risk.")
    }) {
        return SAFETY_BLOCKED;
    }
    match error.get("codexErrorInfo") {
        Some(Value::String(s)) if LIMIT_CODES.contains(&s.as_str()) => "limited",
        Some(Value::String(s)) if s == "unauthorized" => "auth_required",
        _ => "failed",
    }
}

/// The extension of a raster the gateway takes and gives, or None for anything else, a file cut short included.
pub fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 16 {
        return None;
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return Some("png");
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some("jpg");
    }
    if bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// The answer the gateway gives to a request of Codex: it approves nothing.
fn refusal(method: &str) -> Option<Value> {
    Some(match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({ "decision": "decline" })
        }
        "item/permissions/requestApproval" => json!({ "permissions": {} }),
        "mcpServer/elicitation/request" => json!({ "action": "decline" }),
        "item/tool/requestUserInput" => json!({ "answers": {} }),
        "item/tool/call" => json!({ "contentItems": [], "success": false }),
        "applyPatchApproval" | "execCommandApproval" => json!({ "decision": "denied" }),
        _ => return None,
    })
}

pub fn environment(codex_home: &Path) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = ENV_KEEP
        .iter()
        .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
        .collect();
    env.push(("CODEX_HOME".into(), codex_home.display().to_string()));
    env
}

/// The settings and feature flags Codex starts with for a role. Without a role it starts as for an expert call.
pub fn launch_flags(role: Option<&Value>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mode = role
        .and_then(|r| r.get("mode"))
        .and_then(Value::as_str)
        .unwrap_or("expert");
    let kind = role
        .and_then(|r| r.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("text");
    let strings = |v: Option<&Value>| -> Vec<String> {
        v.and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    if mode != "work" {
        let enable: Vec<String> = if kind == "image" {
            IMAGE_FEATURES.iter().map(|s| s.to_string()).collect()
        } else {
            vec![]
        };
        let settings = COMMON_CONFIG
            .iter()
            .chain(EXPERT_CONFIG.iter())
            .map(|s| s.to_string())
            .collect();
        let disable = EXPERT_DISABLED
            .iter()
            .filter(|n| !enable.iter().any(|e| e == *n))
            .map(|s| s.to_string())
            .collect();
        return (settings, disable, enable);
    }
    let features = role.and_then(|r| r.get("features"));
    let enable = strings(features.and_then(|f| f.get("enable")));
    let mut disable: Vec<String> = WORK_DISABLED
        .iter()
        .filter(|n| !enable.iter().any(|e| e == *n))
        .map(|s| s.to_string())
        .collect();
    for extra in strings(features.and_then(|f| f.get("disable"))) {
        if !disable.contains(&extra) {
            disable.push(extra);
        }
    }
    (
        COMMON_CONFIG.iter().map(|s| s.to_string()).collect(),
        disable,
        enable,
    )
}

fn launcher(codex_bin: &Path) -> Command {
    let text = codex_bin.to_string_lossy().to_ascii_lowercase();
    if text.ends_with(".js") || text.ends_with(".mjs") {
        let node = if cfg!(windows) { "node.exe" } else { "node" };
        let mut c = Command::new(node);
        c.arg(codex_bin);
        c
    } else {
        Command::new(codex_bin)
    }
}

#[derive(Clone, Copy, Default)]
struct ProtocolCapabilities {
    compaction: bool,
    steer: bool,
}

fn schema_contains(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(s) => s == needle,
        Value::Array(values) => values.iter().any(|v| schema_contains(v, needle)),
        Value::Object(values) => values.values().any(|v| schema_contains(v, needle)),
        _ => false,
    }
}

/// Probe the actual executable's generated protocol, not a version number or a guessed capability.
/// An unavailable schema is treated as undeclared. The helper is registered like the feature probe.
fn protocol_capabilities(
    codex_bin: &Path,
    codex_home: &Path,
    cancelled: &dyn Fn() -> bool,
    before_spawn: &mut dyn FnMut() -> TurnResult<()>,
    on_spawn: &mut dyn FnMut(Option<u32>) -> TurnResult<()>,
) -> TurnResult<ProtocolCapabilities> {
    let directory = std::env::temp_dir().join(format!(
        "zodchi-protocol-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    if fs::create_dir(&directory).is_err() {
        return Ok(ProtocolCapabilities::default());
    }
    let result = (|| {
        let mut command = launcher(codex_bin);
        command
            .args(["app-server", "generate-json-schema", "--out"])
            .arg(&directory)
            .env_clear()
            .envs(environment(codex_home))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        no_window(&mut command);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        before_spawn()?;
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(_) => {
                on_spawn(None)?;
                return Ok(ProtocolCapabilities::default());
            }
        };
        if let Err(error) = on_spawn(Some(child.id())) {
            kill_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let success = loop {
            if let Ok(Some(status)) = child.try_wait() {
                break status.success();
            }
            if cancelled() || Instant::now() >= deadline {
                kill_tree(child.id());
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
            thread::sleep(Duration::from_millis(50));
        };
        if !success {
            return Ok(ProtocolCapabilities::default());
        }
        let read = |name: &str| -> Value {
            fs::read(directory.join(name))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or(Value::Null)
        };
        let items = read("v2/ItemCompletedNotification.json");
        let requests = read("ClientRequest.json");
        Ok(ProtocolCapabilities {
            compaction: schema_contains(&items, "contextCompaction"),
            steer: schema_contains(&requests, "turn/steer"),
        })
    })();
    let _ = fs::remove_dir_all(&directory);
    result
}

/// Codex rejects unknown feature flags at startup and the set changes between versions. The probe gets 30 seconds in
/// all, output included, and stops early when `cancelled` says so; a probe that overruns is killed with its tree.
fn supported_features(
    codex_bin: &Path,
    codex_home: &Path,
    cancelled: &dyn Fn() -> bool,
    before_spawn: &mut dyn FnMut() -> TurnResult<()>,
    on_spawn: &mut dyn FnMut(Option<u32>) -> TurnResult<()>,
) -> TurnResult<Option<Vec<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<Vec<String>>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(found) = cache.lock().unwrap().get(codex_bin) {
        return Ok(found.clone());
    }
    let mut command = launcher(codex_bin);
    command
        .args(["features", "list"])
        .env_clear()
        .envs(environment(codex_home))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    no_window(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let record = |e: TurnFailed| {
        TurnFailed::new(
            "failed",
            format!(
                "The Codex feature probe could not be recorded: {}; the model was not called.",
                e.message
            ),
        )
    };
    before_spawn().map_err(record)?;
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(_) => {
            on_spawn(None).map_err(record)?;
            return Ok(None);
        }
    };
    let kill = |child: &mut std::process::Child| {
        kill_tree(child.id());
        let _ = child.kill();
        let _ = child.wait();
    };
    if let Err(e) = on_spawn(Some(child.id())) {
        kill(&mut child);
        return Err(record(e));
    }
    let Some(mut stdout) = child.stdout.take() else {
        kill(&mut child);
        return Ok(None);
    };
    let (tx, rx) = channel();
    thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
        let _ = tx.send(text);
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut text = None;
    let mut status = None;
    while Instant::now() < deadline && !cancelled() {
        if status.is_none() {
            status = child.try_wait().ok().flatten();
        }
        if text.is_none() {
            text = rx.recv_timeout(Duration::from_millis(50)).ok();
        }
        if status.is_some() && text.is_some() {
            break;
        }
        if text.is_some() {
            thread::sleep(Duration::from_millis(50));
        }
    }
    if status.is_none() || text.is_none() {
        // Overran or cancelled: the tree goes, which also closes a pipe a descendant held; the reader is abandoned.
        kill(&mut child);
        if cancelled() {
            return Err(TurnFailed::new("unknown", "The Codex process was stopped."));
        }
        return Ok(None);
    }
    let names = status.filter(|s| s.success()).map(|_| {
        text.unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_whitespace().next().map(String::from))
            .collect::<Vec<_>>()
    });
    cache
        .lock()
        .unwrap()
        .insert(codex_bin.to_path_buf(), names.clone());
    Ok(names)
}

#[cfg(windows)]
fn no_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
}
#[cfg(not(windows))]
fn no_window(_command: &mut Command) {}

fn action(item: &Value) -> Option<Value> {
    let get = |k: &str| item.get(k).cloned().unwrap_or(Value::Null);
    match item.get("type").and_then(Value::as_str)? {
        "commandExecution" => {
            let exit = get("exitCode");
            let mut command = json!({ "type": "command", "command": get("command"), "exitCode": exit,
                "status": get("status"), "durationMs": get("durationMs") });
            if matches!(exit.as_i64(), Some(-1073741502 | 3221225794)) {
                command["environmentIssue"] = json!("windows-dll-initialization");
            }
            Some(command)
        }
        "fileChange" => {
            let files: Vec<Value> = item
                .get("changes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|c| {
                    let kind = c
                        .get("kind")
                        .map(|k| k.get("type").cloned().unwrap_or_else(|| k.clone()))
                        .unwrap_or(Value::Null);
                    json!({ "path": c.get("path").cloned().unwrap_or(Value::Null), "kind": kind })
                })
                .collect();
            Some(json!({ "type": "fileChange", "status": get("status"), "files": files }))
        }
        "mcpToolCall" => Some(
            json!({ "type": "mcp", "server": get("server"), "tool": get("tool"), "status": get("status") }),
        ),
        _ => None,
    }
}

/// The picture of an `imageGeneration` item: inline, or the file Codex saved under its own home (never outside it).
pub fn image_bytes(item: &Value, codex_home: &Path) -> Option<Vec<u8>> {
    if let Some(inline) = item
        .get("result")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(inline) {
            if image_type(&bytes).is_some() {
                return Some(bytes);
            }
        }
    }
    let saved = item
        .get("savedPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let home = fs::canonicalize(codex_home).ok()?;
    let file = fs::canonicalize(saved).ok()?;
    if file == home || !file.starts_with(&home) {
        return None;
    }
    let bytes = fs::read(&file).ok()?;
    image_type(&bytes).map(|_| bytes)
}

#[derive(Default)]
struct Audit {
    seen: Vec<(String, Value)>,
    refused: Vec<String>,
}

type Reply = std::result::Result<Value, Value>;
type AuditHook = Arc<dyn Fn(Value) + Send + Sync>;

struct Shared {
    stdin: Mutex<Option<ChildStdin>>,
    pending: Mutex<HashMap<u64, (String, Sender<Reply>)>>,
    threads: Mutex<HashMap<String, Sender<Value>>>,
    /// Listeners of account-level notifications (`account/...`) and of the exit of the process.
    accounts: Mutex<Vec<Sender<Value>>>,
    audit: Mutex<Audit>,
    on_audit: Mutex<Option<AuditHook>>,
    gone: Mutex<bool>,
}

impl Shared {
    fn snapshot(&self) -> Value {
        let audit = self.audit.lock().unwrap();
        json!({ "actions": audit.seen.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>(), "refused": audit.refused })
    }
    fn notify_audit(&self) {
        let hook = self.on_audit.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(self.snapshot());
        }
    }
    fn write(&self, message: &Value) -> TurnResult<()> {
        let mut guard = self.stdin.lock().unwrap();
        let Some(stdin) = guard.as_mut() else {
            return Err(TurnFailed::new(
                "unknown",
                "The Codex process is not running.",
            ));
        };
        let line = format!("{}\n", message);
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|_| TurnFailed::new("unknown", "The Codex process is not running."))
    }
    /// Nothing waits for an answer of a process that is gone or is being stopped.
    fn drop_all(&self) {
        *self.gone.lock().unwrap() = true;
        for (_, (_, tx)) in self.pending.lock().unwrap().drain() {
            let _ = tx.send(Err(json!({ "__gone__": true })));
        }
        for tx in self.threads.lock().unwrap().values() {
            let _ = tx.send(json!({ "method": "__gone__", "params": {} }));
        }
        for tx in self.accounts.lock().unwrap().iter() {
            let _ = tx.send(json!({ "method": "__gone__", "params": {} }));
        }
    }
    fn dispatch(&self, message: Value) {
        let id = message.get("id").filter(|v| !v.is_null()).cloned();
        let method = message
            .get("method")
            .and_then(Value::as_str)
            .map(String::from);
        match (id, method) {
            (Some(id), None) => {
                let Some(id) = id.as_u64() else { return };
                let Some((_, tx)) = self.pending.lock().unwrap().remove(&id) else {
                    return;
                };
                let reply = match message.get("error") {
                    Some(error) if !error.is_null() => Err(error.clone()),
                    _ => Ok(message.get("result").cloned().unwrap_or(json!({}))),
                };
                let _ = tx.send(reply);
            }
            (Some(id), Some(method)) => {
                self.audit.lock().unwrap().refused.push(method.clone());
                self.notify_audit();
                let answer = match refusal(&method) {
                    Some(result) => json!({ "id": id, "result": result }),
                    None => {
                        json!({ "id": id, "error": { "code": -32601, "message": "not supported by the gateway" } })
                    }
                };
                let _ = self.write(&answer);
            }
            (None, Some(method)) => {
                let params = message.get("params").cloned().unwrap_or(json!({}));
                let started = method == "item/started";
                if started || method == "item/completed" {
                    let item = params.get("item").cloned().unwrap_or(json!({}));
                    if let Some(seen) = action(&item) {
                        let item_id = item.get("id").and_then(Value::as_str).map(String::from);
                        if item_id.is_some() || !started {
                            let mut audit = self.audit.lock().unwrap();
                            let key = item_id.unwrap_or_else(|| format!("#{}", audit.seen.len()));
                            if let Some(slot) = audit.seen.iter_mut().find(|(k, _)| *k == key) {
                                slot.1 = seen;
                            } else {
                                audit.seen.push((key, seen));
                            }
                            drop(audit);
                            self.notify_audit();
                        }
                    }
                }
                if method.starts_with("account/") {
                    for tx in self.accounts.lock().unwrap().iter() {
                        let _ = tx.send(json!({ "method": method, "params": params }));
                    }
                }
                let thread_id = params.get("threadId").and_then(Value::as_str).or_else(|| {
                    params
                        .get("thread")
                        .and_then(|t| t.get("id"))
                        .and_then(Value::as_str)
                });
                if let Some(thread_id) = thread_id {
                    if let Some(tx) = self.threads.lock().unwrap().get(thread_id) {
                        let _ = tx.send(json!({ "method": method, "params": params }));
                    }
                }
            }
            (None, None) => {}
        }
    }
}

/// What a turn produced.
pub struct TurnOutput {
    pub text: String,
    pub images: Vec<(Vec<u8>, Value, Value)>,
    pub tokens: Value,
    pub duration_ms: Value,
}

pub struct OpenedThread {
    pub thread_id: String,
    pub servers: Value,
    pub sandbox: Value,
    pub approval_policy: Value,
    pub instruction_sources: Value,
}

fn opened_thread_id(opened: &Value, requested: Option<&str>) -> TurnResult<String> {
    let id = opened
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            TurnFailed::new(
                "failed",
                "Codex opened a thread without an identifier; the model was not called.",
            )
        })?;
    if requested.is_some_and(|expected| expected != id) {
        return Err(TurnFailed::new(
            "failed",
            "Codex returned a different thread when resuming; the model was not called.",
        ));
    }
    Ok(id.to_string())
}

/// Receipt measurements and compaction recovery require explicit turn attribution.
fn belongs_to_turn(message: &Value, turn_id: &str) -> bool {
    let params = &message["params"];
    params.get("turnId").and_then(Value::as_str) == Some(turn_id)
        || params
            .get("turn")
            .and_then(|turn| turn.get("id"))
            .and_then(Value::as_str)
            == Some(turn_id)
}

/// Older clients omit turn IDs on item and error notifications. Preserve their delivery
/// on the already thread-scoped channel, while rejecting an explicitly different turn.
fn conflicts_with_turn(message: &Value, turn_id: &str) -> bool {
    let params = &message["params"];
    params
        .get("turnId")
        .and_then(Value::as_str)
        .is_some_and(|id| id != turn_id)
        || params
            .get("turn")
            .and_then(|turn| turn.get("id"))
            .and_then(Value::as_str)
            .is_some_and(|id| id != turn_id)
}

/// A reroute is an observed model, unlike the model requested in turn/start.
fn record_model_reroute(receipt: &mut Value, message: &Value, turn_id: &str) {
    if belongs_to_turn(message, turn_id) {
        if let Some(model) = message["params"]["toModel"]
            .as_str()
            .filter(|model| !model.is_empty())
        {
            receipt["model"] = json!(model);
        }
    }
}

/// Tracks only completed compaction items attributed to the active turn. The protocol schema
/// does not establish that an instruction field survives compaction, so no such field is used.
/// A caller without a declared signal or steering capability must record the machine-readable
/// `compactionRecovery` note in the job and leave the outcome unchanged.
struct CompactionRecovery {
    signal_declared: bool,
    steer_declared: bool,
    seen: HashSet<String>,
    count: Option<u64>,
}

fn turn_input(prompt: &str, image_paths: &[PathBuf]) -> Vec<Value> {
    let mut input = vec![json!({ "type": "text", "text": prompt })];
    for file in image_paths {
        let full = std::path::absolute(file).unwrap_or_else(|_| file.clone());
        input.push(json!({ "type": "localImage", "path": full.display().to_string() }));
    }
    input
}

fn steer_params(thread_id: &str, turn_id: &str, input: &[Value]) -> Value {
    json!({ "threadId": thread_id, "expectedTurnId": turn_id, "input": input })
}

const TIME_WARNING: &str = "The time is nearly over. Give the answer now in the requested form from what is already known, listing open points where the form has a place for them.";

fn warning_after(timeout: Duration) -> Duration {
    timeout.saturating_sub(Duration::from_secs(180).max(timeout / 10))
}

const USAGE_FIELDS: [(&str, &str); 4] = [
    ("inputTokens", "inputUnits"),
    ("cachedInputTokens", "cachedInputUnits"),
    ("outputTokens", "outputUnits"),
    ("reasoningOutputTokens", "reasoningUnits"),
];

struct TurnUsage {
    baseline: Option<[u64; 4]>,
    updates: u64,
    resumed: bool,
}

impl TurnUsage {
    fn new(resumed: bool) -> Self {
        Self {
            baseline: (!resumed).then_some([0; 4]),
            updates: 0,
            resumed,
        }
    }

    fn observe(&mut self, usage: &Value, receipt: &mut Value) {
        let total = &usage["total"];
        if self.updates == 0 && self.resumed {
            let last = &usage["last"];
            let mut baseline = [0; 4];
            let established = USAGE_FIELDS.iter().enumerate().all(|(index, (field, _))| {
                match (total[*field].as_u64(), last[*field].as_u64()) {
                    (Some(total), Some(last)) if total >= last => {
                        baseline[index] = total - last;
                        true
                    }
                    _ => false,
                }
            });
            if established {
                self.baseline = Some(baseline);
            }
        }
        self.updates = self.updates.saturating_add(1);
        receipt["requestCount"] = json!(self.updates);
        for (index, (field, target)) in USAGE_FIELDS.iter().enumerate() {
            if let Some(value) = total[*field].as_u64().and_then(|value| {
                self.baseline
                    .map_or(Some(value), |baseline| value.checked_sub(baseline[index]))
            }) {
                receipt[*target] = json!(value);
            }
        }
        receipt["usageSource"] = json!(if self.resumed && self.baseline.is_none() {
            "thread/tokenUsage/updated (cumulative)"
        } else {
            "thread/tokenUsage/updated"
        });
        receipt["unitKind"] = json!("tokens");
    }
}

// All senders of thread notifications hold this lock while sending. Taking a snapshot
// under it bounds the drain even when notifications continue arriving afterwards.
fn snapshot_notifications(shared: &Shared, rx: &Receiver<Value>, queued: &mut VecDeque<Value>) {
    let _threads = shared.threads.lock().unwrap();
    queued.extend(rx.try_iter());
}

fn queued_completion(queued: &VecDeque<Value>, turn_id: &str) -> bool {
    queued.iter().any(|message| {
        message["method"] == "turn/completed" && !conflicts_with_turn(message, turn_id)
    })
}

fn steer_turn_already_finished(error: &TurnFailed) -> bool {
    let message = error.message.to_ascii_lowercase();
    message.contains("already complet")
        || message.contains("no active turn")
        || message.contains("no running turn")
        || message.contains("turn is not active")
}

impl CompactionRecovery {
    fn new(signal_declared: bool, steer_declared: bool) -> Self {
        Self {
            signal_declared,
            steer_declared,
            seen: HashSet::new(),
            count: signal_declared.then_some(0),
        }
    }

    fn note(&self) -> Option<&'static str> {
        if !self.signal_declared {
            Some("compaction_signal_undeclared")
        } else if !self.steer_declared {
            Some("turn_steer_undeclared")
        } else {
            None
        }
    }

    fn observe<F>(&mut self, message: &Value, turn_id: &str, mut steer: F) -> TurnResult<()>
    where
        F: FnMut() -> TurnResult<()>,
    {
        if !self.signal_declared
            || message["method"] != "item/completed"
            || !belongs_to_turn(message, turn_id)
            || message["params"]["item"]["type"] != "contextCompaction"
        {
            return Ok(());
        }
        let Some(id) = message["params"]["item"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
        else {
            // The declared item schema requires an id. An invalid notification cannot be
            // deduplicated and must not be mistaken for a second observed compaction.
            return Ok(());
        };
        if !self.seen.insert(id.to_string()) {
            return Ok(());
        }
        self.count = self.count.map(|count| count.saturating_add(1));
        if self.steer_declared {
            steer().map_err(|error| {
                TurnFailed::new(
                    "failed",
                    format!(
                        "Compaction in turn {turn_id}: turn/steer failed: {}",
                        error.message
                    ),
                )
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod thread_identity_tests {
    use super::*;

    #[test]
    fn legacy_unscoped_notifications_preserve_the_answer() {
        let root = std::env::temp_dir();
        let server = AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
        let shared = Arc::clone(&server.shared);
        *server.fake_send.lock().unwrap() = Some(Box::new(move |method, _| match method {
            "config/read" => Ok(json!({ "config": {} })),
            "thread/start" => Ok(json!({ "thread": { "id": "thread" } })),
            "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
            "turn/start" => {
                shared.dispatch(json!({ "method": "item/completed", "params": {
                    "threadId": "thread", "item": { "type": "agentMessage", "text": "{\"status\":\"done\"}" }
                }}));
                shared.dispatch(json!({ "method": "turn/completed", "params": {
                    "threadId": "thread", "turn": { "id": "turn", "status": "completed" }
                }}));
                Ok(json!({ "turn": { "id": "turn" } }))
            }
            "thread/archive" => Ok(json!({})),
            _ => panic!("unexpected fake request {method}"),
        }));
        let mut receipts = Vec::new();
        let mut note = None;
        let mut on_thread = |_: &str, _: &Value| {};
        let mut on_request = || Ok(());
        let mut on_start = || {};
        let mut on_receipt = |receipt: &Value| {
            receipts.push(receipt.clone());
            Ok(())
        };
        let mut on_recovery = |value: Option<&str>| {
            note = value.map(str::to_owned);
            Ok(())
        };
        let mut on_tokens = |_: &Value| Ok(());
        let output = server
            .run_turn(
                "task",
                &json!({ "mode": "work", "outputSchema": { "type": "object" } }),
                "model",
                "medium",
                &root,
                &[],
                None,
                None,
                true,
                Duration::from_secs(1),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_request,
                    on_turn_start: &mut on_start,
                    on_turn_receipt: &mut on_receipt,
                    on_compaction_recovery: &mut on_recovery,
                    on_tokens: &mut on_tokens,
                },
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output.text).unwrap()["status"],
            "done"
        );
        assert!(receipts.last().unwrap()["compactions"].is_null());
        assert!(receipts.last().unwrap()["requestCount"].is_null());
        for field in [
            "inputUnits",
            "cachedInputUnits",
            "outputUnits",
            "reasoningUnits",
            "usageSource",
            "unitKind",
        ] {
            assert!(receipts.last().unwrap()[field].is_null());
        }
        assert_eq!(receipts.last().unwrap()["endReason"], "completed");
        assert_eq!(note.as_deref(), Some("compaction_signal_undeclared"));
        assert!(conflicts_with_turn(
            &json!({ "params": { "turnId": "other" } }),
            "turn"
        ));
        assert!(!conflicts_with_turn(&json!({ "params": {} }), "turn"));
    }

    #[test]
    fn turn_receipts_record_fresh_and_resumed_usage() {
        fn scenario(resumed: bool, include_last: bool, fail: bool) -> (Vec<Value>, Vec<Value>) {
            let root = std::env::temp_dir();
            let server =
                AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
            let shared = Arc::clone(&server.shared);
            *server.fake_send.lock().unwrap() = Some(Box::new(move |method, _| match method {
                "config/read" => Ok(json!({ "config": {} })),
                "thread/start" | "thread/resume" => Ok(json!({ "thread": { "id": "thread" } })),
                "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
                "turn/start" => {
                    for n in 1..=3 {
                        let offset = if resumed { 100 } else { 0 };
                        let total = json!({ "inputTokens": offset + 10 * n, "cachedInputTokens": offset + 3 * n,
                            "outputTokens": offset + 4 * n, "reasoningOutputTokens": offset + n });
                        let last = json!({ "inputTokens": 10, "cachedInputTokens": 3,
                            "outputTokens": 4, "reasoningOutputTokens": 1 });
                        let mut usage = json!({ "total": total });
                        if include_last {
                            usage["last"] = last;
                        }
                        shared.dispatch(json!({ "method": "thread/tokenUsage/updated", "params": {
                            "threadId": "thread", "turnId": "turn", "tokenUsage": usage
                        }}));
                    }
                    if fail {
                        shared.dispatch(json!({ "method": "error", "params": {
                            "threadId": "thread", "turnId": "turn", "error": { "message": "failure" }
                        }}));
                    }
                    shared.dispatch(json!({ "method": "turn/completed", "params": {
                        "threadId": "thread", "turn": { "id": "turn", "status": if fail { "failed" } else { "completed" } }
                    }}));
                    Ok(json!({ "turn": { "id": "turn" } }))
                }
                _ => panic!("unexpected fake request {method}"),
            }));
            let mut receipts = Vec::new();
            let mut totals = Vec::new();
            let mut on_thread = |_: &str, _: &Value| {};
            let mut on_request = || Ok(());
            let mut on_start = || {};
            let mut on_receipt = |value: &Value| {
                receipts.push(value.clone());
                Ok(())
            };
            let mut on_recovery = |_: Option<&str>| Ok(());
            let mut on_tokens = |value: &Value| {
                totals.push(value.clone());
                Ok(())
            };
            let result = server.run_turn(
                "task",
                &json!({ "mode": "work" }),
                "model",
                "medium",
                &root,
                &[],
                None,
                resumed.then_some("thread"),
                false,
                Duration::from_secs(30),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_request,
                    on_turn_start: &mut on_start,
                    on_turn_receipt: &mut on_receipt,
                    on_compaction_recovery: &mut on_recovery,
                    on_tokens: &mut on_tokens,
                },
            );
            assert_eq!(result.is_err(), fail);
            (receipts, totals)
        }

        for (resumed, include_last, fail) in [
            (false, true, false),
            (true, true, false),
            (true, true, true),
            (true, false, false),
        ] {
            let (receipts, totals) = scenario(resumed, include_last, fail);
            let offset = if resumed && !include_last { 100 } else { 0 };
            assert_eq!(totals.len(), 3);
            for n in 1..=3 {
                let observed = receipts
                    .iter()
                    .find(|receipt| receipt["requestCount"] == n)
                    .unwrap();
                assert_eq!(observed["inputUnits"], offset + 10 * n);
                assert_eq!(observed["cachedInputUnits"], offset + 3 * n);
                assert_eq!(observed["outputUnits"], offset + 4 * n);
                assert_eq!(observed["reasoningUnits"], offset + n);
            }
            let receipt = receipts.last().unwrap();
            assert_eq!(receipt["requestCount"], 3);
            assert_eq!(receipt["inputUnits"], offset + 30);
            assert_eq!(receipt["cachedInputUnits"], offset + 9);
            assert_eq!(receipt["unitKind"], "tokens");
            assert_eq!(
                receipt["usageSource"],
                if offset == 0 {
                    "thread/tokenUsage/updated"
                } else {
                    "thread/tokenUsage/updated (cumulative)"
                }
            );
            assert_eq!(
                receipt["endReason"],
                if fail { "failed" } else { "completed" }
            );
            assert_eq!(totals[2]["inputTokens"], if resumed { 130 } else { 30 });
        }
    }

    #[test]
    fn resume_requires_the_requested_thread() {
        assert_eq!(
            opened_thread_id(&json!({ "thread": { "id": "same" } }), Some("same")).unwrap(),
            "same"
        );
        assert!(opened_thread_id(&json!({ "thread": { "id": "other" } }), Some("same")).is_err());
        assert!(opened_thread_id(&json!({ "thread": { "id": "" } }), Some("same")).is_err());
        assert!(opened_thread_id(&json!({}), None).is_err());
    }

    #[test]
    fn notifications_are_attributed_to_the_active_turn() {
        assert!(belongs_to_turn(
            &json!({ "params": { "turnId": "one" } }),
            "one"
        ));
        assert!(belongs_to_turn(
            &json!({ "params": { "turn": { "id": "one" } } }),
            "one"
        ));
        assert!(!belongs_to_turn(
            &json!({ "params": { "turnId": "other" } }),
            "one"
        ));
        assert!(!belongs_to_turn(&json!({ "params": {} }), "one"));
    }

    #[test]
    fn rerouted_model_is_scoped_to_the_reported_turn() {
        let mut receipt = json!({ "model": null });
        let event = json!({ "params": { "turnId": "other", "toModel": "observed" } });
        record_model_reroute(&mut receipt, &event, "one");
        assert!(receipt["model"].is_null());
        record_model_reroute(&mut receipt, &event, "other");
        assert_eq!(receipt["model"], "observed");
        record_model_reroute(
            &mut receipt,
            &json!({ "params": { "turnId": "other" } }),
            "other",
        );
        assert_eq!(receipt["model"], "observed");
    }

    #[test]
    fn compactions_are_counted_once_and_steered_once() {
        let mut recovery = CompactionRecovery::new(true, true);
        let input = turn_input(
            "task\n<attachment>details</attachment>",
            &[PathBuf::from("image.png")],
        );
        let mut calls = Vec::new();
        for id in ["one", "one", "two"] {
            let event = json!({ "method": "item/completed", "params": {
                "turnId": "turn", "item": { "type": "contextCompaction", "id": id }
            }});
            recovery
                .observe(&event, "turn", || {
                    calls.push(steer_params("thread", "turn", &input));
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(recovery.count, Some(2));
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call["threadId"] == "thread"
            && call["expectedTurnId"] == "turn"
            && call["input"] == json!(input)));
        assert_eq!(recovery.note(), None);
    }

    #[test]
    fn dispatched_fake_turn_events_keep_restatements_in_the_same_thread() {
        let server = AppServer::new(
            Path::new("unused"),
            Path::new("unused"),
            Path::new("."),
            None,
            None,
        );
        let (tx, rx) = channel();
        server
            .shared
            .threads
            .lock()
            .unwrap()
            .insert("thread".into(), tx);
        let mut recovery = CompactionRecovery::new(true, true);
        let input = turn_input("task and screened attachment", &[]);
        let mut calls = Vec::new();
        for (thread, turn, id) in [
            ("thread", "turn", "one"),
            ("other", "turn", "ignored"),
            ("thread", "other", "ignored"),
            ("thread", "turn", "one"),
            ("thread", "turn", "two"),
        ] {
            server.shared.dispatch(json!({ "method": "item/completed", "params": {
                "threadId": thread, "turnId": turn, "item": { "type": "contextCompaction", "id": id }
            }}));
        }
        while let Ok(event) = rx.try_recv() {
            recovery
                .observe(&event, "turn", || {
                    calls.push(steer_params("thread", "turn", &input));
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(recovery.count, Some(2));
        assert_eq!(calls, vec![steer_params("thread", "turn", &input); 2]);
    }

    #[test]
    fn compaction_capabilities_and_failed_steering_are_explicit() {
        let event = json!({ "method": "item/completed", "params": {
            "turnId": "turn", "item": { "type": "contextCompaction", "id": "one" }
        }});
        let mut absent = CompactionRecovery::new(false, false);
        absent
            .observe(&event, "turn", || panic!("undeclared signal"))
            .unwrap();
        assert_eq!(absent.count, None);
        assert_eq!(absent.note(), Some("compaction_signal_undeclared"));
        let mut no_steer = CompactionRecovery::new(true, false);
        assert_eq!(no_steer.count, Some(0));
        no_steer
            .observe(&event, "turn", || panic!("undeclared steering"))
            .unwrap();
        assert_eq!(no_steer.count, Some(1));
        assert_eq!(no_steer.note(), Some("turn_steer_undeclared"));
        let mut failed = CompactionRecovery::new(true, true);
        let error = failed
            .observe(&event, "turn", || Err(TurnFailed::new("failed", "refused")))
            .unwrap_err();
        assert_eq!(error.code, "failed");
        assert!(error.message.contains("turn/steer"));
        assert!(error.message.contains("turn"));
    }

    #[test]
    fn capability_detection_requires_schema_values() {
        let schema = json!({ "properties": { "type": { "enum": ["contextCompaction"] } } });
        assert!(schema_contains(&schema, "contextCompaction"));
        assert!(!schema_contains(&schema, "turn/steer"));
        assert!(!schema_contains(
            &json!({ "description": "turn/steer exists" }),
            "turn/steer"
        ));
    }

    #[test]
    fn fake_turn_exercises_recovery_and_receipt_through_run_turn() {
        fn scenario(
            signal: bool,
            steer: bool,
            events: usize,
            fail_steer: bool,
            original: Option<&str>,
        ) -> (bool, Vec<Value>, Vec<Value>, Option<String>) {
            fn finish(shared: &Shared) {
                shared.dispatch(json!({ "method": "item/completed", "params": {
                    "threadId": "thread", "turnId": "turn",
                    "item": { "type": "agentMessage", "text": "Finished." }
                }}));
                shared.dispatch(json!({ "method": "turn/completed", "params": {
                    "threadId": "thread", "turn": { "id": "turn", "status": "completed" }
                }}));
            }
            let root = std::env::temp_dir().join(format!(
                "gateway-turn-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            assert!(Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success());
            let server =
                AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
            *server.turn_clock.lock().unwrap() = Some(Arc::new(Mutex::new(Instant::now())));
            *server.capabilities.lock().unwrap() = ProtocolCapabilities {
                compaction: signal,
                steer,
            };
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&calls);
            let shared = Arc::clone(&server.shared);
            *server.fake_send.lock().unwrap() =
                Some(Box::new(move |method, params| match method {
                    "config/read" => Ok(json!({ "config": {} })),
                    "thread/resume" => Ok(json!({ "thread": { "id": "thread" } })),
                    "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
                    "turn/start" => {
                        for id in 0..events {
                            shared.dispatch(json!({ "method": "item/completed", "params": {
                                "threadId": "thread", "turnId": "turn",
                                "item": { "type": "contextCompaction", "id": id.to_string() }
                            }}));
                        }
                        if !steer {
                            finish(&shared);
                        }
                        Ok(json!({ "turn": { "id": "turn" } }))
                    }
                    "turn/steer" => {
                        let is_warning = params["input"][0]["text"] == TIME_WARNING;
                        recorded.lock().unwrap().push(params);
                        if fail_steer {
                            Err(TurnFailed::new("failed", "refused"))
                        } else {
                            if is_warning {
                                finish(&shared);
                            }
                            Ok(json!({ "turnId": "turn" }))
                        }
                    }
                    "thread/archive" => Ok(json!({})),
                    _ => panic!("unexpected fake request {method}"),
                }));
            let mut receipts = Vec::new();
            let mut note = None;
            let mut on_thread = |_: &str, _: &Value| {};
            let mut on_request = || Ok(());
            let mut on_start = || {};
            let mut on_receipt = |receipt: &Value| {
                receipts.push(receipt.clone());
                Ok(())
            };
            let mut on_recovery = |value: Option<&str>| {
                note = value.map(str::to_owned);
                Ok(())
            };
            let mut on_tokens = |_: &Value| Ok(());
            let original_input = original.map(|text| turn_input(text, &[]));
            let result = server.run_turn(
                if original.is_some() {
                    "short continuation"
                } else {
                    "task and attachment"
                },
                &json!({ "mode": "work" }),
                "model",
                "medium",
                &root,
                &[],
                original_input.as_deref(),
                Some("thread"),
                true,
                Duration::from_secs(1),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_request,
                    on_turn_start: &mut on_start,
                    on_turn_receipt: &mut on_receipt,
                    on_compaction_recovery: &mut on_recovery,
                    on_tokens: &mut on_tokens,
                },
            );
            let succeeded = match result {
                Ok(output) => {
                    assert_eq!(output.text, "Finished.");
                    true
                }
                Err(error) => {
                    assert!(error.message.contains("turn/steer") && error.message.contains("turn"));
                    false
                }
            };
            let calls = calls.lock().unwrap().clone();
            fs::remove_dir_all(root).unwrap();
            (succeeded, calls, receipts, note)
        }
        let (ok, calls, receipts, note) = scenario(true, true, 2, false, None);
        assert!(ok);
        assert_eq!(calls.len(), 3);
        assert!(calls
            .iter()
            .all(|call| call["threadId"] == "thread" && call["expectedTurnId"] == "turn"));
        assert_eq!(calls[0]["input"][0]["text"], "task and attachment");
        assert_eq!(calls[1]["input"][0]["text"], TIME_WARNING);
        assert_eq!(calls[2]["input"][0]["text"], "task and attachment");
        assert_eq!(receipts.last().unwrap()["compactions"], 2);
        assert_eq!(receipts.last().unwrap()["endReason"], "completed");
        assert!(receipts.last().unwrap()["requestCount"].is_null());
        assert_eq!(note, None);
        let (ok, calls, _, _) = scenario(
            true,
            true,
            1,
            false,
            Some("original task and screened attachment"),
        );
        assert!(ok);
        assert_eq!(
            calls[0]["input"][0]["text"],
            "original task and screened attachment"
        );
        let (ok, calls, receipts, _) = scenario(true, true, 1, true, None);
        assert!(!ok);
        assert_eq!(calls.len(), 1);
        assert_eq!(receipts.last().unwrap()["endReason"], "failed");
        let (ok, calls, receipts, note) = scenario(false, false, 1, false, None);
        assert!(ok && calls.is_empty());
        assert!(receipts.last().unwrap()["compactions"].is_null());
        assert_eq!(note.as_deref(), Some("compaction_signal_undeclared"));
        let (ok, _, receipts, _) = scenario(true, true, 0, false, None);
        assert!(ok);
        assert_eq!(receipts.last().unwrap()["compactions"], 0);
    }

    #[test]
    fn warning_and_timeout_preserve_observations() {
        assert_eq!(
            warning_after(Duration::from_secs(1800)),
            Duration::from_secs(1620)
        );
        assert_eq!(
            warning_after(Duration::from_secs(3600)),
            Duration::from_secs(3240)
        );
        for (steering, fail_warning, complete_on_failure) in [
            (true, false, false),
            (false, false, false),
            (true, true, true),
            (true, true, false),
        ] {
            let root = std::env::temp_dir().join(format!(
                "warning-turn-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            assert!(Command::new("git")
                .args(["init", "-q"])
                .arg(&root)
                .status()
                .unwrap()
                .success());
            let server =
                AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
            *server.capabilities.lock().unwrap() = ProtocolCapabilities {
                compaction: true,
                steer: steering,
            };
            let clock = Arc::new(Mutex::new(Instant::now()));
            let deadline = *clock.lock().unwrap() + Duration::from_secs(10);
            *server.turn_clock.lock().unwrap() = Some(Arc::clone(&clock));
            let steer_clock = Arc::clone(&clock);
            let shared = Arc::clone(&server.shared);
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&calls);
            *server.fake_send.lock().unwrap() = Some(Box::new(
                move |method, params| match method {
                    "config/read" => Ok(json!({ "config": {} })),
                    "thread/resume" => Ok(json!({ "thread": { "id": "thread" } })),
                    "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
                    "turn/start" => {
                        for item in [
                            json!({ "type": "contextCompaction", "id": "compact" }),
                            json!({ "type": "mcpToolCall", "id": "failure", "status": "failed" }),
                            json!({ "type": "mcpToolCall", "id": "failure", "status": "failed" }),
                        ] {
                            shared.dispatch(json!({ "method": "item/completed", "params": { "threadId": "thread", "turnId": "turn", "item": item } }));
                        }
                        shared.dispatch(json!({ "method": "thread/tokenUsage/updated", "params": {
                        "threadId": "thread", "turnId": "turn", "tokenUsage": {
                            "total": { "inputTokens": 117, "cachedInputTokens": 48, "outputTokens": 24, "reasoningOutputTokens": 7 },
                            "last": { "inputTokens": 17, "cachedInputTokens": 8, "outputTokens": 4, "reasoningOutputTokens": 2 }
                        }
                    }}));
                        Ok(json!({ "turn": { "id": "turn" } }))
                    }
                    "turn/steer" => {
                        let is_warning = params["input"][0]["text"] == TIME_WARNING;
                        if is_warning {
                            *steer_clock.lock().unwrap() = deadline;
                        }
                        recorded.lock().unwrap().push(params);
                        if fail_warning && is_warning {
                            if complete_on_failure {
                                shared.dispatch(json!({ "method": "item/completed", "params": { "threadId": "thread", "turnId": "turn",
                                "item": { "type": "agentMessage", "text": "Finished in time." } } }));
                            }
                            shared.dispatch(json!({ "method": "turn/completed", "params": { "threadId": "thread",
                            "turn": { "id": if complete_on_failure { "turn" } else { "other" }, "status": "completed" } } }));
                            Err(TurnFailed::new("failed", "steering unavailable"))
                        } else {
                            Ok(json!({ "turnId": "turn" }))
                        }
                    }
                    "turn/interrupt" => Ok(json!({})),
                    "thread/archive" => Ok(json!({})),
                    _ => panic!("unexpected fake request {method}"),
                },
            ));
            let mut receipts = Vec::new();
            let mut usage = Value::Null;
            let mut on_thread = |_: &str, _: &Value| {};
            let mut on_request = || Ok(());
            let mut on_start = || {};
            let mut on_receipt = |value: &Value| {
                if !steering && !value["requestCount"].is_null() {
                    *clock.lock().unwrap() = deadline;
                }
                receipts.push(value.clone());
                Ok(())
            };
            let mut on_recovery = |_: Option<&str>| Ok(());
            let mut on_tokens = |value: &Value| {
                usage = value.clone();
                Ok(())
            };
            let result = server.run_turn(
                "task",
                &json!({ "mode": "work" }),
                "model",
                "medium",
                &root,
                &[],
                None,
                Some("thread"),
                true,
                Duration::from_secs(10),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_request,
                    on_turn_start: &mut on_start,
                    on_turn_receipt: &mut on_receipt,
                    on_compaction_recovery: &mut on_recovery,
                    on_tokens: &mut on_tokens,
                },
            );
            if complete_on_failure {
                assert_eq!(result.ok().unwrap().text, "Finished in time.");
            } else {
                assert_eq!(result.err().unwrap().code, "timeout");
            }
            assert_eq!(usage["inputTokens"], 117);
            let receipt = receipts.last().unwrap();
            assert_eq!(receipt["compactions"], 1);
            assert_eq!(receipt["toolRouterFailures"], 1);
            assert_eq!(receipt["requestCount"], 1);
            assert_eq!(receipt["inputUnits"], 17);
            assert_eq!(receipt["cachedInputUnits"], 8);
            assert_eq!(receipt["outputUnits"], 4);
            assert_eq!(receipt["reasoningUnits"], 2);
            assert_eq!(receipt["usageSource"], "thread/tokenUsage/updated");
            assert_eq!(
                receipt["endReason"],
                if complete_on_failure {
                    "completed"
                } else {
                    "timed_out"
                }
            );
            let calls = calls.lock().unwrap();
            if steering {
                assert_eq!(calls.len(), 2);
                assert_eq!(calls[0]["input"][0]["text"], "task");
                assert_eq!(calls[1]["input"][0]["text"], TIME_WARNING);
                assert_eq!(
                    receipt["timeLimitWarning"],
                    if complete_on_failure {
                        Value::Null
                    } else if fail_warning {
                        json!("failed")
                    } else {
                        json!(true)
                    }
                );
            } else {
                assert!(calls.is_empty());
                assert!(receipt["timeLimitWarning"].is_null());
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn warning_is_sent_during_queued_notifications() {
        fn scenario(
            steering: bool,
            early: bool,
            conflicting_first: bool,
            timeout: Duration,
        ) -> (Vec<Value>, Vec<u64>, Value) {
            let root = std::env::temp_dir();
            let server =
                AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
            *server.turn_clock.lock().unwrap() = Some(Arc::new(Mutex::new(Instant::now())));
            *server.capabilities.lock().unwrap() = ProtocolCapabilities {
                compaction: true,
                steer: steering,
            };
            let shared = Arc::clone(&server.shared);
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&calls);
            let receipt_count = Arc::new(AtomicU64::new(0));
            let observed_count = Arc::clone(&receipt_count);
            let warning_counts = Arc::new(Mutex::new(Vec::new()));
            let recorded_counts = Arc::clone(&warning_counts);
            *server.fake_send.lock().unwrap() = Some(Box::new(
                move |method, params| match method {
                    "config/read" => Ok(json!({ "config": {} })),
                    "thread/resume" => Ok(json!({ "thread": { "id": "thread" } })),
                    "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
                    "turn/start" => {
                        if !early {
                            if conflicting_first {
                                shared.dispatch(json!({ "method": "item/completed", "params": {
                                "threadId": "thread", "turnId": "other", "item": { "type": "other" }
                            }}));
                            }
                            shared.dispatch(json!({ "method": "item/completed", "params": {
                                "threadId": "thread", "turnId": "turn",
                                "item": { "type": "contextCompaction", "id": "compact" }
                            }}));
                            for id in 0..12 {
                                shared.dispatch(json!({ "method": "item/completed", "params": {
                                "threadId": "thread", "turnId": "turn", "item": { "type": "other", "id": id }
                            }}));
                            }
                        }
                        if early || !steering {
                            shared.dispatch(json!({ "method": "turn/completed", "params": {
                            "threadId": "thread", "turn": { "id": "turn", "status": "completed" }
                        }}));
                        }
                        Ok(json!({ "turn": { "id": "turn" } }))
                    }
                    "turn/steer" => {
                        let is_warning = params["input"][0]["text"] == TIME_WARNING;
                        recorded.lock().unwrap().push(params);
                        if is_warning {
                            recorded_counts
                                .lock()
                                .unwrap()
                                .push(observed_count.load(Ordering::SeqCst));
                            shared.dispatch(json!({ "method": "turn/completed", "params": {
                            "threadId": "thread", "turn": { "id": "turn", "status": "completed" }
                        }}));
                        }
                        Ok(json!({ "turnId": "turn" }))
                    }
                    "thread/archive" => Ok(json!({})),
                    _ => panic!("unexpected fake request {method}"),
                },
            ));
            let mut receipts = Vec::new();
            let mut on_thread = |_: &str, _: &Value| {};
            let mut on_request = || Ok(());
            let mut on_start = || {};
            let mut on_receipt = |value: &Value| {
                receipt_count.fetch_add(1, Ordering::SeqCst);
                receipts.push(value.clone());
                Ok(())
            };
            let mut on_recovery = |_: Option<&str>| Ok(());
            let mut on_tokens = |_: &Value| Ok(());
            server
                .run_turn(
                    "task",
                    &json!({ "mode": "work" }),
                    "model",
                    "medium",
                    &root,
                    &[],
                    None,
                    Some("thread"),
                    true,
                    timeout,
                    TurnHooks {
                        on_thread: &mut on_thread,
                        on_turn_request: &mut on_request,
                        on_turn_start: &mut on_start,
                        on_turn_receipt: &mut on_receipt,
                        on_compaction_recovery: &mut on_recovery,
                        on_tokens: &mut on_tokens,
                    },
                )
                .unwrap();
            let calls = calls.lock().unwrap().clone();
            let warning_counts = warning_counts.lock().unwrap().clone();
            (calls, warning_counts, receipts.last().unwrap().clone())
        }

        let (calls, warning_counts, receipt) = scenario(true, false, false, Duration::from_secs(5));
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["input"][0]["text"], "task");
        assert_eq!(calls[1]["input"][0]["text"], TIME_WARNING);
        assert_eq!(warning_counts, vec![2]);
        assert_eq!(receipt["timeLimitWarning"], true);
        assert_eq!(receipt["endReason"], "completed");

        let (calls, warning_counts, _) = scenario(true, false, true, Duration::from_secs(5));
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["input"][0]["text"], TIME_WARNING);
        assert_eq!(calls[1]["input"][0]["text"], "task");
        assert_eq!(warning_counts, vec![1]);

        let (calls, _, receipt) = scenario(false, false, false, Duration::from_secs(5));
        assert!(calls.is_empty());
        assert!(receipt["timeLimitWarning"].is_null());
        for timeout in [Duration::from_secs(5), Duration::from_secs(3600)] {
            let (calls, _, receipt) = scenario(true, true, false, timeout);
            assert!(calls.is_empty());
            assert!(receipt["timeLimitWarning"].is_null());
        }
    }

    #[test]
    fn queued_completion_takes_priority_over_the_warning() {
        let root = std::env::temp_dir();
        let server = AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
        *server.capabilities.lock().unwrap() = ProtocolCapabilities {
            compaction: true,
            steer: true,
        };
        let shared = Arc::clone(&server.shared);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        *server.fake_send.lock().unwrap() = Some(Box::new(move |method, params| match method {
            "config/read" => Ok(json!({ "config": {} })),
            "thread/resume" => Ok(json!({ "thread": { "id": "thread" } })),
            "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
            "turn/start" => {
                for message in [
                    json!({ "method": "item/completed", "params": { "threadId": "thread", "turnId": "turn", "item": { "type": "other" } } }),
                    json!({ "method": "turn/completed", "params": { "threadId": "thread", "turn": { "id": "other", "status": "completed" } } }),
                    json!({ "method": "item/completed", "params": { "threadId": "thread", "turnId": "turn", "item": { "type": "agentMessage", "text": "Final answer" } } }),
                    json!({ "method": "turn/completed", "params": { "threadId": "thread", "turn": { "id": "turn", "status": "completed", "durationMs": 7 } } }),
                ] {
                    shared.dispatch(message);
                }
                Ok(json!({ "turn": { "id": "turn" } }))
            }
            "turn/steer" => {
                recorded.lock().unwrap().push(params);
                Ok(json!({ "turnId": "turn" }))
            }
            "thread/archive" => Ok(json!({})),
            _ => panic!("unexpected fake request {method}"),
        }));
        let mut receipts = Vec::new();
        let mut on_thread = |_: &str, _: &Value| {};
        let mut on_request = || Ok(());
        let mut on_start = || {};
        let mut on_receipt = |value: &Value| {
            receipts.push(value.clone());
            Ok(())
        };
        let mut on_recovery = |_: Option<&str>| Ok(());
        let mut on_tokens = |_: &Value| Ok(());
        let result = server
            .run_turn(
                "task",
                &json!({ "mode": "work" }),
                "model",
                "medium",
                &root,
                &[],
                None,
                Some("thread"),
                true,
                Duration::from_secs(5),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_request,
                    on_turn_start: &mut on_start,
                    on_turn_receipt: &mut on_receipt,
                    on_compaction_recovery: &mut on_recovery,
                    on_tokens: &mut on_tokens,
                },
            )
            .unwrap();
        assert_eq!(result.text, "Final answer");
        assert_eq!(result.duration_ms, 7);
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(receipts.last().unwrap()["endReason"], "completed");
        assert!(receipts.last().unwrap()["timeLimitWarning"].is_null());
        let foreign = VecDeque::from([json!({ "method": "turn/completed", "params": {
            "threadId": "thread", "turn": { "id": "other", "status": "completed" }
        }})]);
        assert!(!queued_completion(&foreign, "turn"));
    }

    #[test]
    fn continuous_notifications_do_not_postpone_warning_until_timeout() {
        let root = std::env::temp_dir();
        let server = AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
        *server.capabilities.lock().unwrap() = ProtocolCapabilities {
            compaction: true,
            steer: true,
        };
        let clock = Arc::new(Mutex::new(Instant::now()));
        let start = *clock.lock().unwrap();
        let timeout = Duration::from_secs(1000);
        *server.turn_clock.lock().unwrap() = Some(Arc::clone(&clock));
        let steer_clock = Arc::clone(&clock);
        let shared = Arc::clone(&server.shared);
        let hook_shared = Arc::clone(&shared);
        let warnings = Arc::new(AtomicU64::new(0));
        let recorded = Arc::clone(&warnings);
        *server.fake_send.lock().unwrap() = Some(Box::new(move |method, _| match method {
            "config/read" => Ok(json!({ "config": {} })),
            "thread/resume" => Ok(json!({ "thread": { "id": "thread" } })),
            "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
            "turn/start" => Ok(json!({ "turn": { "id": "turn" } })),
            "turn/steer" => {
                recorded.fetch_add(1, Ordering::SeqCst);
                *steer_clock.lock().unwrap() = start + timeout;
                Ok(json!({ "turnId": "turn" }))
            }
            "turn/interrupt" => Ok(json!({})),
            "thread/archive" => Ok(json!({})),
            _ => panic!("unexpected fake request {method}"),
        }));
        let mut receipts = Vec::new();
        let mut on_thread = |_: &str, _: &Value| {};
        let mut on_request = || Ok(());
        let mut on_start = || {};
        let mut on_receipt = |value: &Value| {
            if warnings.load(Ordering::SeqCst) == 0 {
                hook_shared.dispatch(json!({ "method": "item/completed", "params": {
                    "threadId": "thread", "turnId": "turn", "item": { "type": "other" }
                }}));
                if !receipts.is_empty() {
                    *clock.lock().unwrap() = start + warning_after(timeout);
                }
            }
            receipts.push(value.clone());
            Ok(())
        };
        let mut on_recovery = |_: Option<&str>| Ok(());
        let mut on_tokens = |_: &Value| Ok(());
        let result = server.run_turn(
            "task",
            &json!({ "mode": "work" }),
            "model",
            "medium",
            &root,
            &[],
            None,
            Some("thread"),
            true,
            timeout,
            TurnHooks {
                on_thread: &mut on_thread,
                on_turn_request: &mut on_request,
                on_turn_start: &mut on_start,
                on_turn_receipt: &mut on_receipt,
                on_compaction_recovery: &mut on_recovery,
                on_tokens: &mut on_tokens,
            },
        );
        assert_eq!(result.err().unwrap().code, "timeout");
        assert_eq!(warnings.load(Ordering::SeqCst), 1);
        assert_eq!(receipts.last().unwrap()["timeLimitWarning"], true);
        assert_eq!(receipts.last().unwrap()["endReason"], "timed_out");
    }

    #[test]
    fn finished_turn_rejection_does_not_record_a_warning_failure() {
        let root = std::env::temp_dir();
        let server = AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
        *server.turn_clock.lock().unwrap() = Some(Arc::new(Mutex::new(Instant::now())));
        *server.capabilities.lock().unwrap() = ProtocolCapabilities {
            compaction: true,
            steer: true,
        };
        let shared = Arc::clone(&server.shared);
        *server.fake_send.lock().unwrap() = Some(Box::new(move |method, _| match method {
            "config/read" => Ok(json!({ "config": {} })),
            "thread/resume" => Ok(json!({ "thread": { "id": "thread" } })),
            "mcpServerStatus/list" => Ok(json!({ "data": [], "nextCursor": null })),
            "turn/start" => Ok(json!({ "turn": { "id": "turn" } })),
            "turn/steer" => {
                shared.dispatch(json!({ "method": "item/completed", "params": { "threadId": "thread", "turnId": "turn", "item": { "type": "agentMessage", "text": "Finished" } } }));
                shared.dispatch(json!({ "method": "turn/completed", "params": { "threadId": "thread", "turn": { "id": "turn", "status": "completed" } } }));
                Err(TurnFailed::new("failed", "no active turn to steer"))
            }
            "thread/archive" => Ok(json!({})),
            _ => panic!("unexpected fake request {method}"),
        }));
        let mut receipts = Vec::new();
        let mut on_thread = |_: &str, _: &Value| {};
        let mut on_request = || Ok(());
        let mut on_start = || {};
        let mut on_receipt = |value: &Value| {
            receipts.push(value.clone());
            Ok(())
        };
        let mut on_recovery = |_: Option<&str>| Ok(());
        let mut on_tokens = |_: &Value| Ok(());
        let result = server
            .run_turn(
                "task",
                &json!({ "mode": "work" }),
                "model",
                "medium",
                &root,
                &[],
                None,
                Some("thread"),
                true,
                Duration::from_secs(5),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_request,
                    on_turn_start: &mut on_start,
                    on_turn_receipt: &mut on_receipt,
                    on_compaction_recovery: &mut on_recovery,
                    on_tokens: &mut on_tokens,
                },
            )
            .unwrap();
        assert_eq!(result.text, "Finished");
        assert!(receipts
            .iter()
            .all(|receipt| receipt["timeLimitWarning"].is_null()));
        assert_eq!(receipts.last().unwrap()["endReason"], "completed");
    }
}

/// Callbacks of a turn: before the request for the turn (an error stops it), once it is accepted, once the thread is open.
pub struct TurnHooks<'a> {
    pub on_thread: &'a mut dyn FnMut(&str, &Value),
    pub on_turn_request: &'a mut dyn FnMut() -> TurnResult<()>,
    pub on_turn_start: &'a mut dyn FnMut(),
    /// Persist the receipt on acceptance, during the turn, and when it ends.
    pub on_turn_receipt: &'a mut dyn FnMut(&Value) -> TurnResult<()>,
    pub on_compaction_recovery: &'a mut dyn FnMut(Option<&str>) -> TurnResult<()>,
    pub on_tokens: &'a mut dyn FnMut(&Value) -> TurnResult<()>,
}

/// One AppServer is one Codex process. It is started once and is not started again after it exited or was stopped.
pub struct AppServer {
    pub codex_bin: PathBuf,
    pub codex_home: PathBuf,
    pub cwd: PathBuf,
    pub role: Option<Value>,
    pub stderr_file: Option<PathBuf>,
    child: Mutex<Option<Child>>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    started: Mutex<Option<TurnResult<()>>>,
    capabilities: Mutex<ProtocolCapabilities>,
    resume_archived: Mutex<bool>,
    unsupported_housekeeping: Mutex<HashSet<String>>,
    archive_outcome: Mutex<Option<(bool, String)>>,
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    fake_send: Mutex<Option<Box<dyn FnMut(&str, Value) -> TurnResult<Value> + Send>>>,
    #[cfg(test)]
    turn_clock: Mutex<Option<Arc<Mutex<Instant>>>>,
    /// Shutdown: begun (no start after it) and finished (every stop() caller waits for it).
    life: Mutex<Life>,
    life_done: Condvar,
}

#[derive(Default)]
struct Life {
    stopping: bool,
    stopped: bool,
}

impl AppServer {
    pub fn new(
        codex_bin: &Path,
        codex_home: &Path,
        cwd: &Path,
        role: Option<Value>,
        stderr_file: Option<PathBuf>,
    ) -> Self {
        AppServer {
            codex_bin: codex_bin.to_path_buf(),
            codex_home: codex_home.to_path_buf(),
            cwd: cwd.to_path_buf(),
            role,
            stderr_file,
            child: Mutex::new(None),
            shared: Arc::new(Shared {
                stdin: Mutex::new(None),
                pending: Mutex::new(HashMap::new()),
                threads: Mutex::new(HashMap::new()),
                accounts: Mutex::new(Vec::new()),
                audit: Mutex::new(Audit::default()),
                on_audit: Mutex::new(None),
                gone: Mutex::new(false),
            }),
            next_id: AtomicU64::new(0),
            started: Mutex::new(None),
            capabilities: Mutex::new(ProtocolCapabilities::default()),
            resume_archived: Mutex::new(false),
            unsupported_housekeeping: Mutex::new(HashSet::new()),
            archive_outcome: Mutex::new(None),
            #[cfg(test)]
            fake_send: Mutex::new(None),
            #[cfg(test)]
            turn_clock: Mutex::new(None),
            life: Mutex::new(Life::default()),
            life_done: Condvar::new(),
        }
    }

    fn turn_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = self.turn_clock.lock().unwrap().as_ref() {
            return *clock.lock().unwrap();
        }
        Instant::now()
    }

    pub fn set_on_audit(&self, hook: AuditHook) {
        *self.shared.on_audit.lock().unwrap() = Some(hook);
    }

    pub fn snapshot(&self) -> Value {
        self.shared.snapshot()
    }

    pub fn set_resume_archived(&self, archived: bool) {
        *self.resume_archived.lock().unwrap() = archived;
    }

    pub fn archive_outcome(&self) -> Option<(bool, String)> {
        self.archive_outcome.lock().unwrap().clone()
    }

    fn housekeeping(&self, method: &str, thread_id: &str) -> TurnResult<Value> {
        if self
            .unsupported_housekeeping
            .lock()
            .unwrap()
            .contains(method)
        {
            return Err(TurnFailed::new("failed", "Method unsupported by Codex."));
        }
        // A blocked stdin write must be bounded too, not just the wait for the reply.
        #[cfg(test)]
        let fake = self.fake_send.lock().unwrap().is_some();
        #[cfg(not(test))]
        let fake = false;
        let result = if fake {
            self.send(
                method,
                json!({ "threadId": thread_id }),
                Duration::from_secs(2),
            )
        } else {
            let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
            let (tx, rx) = channel();
            self.shared
                .pending
                .lock()
                .unwrap()
                .insert(id, (method.to_string(), tx.clone()));
            let shared = Arc::clone(&self.shared);
            let message =
                json!({ "id": id, "method": method, "params": { "threadId": thread_id } });
            thread::spawn(move || {
                if shared.write(&message).is_err() {
                    let _ = tx.send(Err(json!({ "__gone__": true })));
                }
            });
            let reply = rx.recv_timeout(Duration::from_secs(2));
            self.shared.pending.lock().unwrap().remove(&id);
            match reply {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) if error.get("__gone__").is_some() => {
                    Err(TurnFailed::new("unknown", "The Codex process exited."))
                }
                Ok(Err(error)) => {
                    let mut failed = TurnFailed::new(
                        "failed",
                        format!("{method}: {}", error["message"].as_str().unwrap_or("error")),
                    );
                    failed.rpc = Some(error);
                    Err(failed)
                }
                Err(_) => Err(TurnFailed::new(
                    "timeout",
                    format!("Codex did not answer {method}."),
                )),
            }
        };
        if result
            .as_ref()
            .err()
            .and_then(|e| e.rpc.as_ref())
            .is_some_and(|rpc| rpc["code"] == -32601)
        {
            self.unsupported_housekeeping
                .lock()
                .unwrap()
                .insert(method.to_string());
        }
        result
    }

    /// Account-level notifications of this process (`account/login/completed`, `account/updated`, ...) as
    /// `{method, params}`, and `{"method": "__gone__"}` once the process has exited or was stopped. Subscribe before
    /// the request whose outcome arrives as a notification, so a notification that comes before its answer is kept.
    /// A subscription made after the process is gone gets `__gone__` at once.
    pub fn subscribe_account(&self) -> Receiver<Value> {
        let (tx, rx) = channel();
        self.shared.accounts.lock().unwrap().push(tx.clone());
        if *self.shared.gone.lock().unwrap() {
            let _ = tx.send(json!({ "method": "__gone__", "params": {} }));
        }
        rx
    }

    /// A feature to disable that this Codex does not know is skipped; a feature the role enables must exist.
    /// Called with the child lock held, so the feature probe, like Codex itself, starts only before shutdown and
    /// shutdown waits for it to be killed and reaped. The probe is recorded through the same hooks as Codex.
    fn arguments(
        &self,
        before_spawn: &mut dyn FnMut() -> TurnResult<()>,
        on_spawn: &mut dyn FnMut(Option<u32>) -> TurnResult<()>,
    ) -> TurnResult<Vec<String>> {
        let known = supported_features(
            &self.codex_bin,
            &self.codex_home,
            &|| self.life.lock().unwrap().stopping,
            before_spawn,
            on_spawn,
        )?;
        let (settings, disable, enable) = launch_flags(self.role.as_ref());
        let mut args = vec!["app-server".to_string()];
        for s in settings {
            args.push("-c".into());
            args.push(s);
        }
        for f in disable {
            if known.as_ref().map(|k| k.contains(&f)).unwrap_or(true) {
                args.push("--disable".into());
                args.push(f);
            }
        }
        for f in enable {
            if known.as_ref().is_some_and(|k| !k.contains(&f)) {
                return Err(TurnFailed::new(
                    "failed",
                    format!("The installed Codex has no feature {f}; the model was not called."),
                ));
            }
            args.push("--enable".into());
            args.push(f);
        }
        Ok(args)
    }

    /// Starts Codex once. `before_spawn` runs right before the process is created (an error: no process);
    /// `on_spawn` gets the pid, or None when none came to be.
    pub fn start(
        &self,
        before_spawn: &mut dyn FnMut() -> TurnResult<()>,
        on_spawn: &mut dyn FnMut(Option<u32>) -> TurnResult<()>,
    ) -> TurnResult<()> {
        let mut started = self.started.lock().unwrap();
        if let Some(done) = started.clone() {
            return done;
        }
        let result = self.start_once(before_spawn, on_spawn);
        *started = Some(result.clone());
        result
    }

    /// Starts Codex once. `before_spawn` runs right before the process is created (an error: no process);
    /// `on_spawn` gets the pid, or None when none came to be; an error from it stops the process before any request.
    /// Spawning and registering the child happen under the child lock, which stop() takes before it kills, and after
    /// shutdown has begun no process is started.
    fn start_once(
        &self,
        before_spawn: &mut dyn FnMut() -> TurnResult<()>,
        on_spawn: &mut dyn FnMut(Option<u32>) -> TurnResult<()>,
    ) -> TurnResult<()> {
        let cancelled = || TurnFailed::new("unknown", "The Codex process was stopped.");
        if self.life.lock().unwrap().stopping {
            return Err(cancelled());
        }
        let mut slot = self.child.lock().unwrap();
        if self.life.lock().unwrap().stopping {
            return Err(cancelled());
        }
        let args = self.arguments(before_spawn, on_spawn)?;
        *self.capabilities.lock().unwrap() = protocol_capabilities(
            &self.codex_bin,
            &self.codex_home,
            &|| self.life.lock().unwrap().stopping,
            before_spawn,
            on_spawn,
        )?;
        let mut command = launcher(&self.codex_bin);
        command
            .args(&args)
            .current_dir(&self.cwd)
            .env_clear()
            .envs(environment(&self.codex_home));
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let stderr = match &self.stderr_file {
            Some(file) => fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(file)
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::null()),
            None => Stdio::null(),
        };
        command.stderr(stderr);
        no_window(&mut command);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let stdout = {
            if self.life.lock().unwrap().stopping {
                return Err(cancelled());
            }
            before_spawn().map_err(|e| {
                TurnFailed::new(
                    "failed",
                    format!(
                        "The Codex process could not be recorded: {}; the model was not called.",
                        e.message
                    ),
                )
            })?;
            let mut child = match command.spawn() {
                Ok(c) => c,
                Err(error) => {
                    let _ = on_spawn(None);
                    return Err(TurnFailed::new(
                        "failed",
                        format!("Codex could not be started: {error}; the model was not called."),
                    ));
                }
            };
            let pid = child.id();
            *self.shared.stdin.lock().unwrap() = child.stdin.take();
            let stdout = child.stdout.take().expect("piped stdout");
            *slot = Some(child);
            // A process the job could not take note of is not used: it is stopped before any request.
            if let Err(error) = on_spawn(Some(pid)) {
                drop(slot);
                self.stop();
                return Err(TurnFailed::new(
                    "failed",
                    format!(
                        "The Codex process could not be recorded: {}; the model was not called.",
                        error.message
                    ),
                ));
            }
            stdout
        };
        // Registered: the lock goes before any request, since stop() on a failed initialize takes it.
        drop(slot);
        let shared = Arc::clone(&self.shared);
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(message) = serde_json::from_str::<Value>(&line) {
                    shared.dispatch(message);
                }
            }
            shared.drop_all();
        });
        let info = json!({ "clientInfo": { "name": CLIENT_NAME, "version": CLIENT_VERSION } });
        match self.request("initialize", info, Duration::from_secs(60)) {
            Ok(_) => self
                .shared
                .write(&json!({ "method": "initialized", "params": {} })),
            Err(error) => {
                self.stop();
                Err(TurnFailed::new(
                    "failed",
                    format!(
                        "Codex did not start: {} The model was not called.",
                        error.message
                    ),
                ))
            }
        }
    }

    fn request(&self, method: &str, params: Value, timeout: Duration) -> TurnResult<Value> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = channel();
        self.shared
            .pending
            .lock()
            .unwrap()
            .insert(id, (method.to_string(), tx));
        if *self.shared.gone.lock().unwrap() {
            self.shared.pending.lock().unwrap().remove(&id);
            return Err(TurnFailed::new("unknown", "The Codex process exited."));
        }
        if let Err(error) = self
            .shared
            .write(&json!({ "id": id, "method": method, "params": params }))
        {
            self.shared.pending.lock().unwrap().remove(&id);
            return Err(error);
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(error)) if error.get("__gone__").is_some() => {
                Err(TurnFailed::new("unknown", "The Codex process exited."))
            }
            Ok(Err(error)) => {
                let text = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("error");
                let mut failed = TurnFailed::new("failed", format!("{method}: {text}"));
                failed.rpc = Some(error.clone());
                Err(failed)
            }
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                self.shared.pending.lock().unwrap().remove(&id);
                Err(TurnFailed::new(
                    "timeout",
                    format!("Codex did not answer {method}."),
                ))
            }
        }
    }

    /// A request after the process is started (starting it without hooks when needed).
    pub fn send(&self, method: &str, params: Value, timeout: Duration) -> TurnResult<Value> {
        #[cfg(test)]
        if let Some(fake) = self.fake_send.lock().unwrap().as_mut() {
            return fake(method, params);
        }
        self.start(&mut || Ok(()), &mut |_| Ok(()))?;
        self.request(method, params, timeout)
    }

    pub fn account(&self) -> TurnResult<Value> {
        Ok(self
            .send("account/read", json!({}), Duration::from_secs(60))?
            .get("account")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub fn rate_limits(&self) -> TurnResult<Value> {
        self.send(
            "account/rateLimits/read",
            json!({}),
            Duration::from_secs(60),
        )
    }

    fn server_statuses(&self, thread_id: &str) -> TurnResult<Vec<Value>> {
        let mut all = Vec::new();
        let mut cursor: Option<Value> = None;
        loop {
            let mut params = json!({ "threadId": thread_id, "detail": "toolsAndAuthOnly" });
            if let Some(c) = &cursor {
                params["cursor"] = c.clone();
            }
            let page = self.send("mcpServerStatus/list", params, Duration::from_secs(60))?;
            all.extend(
                page.get("data")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            );
            cursor = page.get("nextCursor").filter(|c| !c.is_null()).cloned();
            if cursor.is_none() {
                return Ok(all);
            }
        }
    }

    /// Opens the thread of the role and proves its MCP servers: every server the role lists is connected and no
    /// other server is.
    pub fn open_thread(
        &self,
        role: &Value,
        model: &str,
        cwd: &Path,
        ephemeral: bool,
        thread_id: Option<&str>,
    ) -> TurnResult<OpenedThread> {
        let work = role.get("mode").and_then(Value::as_str) == Some("work");
        let allowed: Vec<String> = if work {
            role.get("mcpServers")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            vec![]
        };
        let mut config: Map<String, Value> = if work {
            role.get("config")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default()
        } else {
            Map::new()
        };
        let read = self.send(
            "config/read",
            json!({ "cwd": cwd.display().to_string() }),
            Duration::from_secs(60),
        )?;
        let configured: Vec<String> = read
            .get("config")
            .and_then(|c| c.get("mcp_servers"))
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        for name in configured {
            if allowed.contains(&name) {
                continue;
            }
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(TurnFailed::new("failed", format!("MCP server \"{name}\" cannot be switched off by name; the model was not called.")));
            }
            config.insert(format!("mcp_servers.{name}.enabled"), json!(false));
        }
        let sandbox = if work {
            role.get("sandbox").cloned().unwrap_or(json!("read-only"))
        } else {
            json!("read-only")
        };
        let mut params = json!({ "cwd": cwd.display().to_string(), "model": model, "config": config, "approvalPolicy": "never", "sandbox": sandbox });
        let kind = role.get("kind").and_then(Value::as_str).unwrap_or("text");
        let windows_verification = if work && cfg!(windows) {
            "Use focused checks in this work session. If a program exits with STATUS_DLL_INIT_FAILED (0xC0000142, 3221225794 or -1073741502), record the command and exit code as a startup failure and leave its checks unverified. Treat EPERM while creating a test fixture link as a missing environment prerequisite. The lead runs the declared full verification on the candidate with the project runner."
        } else {
            ""
        };
        let frame: Vec<&str> = [
            if kind == "image" {
                IMAGE_INSTRUCTIONS
            } else {
                ""
            },
            role.get("instructions")
                .and_then(Value::as_str)
                .unwrap_or(""),
            windows_verification,
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect();
        if !frame.is_empty() {
            params["developerInstructions"] = json!(frame.join("\n\n"));
        }
        if !work {
            params["baseInstructions"] = json!(BASE_INSTRUCTIONS);
        }
        let opened = match thread_id {
            Some(id) => {
                params["threadId"] = json!(id);
                if !ephemeral && *self.resume_archived.lock().unwrap() {
                    let _ = self.housekeeping("thread/unarchive", id);
                }
                let first = self.send("thread/resume", params.clone(), Duration::from_secs(60));
                match first {
                    Err(error)
                        if !ephemeral
                            && error
                                .rpc
                                .as_ref()
                                .and_then(|rpc| rpc["message"].as_str())
                                .is_some_and(|message| message.contains(" is archived.")) =>
                    {
                        let _ = self.housekeeping("thread/unarchive", id);
                        self.send("thread/resume", params, Duration::from_secs(60))?
                    }
                    other => other?,
                }
            }
            None => {
                params["ephemeral"] = json!(ephemeral);
                params["serviceName"] = json!(CLIENT_NAME);
                self.send("thread/start", params, Duration::from_secs(60))?
            }
        };
        let id = opened_thread_id(&opened, thread_id)?;
        let mut servers = Map::new();
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let mut waiting = Vec::new();
            for status in self.server_statuses(&id)? {
                let name = status
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let runtime = status.get("runtimeStatus").cloned().unwrap_or(Value::Null);
                let text = runtime.as_str().unwrap_or("");
                let pending = runtime.is_null() || text == "starting" || text == "notStarted";
                let listed = allowed.contains(&name);
                if listed {
                    servers.insert(name.clone(), runtime.clone());
                }
                if pending {
                    waiting.push(name);
                } else if listed && text != "connected" {
                    return Err(TurnFailed::new(
                        "failed",
                        format!(
                            "MCP server {name} of the role is {text}; the model was not called."
                        ),
                    ));
                } else if !listed && text == "connected" {
                    return Err(TurnFailed::new("failed", format!("MCP server {name} is connected, but the role does not list it; the model was not called.")));
                }
            }
            let missing: Vec<&String> = allowed
                .iter()
                .filter(|n| !servers.contains_key(*n))
                .collect();
            if !missing.is_empty() {
                let names: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
                return Err(TurnFailed::new("failed", format!("MCP server {} of the role is not configured in this repository; the model was not called.", names.join(", "))));
            }
            if waiting.is_empty() {
                break;
            }
            if Instant::now() > deadline {
                return Err(TurnFailed::new(
                    "failed",
                    format!(
                        "MCP servers did not settle: {}; the model was not called.",
                        waiting.join(", ")
                    ),
                ));
            }
            thread::sleep(Duration::from_secs(1));
        }
        Ok(OpenedThread {
            thread_id: id,
            servers: Value::Object(servers),
            sandbox: opened.get("sandbox").cloned().unwrap_or(Value::Null),
            approval_policy: opened.get("approvalPolicy").cloned().unwrap_or(Value::Null),
            instruction_sources: opened
                .get("instructionSources")
                .cloned()
                .unwrap_or(json!([])),
        })
    }

    /// One model turn in the role. A turn that was asked for and neither accepted nor refused may have run.
    #[allow(clippy::too_many_arguments)]
    pub fn run_turn(
        &self,
        prompt: &str,
        role: &Value,
        model: &str,
        effort: &str,
        cwd: &Path,
        image_paths: &[PathBuf],
        recovery_input: Option<&[Value]>,
        resume_thread_id: Option<&str>,
        keep_thread: bool,
        timeout: Duration,
        hooks: TurnHooks<'_>,
    ) -> TurnResult<TurnOutput> {
        let work = role.get("mode").and_then(Value::as_str) == Some("work");
        let opened =
            self.open_thread(role, model, cwd, !(work && keep_thread), resume_thread_id)?;
        let thread_id = opened.thread_id.clone();
        (hooks.on_thread)(&thread_id, &opened.servers);
        let (tx, rx) = channel();
        self.shared
            .threads
            .lock()
            .unwrap()
            .insert(thread_id.clone(), tx);
        if *self.shared.gone.lock().unwrap() {
            let _ = self
                .shared
                .threads
                .lock()
                .unwrap()
                .get(&thread_id)
                .map(|t| t.send(json!({ "method": "__gone__" })));
        }
        let mut receipt: Option<Value> = None;
        let mut provider_status: Option<String> = None;
        let mut started_at: Option<Instant> = None;
        let mut elapsed_before_housekeeping = None;
        let mut safe_to_archive = true;
        let capabilities = *self.capabilities.lock().unwrap();
        let mut recovery =
            CompactionRecovery::new(work && capabilities.compaction, work && capabilities.steer);
        let result = (|| {
            if work {
                (hooks.on_compaction_recovery)(recovery.note())?;
            }
            let input = turn_input(prompt, image_paths);
            let restatement = recovery_input.unwrap_or(&input);
            let mut params = json!({ "threadId": thread_id, "input": input.clone(), "model": model, "effort": effort });
            if let Some(schema) = role.get("outputSchema").filter(|s| !s.is_null()) {
                params["outputSchema"] = schema.clone();
            }
            (hooks.on_turn_request)()?;
            // Until a refusal or completion arrives, the request may have started a turn.
            safe_to_archive = false;
            let accepted = self
                .send("turn/start", params, Duration::from_secs(60))
                .map_err(|e| {
                    if let Some(rpc) = &e.rpc {
                        safe_to_archive = true;
                        if classify_error(rpc) == SAFETY_BLOCKED {
                            return TurnFailed::new(SAFETY_BLOCKED, SAFETY_MESSAGE);
                        }
                        let rpc = rpc
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("error");
                        TurnFailed::new(
                            "failed",
                            format!("Codex refused the turn: {rpc}. The model was not called."),
                        )
                    } else {
                        e
                    }
                })?;
            (hooks.on_turn_start)();
            let turn_id = accepted
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if turn_id.is_empty() {
                return Err(TurnFailed::new(
                    "unknown",
                    "The turn was accepted without an identifier; its outcome is unknown.",
                ));
            }
            started_at = Some(Instant::now());
            receipt = Some(
                json!({ "turnId": turn_id, "model": null, "actualEffort": null,
                "elapsedMs": null, "requestCount": null, "inputUnits": null, "cachedInputUnits": null, "outputUnits": null,
                "reasoningUnits": null, "compactions": recovery.count, "toolRouterFailures": null,
                "endReason": "unknown", "providerEndReason": null, "usageSource": null, "unitKind": null }),
            );
            (hooks.on_turn_receipt)(receipt.as_ref().unwrap())?;
            let turn_start = self.turn_now();
            let deadline = turn_start + timeout;
            let warning_at = turn_start + warning_after(timeout);
            let mut warning_sent = false;
            let mut turn_usage = TurnUsage::new(resume_thread_id.is_some());
            let mut queued = VecDeque::new();
            let mut failed_tools = HashSet::new();
            let send_steer = |input: &[Value]| -> TurnResult<()> {
                let response = self.send(
                    "turn/steer",
                    steer_params(&thread_id, &turn_id, input),
                    deadline
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_secs(60)),
                )?;
                if response["turnId"].as_str() != Some(turn_id.as_str()) {
                    return Err(TurnFailed::new(
                        "failed",
                        "turn/steer returned a different or missing turnId",
                    ));
                }
                Ok(())
            };
            let (mut items, mut error, mut turn, mut tokens, mut gone) =
                (Vec::new(), Value::Null, Value::Null, Value::Null, false);
            loop {
                let next = if work && capabilities.steer && !warning_sent {
                    deadline.min(warning_at)
                } else {
                    deadline
                };
                let left = next.saturating_duration_since(self.turn_now());
                let received = match queued.pop_front() {
                    Some(message) => Ok(message),
                    None => rx.recv_timeout(left),
                };
                match received {
                    Ok(message) => {
                        let params = message.get("params").cloned().unwrap_or(json!({}));
                        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                        let conflicting = matches!(
                            method,
                            "item/completed"
                                | "thread/tokenUsage/updated"
                                | "turn/completed"
                                | "error"
                                | "model/rerouted"
                        ) && conflicts_with_turn(&message, &turn_id);
                        match if conflicting { "" } else { method } {
                            "model/rerouted" => {
                                record_model_reroute(receipt.as_mut().unwrap(), &message, &turn_id);
                                (hooks.on_turn_receipt)(receipt.as_ref().unwrap())?;
                            }
                            "item/completed" => {
                                let observed = recovery
                                    .observe(&message, &turn_id, || send_steer(restatement));
                                receipt.as_mut().unwrap()["compactions"] = json!(recovery.count);
                                let item = &params["item"];
                                if belongs_to_turn(&message, &turn_id)
                                    && item["type"] == "mcpToolCall"
                                    && item["status"] == "failed"
                                {
                                    if let Some(id) =
                                        item["id"].as_str().filter(|id| !id.is_empty())
                                    {
                                        failed_tools.insert(id.to_string());
                                        receipt.as_mut().unwrap()["toolRouterFailures"] =
                                            json!(failed_tools.len());
                                    }
                                }
                                (hooks.on_turn_receipt)(receipt.as_ref().unwrap())?;
                                observed?;
                                items.push(params.get("item").cloned().unwrap_or(json!({})))
                            }
                            "thread/tokenUsage/updated" => {
                                turn_usage
                                    .observe(&params["tokenUsage"], receipt.as_mut().unwrap());
                                tokens = params
                                    .get("tokenUsage")
                                    .and_then(|t| t.get("total"))
                                    .cloned()
                                    .unwrap_or(Value::Null);
                                if !tokens.is_null() {
                                    (hooks.on_tokens)(&tokens)?;
                                }
                                (hooks.on_turn_receipt)(receipt.as_ref().unwrap())?;
                            }
                            "error" => {
                                if classify_error(&params["error"]) == SAFETY_BLOCKED {
                                    return Err(TurnFailed::new(SAFETY_BLOCKED, SAFETY_MESSAGE));
                                }
                                if params["willRetry"] != true {
                                    error = params.get("error").cloned().unwrap_or(json!({}));
                                }
                            }
                            "turn/completed" => {
                                turn = params.get("turn").cloned().unwrap_or(json!({}));
                                safe_to_archive = true;
                                provider_status =
                                    turn.get("status").and_then(Value::as_str).map(String::from);
                                break;
                            }
                            "__gone__" => {
                                gone = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    Err(RecvTimeoutError::Timeout) if self.turn_now() < deadline => {}
                    Err(_) => {
                        let _ = self.send(
                            "turn/interrupt",
                            json!({ "threadId": thread_id, "turnId": turn_id }),
                            Duration::from_secs(10),
                        );
                        return Err(TurnFailed::new(
                            "timeout",
                            "The model did not finish in the allowed time.",
                        ));
                    }
                }
                let now = self.turn_now();
                if work
                    && capabilities.steer
                    && !warning_sent
                    && now >= warning_at
                    && now < deadline
                {
                    warning_sent = true;
                    snapshot_notifications(&self.shared, &rx, &mut queued);
                    if !queued_completion(&queued, &turn_id) {
                        let warning =
                            send_steer(&[json!({ "type": "text", "text": TIME_WARNING })]);
                        if warning.is_err() {
                            snapshot_notifications(&self.shared, &rx, &mut queued);
                        }
                        if !(warning.is_err() && queued_completion(&queued, &turn_id))
                            && !warning.as_ref().is_err_and(steer_turn_already_finished)
                        {
                            receipt.as_mut().unwrap()["timeLimitWarning"] = if warning.is_ok() {
                                json!(true)
                            } else {
                                json!("failed")
                            };
                            (hooks.on_turn_receipt)(receipt.as_ref().unwrap())?;
                        }
                    }
                }
            }
            if gone {
                return Err(TurnFailed::new(
                    "unknown",
                    "The Codex process exited during the turn; the outcome is unknown.",
                ));
            }
            let turn_error = turn.get("error").filter(|e| !e.is_null()).unwrap_or(&error);
            let status = turn.get("status").and_then(Value::as_str).unwrap_or("");
            if status != "completed" || !turn_error.is_null() {
                if classify_error(turn_error) == SAFETY_BLOCKED
                    || classify_error(&error) == SAFETY_BLOCKED
                {
                    return Err(TurnFailed::new(SAFETY_BLOCKED, SAFETY_MESSAGE));
                }
                let message = turn_error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| format!("The turn ended with status {status}."));
                return Err(TurnFailed::new(classify_error(turn_error), message));
            }
            let mut text = String::new();
            for item in &items {
                if item.get("type").and_then(Value::as_str) == Some("agentMessage")
                    && item.get("phase").and_then(Value::as_str) != Some("commentary")
                {
                    if let Some(t) = item
                        .get("text")
                        .and_then(Value::as_str)
                        .filter(|t| !t.is_empty())
                    {
                        text = t.to_string();
                    }
                }
            }
            let wanted = role.get("kind").and_then(Value::as_str) == Some("image");
            let mut images = Vec::new();
            for item in &items {
                if item.get("type").and_then(Value::as_str) != Some("imageGeneration") {
                    continue;
                }
                if let Some(failure) = item.get("failure").filter(|f| !f.is_null()) {
                    if !wanted {
                        continue;
                    }
                    let kind = failure
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("no reason given");
                    let mut failed = TurnFailed::new(
                        if kind == "usageLimitExceeded" {
                            "limited"
                        } else {
                            "failed"
                        },
                        format!("Codex did not make the image: {kind}."),
                    );
                    failed.resets_at = failure.get("resetsAt").cloned();
                    return Err(failed);
                }
                match image_bytes(item, &self.codex_home) {
                    Some(bytes) => images.push((
                        bytes,
                        item.get("revisedPrompt").cloned().unwrap_or(Value::Null),
                        item.get("generationId").cloned().unwrap_or(Value::Null),
                    )),
                    None if wanted
                        && item.get("status").and_then(Value::as_str) == Some("completed") =>
                    {
                        return Err(TurnFailed::new("failed", "Codex reported an image and the gateway could not reach its content as a PNG, JPEG or WebP. The turn ran and was spent."));
                    }
                    None => {}
                }
            }
            Ok(TurnOutput {
                text,
                images,
                tokens,
                duration_ms: turn.get("durationMs").cloned().unwrap_or(Value::Null),
            })
        })();
        if work
            && keep_thread
            && !safe_to_archive
            && started_at.is_some()
            && !*self.shared.gone.lock().unwrap()
        {
            elapsed_before_housekeeping = started_at.map(|start| start.elapsed());
            let turn_id = receipt
                .as_ref()
                .and_then(|value| value["turnId"].as_str())
                .unwrap_or("");
            let until = Instant::now() + Duration::from_secs(1);
            while let Ok(message) = rx.recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                if message["method"] == "turn/completed" && !conflicts_with_turn(&message, turn_id)
                {
                    safe_to_archive = true;
                    break;
                }
                if message["method"] == "__gone__" || Instant::now() >= until {
                    break;
                }
            }
        }
        self.shared.threads.lock().unwrap().remove(&thread_id);
        let mut receipt_result = Ok(());
        if let Some(mut receipt) = receipt {
            receipt["elapsedMs"] = json!(started_at.map(|start| {
                elapsed_before_housekeeping
                    .unwrap_or_else(|| start.elapsed())
                    .as_millis()
                    .min(u64::MAX as u128) as u64
            }));
            let end_reason = match provider_status.as_deref() {
                Some("completed") => "completed",
                Some("interrupted") => "interrupted",
                Some("yielded") => "yielded",
                Some("failed") => "failed",
                _ => match &result {
                    Err(error) if error.code == "timeout" => "timed_out",
                    Err(error) if error.code != "unknown" => "failed",
                    _ => "unknown",
                },
            };
            receipt["providerEndReason"] = json!(provider_status);
            receipt["endReason"] = json!(end_reason);
            receipt_result = (hooks.on_turn_receipt)(&receipt);
        }
        if work && keep_thread {
            let outcome = if !safe_to_archive || *self.shared.gone.lock().unwrap() {
                (false, "Turn did not end on a live connection.".to_string())
            } else {
                match self.housekeeping("thread/archive", &thread_id) {
                    Ok(_) => (true, String::new()),
                    Err(error) => (
                        false,
                        if error.rpc.as_ref().is_some_and(|rpc| rpc["code"] == -32601) {
                            "Archive method unsupported."
                        } else if error.code == "timeout" {
                            "Archive request timed out."
                        } else {
                            "Archive request failed."
                        }
                        .to_string(),
                    ),
                }
            };
            *self.archive_outcome.lock().unwrap() = Some(outcome);
        }
        receipt_result?;
        result
    }

    /// Ends the process: stdin is closed first when that does not wait on a writer, then the process tree is killed if
    /// it has not exited within 5 s. Killing needs only the pid, never the pipe, so a write blocked on a full pipe
    /// cannot hold shutdown up. Every caller returns only once the process is gone.
    pub fn stop(&self) {
        {
            let mut life = self.life.lock().unwrap();
            if life.stopping {
                while !life.stopped {
                    life = self.life_done.wait(life).unwrap();
                }
                return;
            }
            life.stopping = true;
        }
        // A start in progress finishes registering its child before this lock is ours.
        let mut guard = self.child.lock().unwrap();
        if let Some(child) = guard.as_mut() {
            if let Ok(mut stdin) = self.shared.stdin.try_lock() {
                *stdin = None;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(100))
                    }
                    _ => {
                        // The child is not reaped yet, so its pid is still this process.
                        kill_tree(child.id());
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        drop(guard);
        *self.shared.stdin.lock().unwrap() = None;
        self.shared.drop_all();
        let mut life = self.life.lock().unwrap();
        life.stopped = true;
        self.life_done.notify_all();
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_command_keeps_the_windows_initialization_failure() {
        for code in [-1073741502_i64, 3221225794] {
            let recorded =
                action(&json!({ "type": "commandExecution", "exitCode": code })).unwrap();
            assert_eq!(recorded["exitCode"], code);
            assert_eq!(recorded["environmentIssue"], "windows-dll-initialization");
        }
        let test_failure = action(&json!({ "type": "commandExecution", "exitCode": 1 })).unwrap();
        assert!(test_failure.get("environmentIssue").is_none());
    }
}

#[cfg(test)]
mod archive_tests {
    use super::*;

    fn rpc_error(code: i64, message: &str) -> TurnFailed {
        let mut error = TurnFailed::new("failed", message);
        error.rpc = Some(json!({"code": code, "message": message}));
        error
    }

    #[allow(clippy::type_complexity)]
    fn scenario(
        keep: bool,
        status: &str,
        archive_error: Option<i64>,
        resume: bool,
        recorded_archived: bool,
        initially_archived: bool,
    ) -> (
        TurnResult<TurnOutput>,
        Vec<String>,
        Option<(bool, String)>,
        Vec<Value>,
    ) {
        let root = std::env::temp_dir();
        let server = AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
        server.set_resume_archived(recorded_archived);
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let observed = Arc::clone(&calls);
        let shared = Arc::clone(&server.shared);
        let status = status.to_string();
        let mut archived = initially_archived;
        *server.fake_send.lock().unwrap() = Some(Box::new(move |method, params| {
            observed.lock().unwrap().push(method.to_string());
            match method {
                "config/read" => Ok(json!({"config": {}})),
                "thread/start" => {
                    assert_eq!(params["ephemeral"], !keep);
                    Ok(json!({"thread": {"id": "thread"}}))
                }
                "thread/unarchive" => {
                    archived = false;
                    Ok(json!({"thread": {"id": "thread"}}))
                }
                "thread/resume" if archived => Err(rpc_error(
                    -32600,
                    "session thread is archived. Run the unarchive command first.",
                )),
                "thread/resume" => Ok(json!({"thread": {"id": "thread"}})),
                "mcpServerStatus/list" => Ok(json!({"data": [], "nextCursor": null})),
                "turn/start" => {
                    shared.dispatch(json!({"method": "item/completed", "params": {"threadId": "thread", "turnId": "turn",
                        "item": {"type": "agentMessage", "text": "answer"}}}));
                    shared.dispatch(
                        json!({"method": "turn/completed", "params": {"threadId": "thread",
                        "turn": {"id": "turn", "status": status}}}),
                    );
                    Ok(json!({"turn": {"id": "turn"}}))
                }
                "thread/archive" => match archive_error {
                    Some(code) => Err(rpc_error(code, "archive unavailable")),
                    None => Ok(json!({})),
                },
                _ => panic!("unexpected request {method}"),
            }
        }));
        let mut receipts = Vec::new();
        let receipt_calls = Arc::clone(&calls);
        let mut on_thread = |_: &str, _: &Value| {};
        let mut on_request = || Ok(());
        let mut on_start = || {};
        let mut on_receipt = |value: &Value| {
            if value["endReason"] != "unknown" {
                receipt_calls.lock().unwrap().push("receipt".into());
            }
            receipts.push(value.clone());
            Ok(())
        };
        let mut on_recovery = |_: Option<&str>| Ok(());
        let mut on_tokens = |_: &Value| Ok(());
        let result = server.run_turn(
            "task",
            &json!({"mode": "work"}),
            "model",
            "medium",
            &root,
            &[],
            None,
            resume.then_some("thread"),
            keep,
            Duration::from_secs(1),
            TurnHooks {
                on_thread: &mut on_thread,
                on_turn_request: &mut on_request,
                on_turn_start: &mut on_start,
                on_turn_receipt: &mut on_receipt,
                on_compaction_recovery: &mut on_recovery,
                on_tokens: &mut on_tokens,
            },
        );
        let observed = calls.lock().unwrap().clone();
        (result, observed, server.archive_outcome(), receipts)
    }

    #[test]
    fn kept_turns_archive_after_the_result_and_ephemeral_turns_do_not() {
        for status in ["completed", "failed"] {
            let (result, calls, archived, receipts) =
                scenario(true, status, None, false, false, false);
            assert_eq!(result.is_ok(), status == "completed");
            if let Ok(output) = result {
                assert_eq!(output.text, "answer");
            }
            assert!(archived.unwrap().0);
            assert_eq!(receipts.last().unwrap()["endReason"], status);
            assert!(
                calls.iter().position(|v| v == "receipt").unwrap()
                    < calls.iter().position(|v| v == "thread/archive").unwrap()
            );
        }
        let (result, calls, archived, _) = scenario(false, "completed", None, false, false, false);
        assert_eq!(result.unwrap().text, "answer");
        assert!(!calls.iter().any(|v| v == "thread/archive"));
        assert!(archived.is_none());
    }

    #[test]
    fn archive_errors_are_recorded_without_changing_the_turn() {
        let (_, _, _, baseline) = scenario(true, "completed", None, false, false, false);
        for code in [-32601, -32000] {
            let (result, _, archived, receipts) =
                scenario(true, "completed", Some(code), false, false, false);
            assert_eq!(result.unwrap().text, "answer");
            let (success, reason) = archived.unwrap();
            assert!(!success && reason.starts_with("Archive"));
            assert_eq!(
                receipts.last().unwrap()["endReason"],
                baseline.last().unwrap()["endReason"]
            );
        }
        let (result, _, archived, receipts) =
            scenario(true, "failed", Some(-32000), false, false, false);
        assert_eq!(result.err().unwrap().code, "failed");
        assert!(!archived.unwrap().0);
        assert_eq!(receipts.last().unwrap()["endReason"], "failed");
    }

    #[test]
    fn unknown_housekeeping_method_is_not_repeated_on_the_connection() {
        let root = std::env::temp_dir();
        let server = AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&calls);
        *server.fake_send.lock().unwrap() = Some(Box::new(move |method, _| {
            seen.lock().unwrap().push(method.to_string());
            Err(rpc_error(-32601, "method unavailable"))
        }));
        for method in [
            "thread/archive",
            "thread/archive",
            "thread/unarchive",
            "thread/unarchive",
        ] {
            assert!(server.housekeeping(method, "thread").is_err());
        }
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["thread/archive", "thread/unarchive"]
        );
    }

    #[test]
    fn rejected_and_interrupted_turns_are_archived_after_their_outcome() {
        for rejected in [true, false] {
            let root = std::env::temp_dir();
            let server =
                AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
            let shared = Arc::clone(&server.shared);
            let calls = Arc::new(Mutex::new(Vec::new()));
            let observed = Arc::clone(&calls);
            *server.fake_send.lock().unwrap() = Some(Box::new(move |method, _| {
                observed.lock().unwrap().push(method.to_string());
                match method {
                    "config/read" => Ok(json!({"config": {}})),
                    "thread/start" => Ok(json!({"thread": {"id": "thread"}})),
                    "mcpServerStatus/list" => Ok(json!({"data": [], "nextCursor": null})),
                    "turn/start" if rejected => Err(rpc_error(-32600, "turn refused")),
                    "turn/start" => Ok(json!({"turn": {"id": "turn"}})),
                    "turn/interrupt" => {
                        shared.dispatch(
                            json!({"method": "turn/completed", "params": {"threadId": "thread",
                            "turn": {"id": "turn", "status": "interrupted"}}}),
                        );
                        Ok(json!({}))
                    }
                    "thread/archive" => Ok(json!({})),
                    _ => panic!("unexpected request {method}"),
                }
            }));
            let mut receipts = Vec::new();
            let mut on_thread = |_: &str, _: &Value| {};
            let mut on_request = || Ok(());
            let mut on_start = || {};
            let mut on_receipt = |value: &Value| {
                receipts.push(value.clone());
                Ok(())
            };
            let mut on_recovery = |_: Option<&str>| Ok(());
            let mut on_tokens = |_: &Value| Ok(());
            let result = server.run_turn(
                "task",
                &json!({"mode": "work"}),
                "model",
                "medium",
                &root,
                &[],
                None,
                None,
                true,
                Duration::from_millis(10),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_request,
                    on_turn_start: &mut on_start,
                    on_turn_receipt: &mut on_receipt,
                    on_compaction_recovery: &mut on_recovery,
                    on_tokens: &mut on_tokens,
                },
            );
            assert_eq!(
                result.err().unwrap().code,
                if rejected { "failed" } else { "timeout" }
            );
            assert!(server.archive_outcome().unwrap().0);
            let calls = calls.lock().unwrap();
            if !rejected {
                assert!(
                    calls.iter().position(|v| v == "turn/interrupt").unwrap()
                        < calls.iter().position(|v| v == "thread/archive").unwrap()
                );
                assert_eq!(receipts.last().unwrap()["endReason"], "timed_out");
            }
        }
    }

    #[test]
    fn archived_resume_is_unarchived_and_legacy_resume_is_left_alone() {
        for (recorded, initial, expected) in [
            (true, true, vec!["thread/unarchive", "thread/resume"]),
            (
                false,
                true,
                vec!["thread/resume", "thread/unarchive", "thread/resume"],
            ),
            (false, false, vec!["thread/resume"]),
        ] {
            let (result, calls, archived, _) =
                scenario(true, "completed", None, true, recorded, initial);
            assert_eq!(result.unwrap().text, "answer");
            assert!(archived.unwrap().0);
            let actual: Vec<&str> = calls
                .iter()
                .map(String::as_str)
                .filter(|method| matches!(*method, "thread/resume" | "thread/unarchive"))
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn unarchive_failure_does_not_prevent_a_resumable_thread_and_retry_is_bounded() {
        for resume_succeeds in [true, false] {
            let root = std::env::temp_dir();
            let server =
                AppServer::new(Path::new("unused"), Path::new("unused"), &root, None, None);
            server.set_resume_archived(true);
            let calls = Arc::new(Mutex::new(Vec::new()));
            let observed = Arc::clone(&calls);
            *server.fake_send.lock().unwrap() = Some(Box::new(move |method, _| {
                observed.lock().unwrap().push(method.to_string());
                match method {
                    "config/read" => Ok(json!({"config": {}})),
                    "thread/unarchive" => Err(rpc_error(-32601, "method unavailable")),
                    "thread/resume" if resume_succeeds => Ok(json!({"thread": {"id": "thread"}})),
                    "thread/resume" => Err(rpc_error(
                        -32600,
                        "session thread is archived. Run the unarchive command first.",
                    )),
                    "mcpServerStatus/list" => Ok(json!({"data": [], "nextCursor": null})),
                    _ => panic!("unexpected request {method}"),
                }
            }));
            let result = server.open_thread(
                &json!({"mode": "work"}),
                "model",
                &root,
                false,
                Some("thread"),
            );
            assert_eq!(result.is_ok(), resume_succeeds);
            let calls = calls.lock().unwrap();
            assert_eq!(
                calls
                    .iter()
                    .filter(|method| *method == "thread/unarchive")
                    .count(),
                1
            );
            assert_eq!(
                calls
                    .iter()
                    .filter(|method| *method == "thread/resume")
                    .count(),
                if resume_succeeds { 1 } else { 2 }
            );
        }
    }
}
