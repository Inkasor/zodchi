//! Offline end-to-end run of the codex provider against a stub app-server built by rustc.

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FINAL: &str = "stub-final-answer-7f3a";
const OUTPUT_TOKENS: &str = "918273645";
const REROUTED: &str = "stub-rerouted-model";

const STUB: &str = r##"
use std::env;
use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::path::PathBuf;

fn main() {
    let home = PathBuf::from(env::var_os("CODEX_HOME").expect("CODEX_HOME"));
    let open = |name: &str| {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(home.join(name))
            .expect("log")
    };
    let args: Vec<String> = env::args().skip(1).collect();
    let mut seen = open("args.log");
    for arg in &args {
        writeln!(seen, "{arg}").expect("args");
    }
    if args.first().map(String::as_str) != Some("app-server") {
        std::process::exit(2);
    }
    let mut log = open("requests.log");
    let scenario = std::fs::read_to_string(home.join("scenario")).unwrap_or_default();
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line.expect("read");
        writeln!(log, "{line}").expect("log");
        let replies: &[&str] = if line.contains(r#""method":"initialize""#) {
            &[r#"{"id":1,"result":{}}"#]
        } else if line.contains(r#""method":"config/read""#) {
            &[r#"{"id":2,"result":{"config":{"mcp_servers":{"docs":{}}}}}"#]
        } else if line.contains(r#""method":"thread/start""#) {
            &[r#"{"id":3,"result":{"thread":{"id":"th"},"model":"stub-model","approvalPolicy":"never","sandbox":{"type":"readOnly"}}}"#]
        } else if line.contains(r#""method":"turn/start""#) && scenario == "usage" {
            &[
                r#"{"id":4,"result":{"turn":{"id":"tu"}}}"#,
                r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"th","turnId":"tu","tokenUsage":{"total":{"inputTokens":10,"cachedInputTokens":4,"outputTokens":3,"reasoningOutputTokens":2}}}}"#,
                r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"th","turnId":"tu","tokenUsage":{"total":{"inputTokens":20,"outputTokens":5}}}}"#,
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"agentMessage","text":"ok"}}}"#,
                r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"completed","error":null}}}"#,
            ]
        } else if line.contains(r#""method":"turn/start""#) && scenario == "empty-usage" {
            &[
                r#"{"id":4,"result":{"turn":{"id":"tu"}}}"#,
                r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"th","turnId":"tu","tokenUsage":{"total":{}}}}"#,
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"agentMessage","text":"ok"}}}"#,
                r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"completed","error":null}}}"#,
            ]
        } else if line.contains(r#""method":"turn/start""#) && scenario == "image" {
            &[
                r#"{"id":4,"result":{"turn":{"id":"tu"}}}"#,
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"imageGeneration","id":"ig-1","status":"completed","result":"iVBORw0KGgoAAAAAAAAAAA==","revisedPrompt":"stub-revised","generationId":"stub-generation"}}}"#,
                r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"completed","error":null}}}"#,
            ]
        } else if line.contains(r#""method":"turn/start""#) && scenario == "image-pending" {
            &[
                r#"{"id":4,"result":{"turn":{"id":"tu"}}}"#,
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"imageGeneration","id":"ig-0","status":"inProgress"}}}"#,
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"imageGeneration","id":"ig-1","status":"completed","result":"iVBORw0KGgoAAAAAAAAAAA==","revisedPrompt":"stub-revised","generationId":"stub-generation"}}}"#,
                r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"completed","error":null}}}"#,
            ]
        } else if line.contains(r#""method":"turn/start""#) {
            &[
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"agentMessage","text":"stub-final-answer-7f3a"}}}"#,
                r#"{"method":"thread/tokenUsage/updated","params":{"threadId":"th","turnId":"tu","tokenUsage":{"total":{"inputTokens":736251849,"outputTokens":918273645,"cachedInputTokens":4}}}}"#,
                r#"{"id":"approve-1","method":"item/commandExecution/requestApproval","params":{}}"#,
                r#"{"id":4,"result":{"turn":{"id":"tu"}}}"#,
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"other","item":{"type":"agentMessage","text":"stub-foreign-answer"}}}"#,
                r#"{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"agentMessage","phase":"commentary","text":"stub-commentary-draft"}}}"#,
                r#"{"method":"model/rerouted","params":{"threadId":"th","turnId":"tu","toModel":"stub-rerouted-model"}}"#,
                r#"{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"tu","status":"completed","error":null}}}"#,
            ]
        } else {
            &[]
        };
        for reply in replies {
            writeln!(out, "{reply}")
                .and_then(|()| out.flush())
                .expect("write");
        }
    }
}
"##;

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn text_under(dir: &Path, all: &mut String) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            text_under(&path, all);
        } else if let Ok(bytes) = fs::read(&path) {
            all.push_str(&String::from_utf8_lossy(&bytes));
            all.push(' ');
        }
    }
}

fn build_stub(root: &Path) -> PathBuf {
    let source = root.join("stub.rs");
    let binary = root.join(format!("codex-stub{}", std::env::consts::EXE_SUFFIX));
    fs::write(&source, STUB).unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let status = Command::new(rustc)
        .args(["--edition", "2021", "--crate-name", "codex_stub", "-o"])
        .arg(&binary)
        .arg(&source)
        .status()
        .unwrap();
    assert!(status.success(), "stub did not compile");
    binary
}

fn gateway(root: &Path, stub: &Path, arguments: &[&std::ffi::OsStr]) -> (bool, String) {
    let stdout = root.join("stdout");
    let stderr = root.join("stderr");
    let roles = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("roles");
    let mut command = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"));
    command.env_clear();
    for name in ["SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "PATHEXT"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for name in ["TEMP", "TMP", "TMPDIR"] {
        command.env(name, root.join("tmp"));
    }
    for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
        command.env(name, root.join("user"));
    }
    let mut child = command
        .args(arguments)
        .current_dir(root)
        .env("PATH", root.join("path"))
        .env("ZODCHI_TEST_PRIVATE_ROOT", root)
        .env("ZODCHI_HOME", root.join("home"))
        .env("CODEX_HOME", root.join("codex"))
        .env("ZODCHI_ROLES", roles)
        .env("ZODCHI_CODEX_BIN", stub)
        .env("ZODCHI_CLAUDE_BIN", root.join("missing-claude"))
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout).unwrap())
        .stderr(fs::File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if started.elapsed() >= Duration::from_secs(90) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("gateway process exceeded the test time limit");
        }
        thread::sleep(Duration::from_millis(20));
    };
    let mut output = String::from_utf8_lossy(&fs::read(stdout).unwrap()).into_owned();
    output.push_str(&String::from_utf8_lossy(&fs::read(stderr).unwrap()));
    (status.success(), output)
}

#[test]
fn codex_run_over_stdio_is_read_only_and_keeps_the_final_answer() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("zodchi-next-codex-{}-{nanos}", std::process::id());
    let guard = Root(std::env::temp_dir().join(name));
    let root = guard.0.as_path();
    fs::create_dir(root).unwrap();
    for dir in ["home", "user", "codex", "path", "tmp", "context"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    let stub = build_stub(root);
    let context = root.join("context");
    let prompt = root.join("prompt.txt");
    fs::write(&prompt, "stub-prompt").unwrap();

    let (success, run) = gateway(
        root,
        &stub,
        &[
            "run".as_ref(),
            "--context".as_ref(),
            context.as_os_str(),
            "--key".as_ref(),
            "codex".as_ref(),
            "--role".as_ref(),
            "text".as_ref(),
            "--provider".as_ref(),
            "codex".as_ref(),
            "--model".as_ref(),
            "stub-model".as_ref(),
            "--prompt".as_ref(),
            prompt.as_os_str(),
            "--wait-sec".as_ref(),
            "60".as_ref(),
        ],
    );
    assert!(success, "{run}");
    let (success, status) = gateway(
        root,
        &stub,
        &[
            "status".as_ref(),
            "--context".as_ref(),
            context.as_os_str(),
            "--key".as_ref(),
            "codex".as_ref(),
        ],
    );
    assert!(success, "{status}");

    let started = Instant::now();
    let kept = loop {
        let mut kept = format!("{run} {status} ");
        text_under(&root.join("home"), &mut kept);
        text_under(&context, &mut kept);
        let complete = [FINAL, OUTPUT_TOKENS, REROUTED]
            .iter()
            .all(|wanted| kept.contains(wanted));
        if complete || started.elapsed() >= Duration::from_secs(15) {
            break kept;
        }
        thread::sleep(Duration::from_millis(100));
    };
    assert!(kept.contains(FINAL), "final text is missing");
    assert!(kept.contains(OUTPUT_TOKENS), "token usage is missing");
    assert!(kept.contains(REROUTED), "rerouted model is missing");
    assert!(!kept.contains("stub-foreign-answer"));
    assert!(!kept.contains("stub-commentary-draft"));

    let args = fs::read_to_string(root.join("codex").join("args.log")).unwrap();
    assert_eq!(args.lines().next(), Some("app-server"));
    for wanted in [
        r#"sandbox_mode="read-only""#,
        r#"approval_policy="never""#,
        "features.shell_tool=false",
    ] {
        assert!(args.lines().any(|arg| arg == wanted), "{wanted}");
    }

    let requests: Vec<Value> = fs::read_to_string(root.join("codex").join("requests.log"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let methods: Vec<&str> = requests
        .iter()
        .filter_map(|request| request["method"].as_str())
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "initialized",
            "config/read",
            "thread/start",
            "turn/start"
        ]
    );
    let params = |method: &str| {
        &requests
            .iter()
            .find(|request| request["method"] == method)
            .unwrap()["params"]
    };
    let thread_start = params("thread/start");
    assert_eq!(thread_start["ephemeral"], true);
    assert_eq!(thread_start["sandbox"], "read-only");
    assert_eq!(thread_start["approvalPolicy"], "never");
    assert_eq!(thread_start["config"]["mcp_servers.docs.enabled"], false);
    let turn_start = params("turn/start");
    assert_eq!(turn_start["threadId"], "th");
    assert!(turn_start["input"][0]["text"]
        .as_str()
        .is_some_and(|text| text.contains("stub-prompt")));
    assert!(requests
        .iter()
        .any(|reply| reply["id"] == "approve-1" && reply["result"]["decision"] == "decline"));
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    for path in fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|file| file == name) {
            return Some(path);
        }
    }
    None
}

fn finished_job(scenario: &str, role: &str) -> (Root, PathBuf, Value) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!(
        "zodchi-next-codex-{scenario}-{}-{nanos}",
        std::process::id()
    );
    let guard = Root(std::env::temp_dir().join(name));
    let root = guard.0.clone();
    fs::create_dir(&root).unwrap();
    for dir in ["home", "user", "codex", "path", "tmp", "context"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    fs::write(root.join("codex").join("scenario"), scenario).unwrap();
    if role == "image" {
        let roles = root.join("context/.zodchi/roles");
        fs::create_dir_all(&roles).unwrap();
        fs::write(
            roles.join("image.json"),
            r#"{"mode":"expert","kind":"image","model":"stub-model","effort":"medium","instructions":"Test only"}"#,
        )
        .unwrap();
    }
    let stub = build_stub(&root);
    let context = root.join("context");
    let prompt = root.join("prompt.txt");
    fs::write(&prompt, "stub-prompt").unwrap();
    let (success, run) = gateway(
        &root,
        &stub,
        &[
            "run".as_ref(),
            "--context".as_ref(),
            context.as_os_str(),
            "--key".as_ref(),
            "codex".as_ref(),
            "--role".as_ref(),
            role.as_ref(),
            "--provider".as_ref(),
            "codex".as_ref(),
            "--model".as_ref(),
            "stub-model".as_ref(),
            "--prompt".as_ref(),
            prompt.as_os_str(),
            "--wait-sec".as_ref(),
            "60".as_ref(),
        ],
    );
    assert!(success, "{run}");
    let started = Instant::now();
    let (path, job) = loop {
        let found = find_file(&root, "final.json").and_then(|path| {
            let job = serde_json::from_slice::<Value>(&fs::read(&path).ok()?).ok()?;
            Some((path, job))
        });
        if let Some(found) = found {
            break found;
        }
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "final.json is missing, {run}"
        );
        thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(job["status"], "succeeded", "{}", job["error"]);
    (guard, path, job)
}

fn receipt_without_time(job: &Value) -> Value {
    let mut turns = job["result"]["turns"].as_array().unwrap().clone();
    assert_eq!(turns.len(), 1);
    let mut turn = turns.remove(0);
    let elapsed = turn.as_object_mut().unwrap().remove("elapsedMs");
    assert!(elapsed.is_some_and(|value| value.is_u64()), "elapsedMs");
    turn
}

#[test]
fn turn_usage_matches_the_old_gateway_receipt() {
    let (_guard, _path, job) = finished_job("usage", "text");
    assert_eq!(
        receipt_without_time(&job),
        json!({
            "turnId": "tu",
            "model": null,
            "actualEffort": null,
            "requestCount": 2,
            "inputUnits": 20,
            "cachedInputUnits": 4,
            "outputUnits": 5,
            "reasoningUnits": 2,
            "compactions": null,
            "toolRouterFailures": null,
            "endReason": "completed",
            "providerEndReason": "completed",
            "usageSource": "thread/tokenUsage/updated",
            "unitKind": "tokens"
        })
    );
}

#[test]
fn empty_usage_update_keeps_the_old_gateway_source_fields() {
    let (_guard, _path, job) = finished_job("empty-usage", "text");
    let turn = receipt_without_time(&job);
    assert_eq!(turn["requestCount"], 1);
    assert_eq!(
        (&turn["usageSource"], &turn["unitKind"]),
        (&json!("thread/tokenUsage/updated"), &json!("tokens"))
    );
}

fn assert_one_image(path: &Path, job: &Value) {
    let images = job["result"]["images"].as_array().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["revisedPrompt"], "stub-revised");
    assert_eq!(images[0]["generationId"], "stub-generation");
    let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    png.resize(16, 0);
    assert_eq!(fs::read(path.with_file_name("out-0.png")).unwrap(), png);
}

#[test]
fn image_response_keeps_the_old_gateway_image_fields() {
    let (_guard, path, job) = finished_job("image", "image");
    assert_one_image(&path, &job);
}

#[test]
fn unfinished_image_item_is_skipped_like_in_the_old_gateway() {
    let (_guard, path, job) = finished_job("image-pending", "image");
    assert_one_image(&path, &job);
}
