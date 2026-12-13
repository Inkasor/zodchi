//! One ephemeral request to the local Claude Code subscription.

use crate::process::exchange;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const ENV_BIN: &str = "ZODCHI_CLAUDE_BIN";
const SYSTEM: &str = "You answer one request using the text provided. You have no tools or workspace access. Follow the requested answer format.";
const SETTINGS: &str = r#"{"disableAllHooks":true,"fastMode":false}"#;
const JOB_SYSTEM: &str = "You answer one request using the text and images provided. You have no tools or workspace access. Follow the requested answer format.";
const WEB_SYSTEM: &str = "You answer one request using the text and images provided. Your only tools are WebSearch and WebFetch. You have no workspace access. Follow the requested answer format.";

pub fn ask(
    model: &str,
    effort: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<Value, &'static str> {
    let begun = Instant::now();
    let exe = program(std::env::var_os(ENV_BIN).map(PathBuf::from))?;
    let scratch = Scratch::create()?;

    let mut probe = command(&exe, &scratch.cwd);
    probe.args(["auth", "status", "--json"]);
    let status = crate::process::exchange(probe, b"", remaining(timeout, begun)?)?;
    subscription(&status)?;

    let mut call = command(&exe, &scratch.cwd);
    let args = print_args(model, effort, &scratch.settings, SYSTEM, false, false);
    call.args(args);
    let output = crate::process::exchange(call, prompt.as_bytes(), remaining(timeout, begun)?)?;
    parse_result(&output, model)
}

/// One durable gateway job in `dir`, which the caller owns and has opted in. The answer is that of `ask`.
pub fn job(dir: &Path, request: &Value, timeout: Duration) -> crate::Res<Value> {
    let begun = Instant::now();
    let left = || remaining(timeout, begun).map_err(String::from);
    let role = &request["role"];
    let model = role["model"].as_str().ok_or("the role names no model")?;
    let effort = role["effort"].as_str().ok_or("the role names no effort")?;
    let web = role["webSearch"].as_bool() == Some(true);
    let text = message(role, request["prompt"].as_str().unwrap_or(""));
    let input = attachments(dir, request, &text)?;
    let (exe, script) = job_program().map_err(String::from)?;
    let cwd = dir.join("cwd");
    let settings = dir.join("settings.json");
    fs::create_dir_all(&cwd)
        .and_then(|()| fs::write(&settings, SETTINGS))
        .map_err(|e| format!("cannot prepare the job folder: {e}"))?;
    let launch = || {
        let mut c = command(&exe, &cwd);
        if let Some(script) = &script {
            c.arg(script);
        }
        c
    };
    let mut probe = launch();
    probe.args(["auth", "status", "--json"]);
    let status = exchange(probe, b"", left()?).map_err(String::from)?;
    subscription(&status).map_err(String::from)?;
    let system = if web { WEB_SYSTEM } else { JOB_SYSTEM };
    let args = print_args(model, effort, &settings, system, input.is_some(), web);
    let mut call = launch();
    call.args(args);
    let sent = input.as_deref().unwrap_or(&text).as_bytes();
    let output = exchange(call, sent, left()?).map_err(String::from)?;
    let answer = if input.is_some() {
        parse_result(&final_row(&output), model)
    } else {
        parse_result(&output, model)
    };
    answer.map_err(String::from)
}

/// The arguments of one print turn: no tools but the web search ones when asked, no MCP, slash commands, session or
/// hooks, the answer as JSON, or as a stream when images go in.
fn print_args(
    model: &str,
    effort: &str,
    settings: &Path,
    system: &str,
    stream: bool,
    web: bool,
) -> Vec<OsString> {
    let tools = if web { "WebSearch,WebFetch" } else { "" };
    let format = if stream { "stream-json" } else { "json" };
    let mut args: Vec<OsString> = [
        "-p",
        "--model",
        model,
        "--effort",
        effort,
        "--output-format",
        format,
        "--tools",
        tools,
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--safe-mode",
        "--settings",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    args.push(settings.as_os_str().to_owned());
    args.extend(["--system-prompt", system].map(OsString::from));
    if web {
        args.extend(["--allowedTools", tools].map(OsString::from));
    }
    if stream {
        args.extend(["--input-format", "stream-json", "--verbose"].map(OsString::from));
    }
    args
}

/// The role's frame, the prompt, then the form of a structured answer.
fn message(role: &Value, prompt: &str) -> String {
    let frame = role["instructions"].as_str().unwrap_or("").trim();
    let mut text = if frame.is_empty() {
        prompt.to_owned()
    } else {
        format!("{frame}\n\n{prompt}")
    };
    let schema = &role["outputSchema"];
    if !schema.is_null() {
        let schema = serde_json::to_string_pretty(schema).unwrap_or_default();
        text.push_str("\n\n# The answer\n\nAnswer with one JSON object that follows this JSON Schema, and nothing else: no text before or after it, no code fence.\n\n");
        text.push_str(&schema);
        text.push('\n');
    }
    text
}

/// The stream-json user message with the stored images, after checking each against the request.
fn attachments(dir: &Path, request: &Value, text: &str) -> crate::Res<Option<String>> {
    let images = match request["images"].as_array() {
        Some(rows) if !rows.is_empty() => rows,
        _ => return Ok(None),
    };
    let mut content = vec![json!({ "type": "text", "text": text })];
    for image in images {
        let ext = image["ext"].as_str().unwrap_or("");
        let media = match ext {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "webp" => "image/webp",
            _ => return Err(format!("unsupported attachment type {ext:?}")),
        };
        let Some(index) = image["index"].as_u64() else {
            return Err("an attachment has no index".into());
        };
        let bytes = fs::read(dir.join(format!("in-{index}.{ext}")))
            .map_err(|e| format!("cannot read attachment {index}: {e}"))?;
        let digest = crate::store::digest(&bytes);
        let resized = image["bytes"]
            .as_u64()
            .is_some_and(|n| n != bytes.len() as u64);
        if resized || image["sha256"] != digest || media_of(&bytes) != Some(media) {
            return Err(format!("attachment {index} no longer matches the request"));
        }
        content.push(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media, "data": STANDARD.encode(&bytes) }
        }));
    }
    let row = json!({ "type": "user", "message": { "role": "user", "content": content } });
    Ok(Some(format!("{row}\n")))
}

/// The image type of stored bytes, from their signature.
fn media_of(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        Some("image/webp")
    } else {
        None
    }
}

/// The result row of a stream, with the models of its assistant rows when the row names none.
fn final_row(stdout: &[u8]) -> Vec<u8> {
    let mut models = serde_json::Map::new();
    let mut result = Value::Null;
    for row in stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
    {
        if row["type"] == "assistant" {
            if let Some(model) = row["message"]["model"].as_str() {
                models.insert(model.to_owned(), json!({}));
            }
        } else if row["type"] == "result" {
            result = row;
        }
    }
    let named = result["modelUsage"]
        .as_object()
        .is_some_and(|usage| !usage.is_empty());
    if result.is_object() && !named {
        result["modelUsage"] = Value::Object(models);
    }
    result.to_string().into_bytes()
}

/// The program of a durable job and the script it runs, if any: the configured absolute native program, or the
/// configured absolute `.js`/`.mjs` script run by the native node on PATH, otherwise the native claude on PATH.
fn job_program() -> Result<(PathBuf, Option<PathBuf>), &'static str> {
    let exe = |name: &str| {
        if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        }
    };
    match std::env::var_os(ENV_BIN).filter(|v| !v.is_empty()) {
        None => on_path(&exe("claude"))
            .map(|claude| (claude, None))
            .ok_or("missing_cli"),
        Some(bin) => {
            let bin = PathBuf::from(bin);
            if !matches!(extension(&bin).as_str(), "js" | "mjs") {
                return program(Some(bin)).map(|claude| (claude, None));
            }
            if !(bin.is_absolute() && bin.is_file()) {
                return Err("missing_cli");
            }
            let node = on_path(&exe("node")).ok_or("missing_cli")?;
            Ok((node, Some(bin)))
        }
    }
}

/// The native program `name` in an absolute PATH folder.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|file| file.is_file() && native(file))
}

fn remaining(timeout: Duration, begun: Instant) -> Result<Duration, &'static str> {
    timeout
        .checked_sub(begun.elapsed())
        .filter(|left| !left.is_zero())
        .ok_or("timeout")
}

/// Only the configured absolute native executable, never a PATH or working folder lookup.
fn program(configured: Option<PathBuf>) -> Result<PathBuf, &'static str> {
    configured
        .filter(|path| path.is_absolute() && path.is_file() && native(path))
        .ok_or("missing_cli")
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn native(path: &Path) -> bool {
    let ext = extension(path);
    if cfg!(windows) {
        return ext == "exe";
    }
    if ext == "js" || ext == "mjs" {
        return false;
    }
    let mut head = [0u8; 2];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut head))
        .is_ok()
        && head != *b"#!"
}

/// API keys, other providers, credentials of other tools and parent session marks stay out of the child.
fn withheld(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    if n == "CLAUDE_CODE_OAUTH_TOKEN" {
        return false;
    }
    n.starts_with("ANTHROPIC_")
        || n.starts_with("CLAUDE_CODE_USE_")
        || n.starts_with("AWS_BEARER_TOKEN")
        || n == "CLAUDECODE"
        || n == "CLAUDE_CODE_ENTRYPOINT"
        || n.starts_with("ZODCHI_FLOW_")
        || ["API_KEY", "APIKEY", "TOKEN", "SECRET", "PASSWORD"]
            .iter()
            .any(|word| n.contains(word))
}

fn command(exe: &Path, cwd: &Path) -> Command {
    let mut c = Command::new(exe);
    c.current_dir(cwd);
    for (name, _) in std::env::vars_os() {
        if withheld(&name.to_string_lossy()) {
            c.env_remove(&name);
        }
    }
    for name in [
        "DISABLE_TELEMETRY",
        "DISABLE_ERROR_REPORTING",
        "DISABLE_AUTOUPDATER",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        "CLAUDE_CODE_DISABLE_FAST_MODE",
    ] {
        c.env(name, "1");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    c
}

/// A fresh folder of this invocation holding the settings file and an empty working folder.
struct Scratch {
    root: PathBuf,
    cwd: PathBuf,
    settings: PathBuf,
}

impl Scratch {
    fn create() -> Result<Self, &'static str> {
        let base = std::env::temp_dir();
        if !base.is_absolute() {
            return Err("io");
        }
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = base.join(format!("zodchi-gateway-{}-{stamp}", std::process::id()));
        private_dir(&root)?;
        let scratch = Scratch {
            cwd: root.join("cwd"),
            settings: root.join("settings.json"),
            root,
        };
        private_dir(&scratch.cwd)?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&scratch.settings)
            .and_then(|mut file| file.write_all(SETTINGS.as_bytes()))
            .map_err(|_| "io")?;
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.settings);
        let _ = fs::remove_dir(&self.cwd);
        let _ = fs::remove_dir(&self.root);
    }
}

fn private_dir(path: &Path) -> Result<(), &'static str> {
    #[allow(unused_mut)]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|_| "io")
}

/// Accepts only a first party Claude subscription sign-in.
fn subscription(stdout: &[u8]) -> Result<(), &'static str> {
    let status: Value = serde_json::from_slice(stdout).map_err(|_| "auth_required")?;
    let provider = status["apiProvider"].as_str().unwrap_or("firstParty");
    if status["loggedIn"] == json!(true)
        && status["authMethod"] == json!("claude.ai")
        && provider == "firstParty"
    {
        Ok(())
    } else {
        Err("auth_required")
    }
}

fn parse_result(stdout: &[u8], requested: &str) -> Result<Value, &'static str> {
    let out: Value = serde_json::from_slice(stdout).map_err(|_| "provider")?;
    if out["type"] != json!("result")
        || out["is_error"] == json!(true)
        || out["subtype"].as_str().is_some_and(|s| s != "success")
    {
        return Err("provider");
    }
    let text = out["result"]
        .as_str()
        .filter(|t| !t.trim().is_empty())
        .ok_or("provider")?;
    let usage = &out["usage"];
    Ok(json!({
        "text": text,
        "model": actual_model(&out, requested),
        "usage": {
            "input": usage["input_tokens"].as_u64(),
            "output": usage["output_tokens"].as_u64(),
            "cache_read": usage["cache_read_input_tokens"].as_u64(),
            "cache_write": usage["cache_creation_input_tokens"].as_u64()
        }
    }))
}

/// The reported model when it is unambiguous, otherwise the requested alias.
fn actual_model(out: &Value, requested: &str) -> String {
    let names: Vec<&String> = out["modelUsage"]
        .as_object()
        .into_iter()
        .flat_map(|models| models.keys())
        .collect();
    if let [only] = names.as_slice() {
        return (*only).clone();
    }
    let mut family = names.into_iter().filter(|name| name.contains(requested));
    match (family.next(), family.next()) {
        (Some(name), None) => name.clone(),
        _ => requested.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(value: Value) -> Result<Value, &'static str> {
        parse_result(value.to_string().as_bytes(), "sonnet")
    }

    #[test]
    fn parses_result_and_usage() {
        let answer = parse(json!({
            "type": "result", "subtype": "success", "is_error": false, "result": "hello",
            "usage": {
                "input_tokens": 3, "output_tokens": 4,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 5
            },
            "modelUsage": { "claude-sonnet-test": {} }
        }))
        .unwrap();
        assert_eq!(
            answer,
            json!({
                "text": "hello", "model": "claude-sonnet-test",
                "usage": { "input": 3, "output": 4, "cache_read": 0, "cache_write": 5 }
            })
        );
    }

    #[test]
    fn missing_metrics_stay_null() {
        let answer = parse(json!({
            "type": "result", "result": "hello", "usage": { "input_tokens": "3" }
        }))
        .unwrap();
        assert_eq!(answer["model"], json!("sonnet"));
        assert_eq!(
            answer["usage"],
            json!({ "input": null, "output": null, "cache_read": null, "cache_write": null })
        );
    }

    #[test]
    fn picks_requested_family_among_models() {
        let out = json!({ "modelUsage": { "claude-haiku-test": {}, "claude-sonnet-test": {} } });
        assert_eq!(actual_model(&out, "sonnet"), "claude-sonnet-test");
    }

    #[test]
    fn bad_results_are_provider_errors() {
        for value in [
            json!({ "type": "result", "is_error": true, "result": "vendor text" }),
            json!({ "type": "result", "subtype": "error_max_turns", "result": "x" }),
            json!({ "type": "result", "result": "  " }),
            json!({ "type": "result" }),
            json!({ "type": "assistant", "result": "x" }),
        ] {
            assert_eq!(parse(value), Err("provider"));
        }
        assert_eq!(parse_result(b"not json", "sonnet"), Err("provider"));
    }

    #[test]
    fn only_subscription_sign_in_is_accepted() {
        let good = json!({ "loggedIn": true, "authMethod": "claude.ai" }).to_string();
        assert_eq!(subscription(good.as_bytes()), Ok(()));
        let key = json!({ "loggedIn": true, "authMethod": "api_key" }).to_string();
        assert_eq!(subscription(key.as_bytes()), Err("auth_required"));
        assert_eq!(subscription(b""), Err("auth_required"));
    }

    #[test]
    fn credentials_are_withheld() {
        assert!(withheld("ANTHROPIC_API_KEY"));
        assert!(withheld("CLAUDE_CODE_USE_BEDROCK"));
        assert!(!withheld("CLAUDE_CODE_OAUTH_TOKEN"));
        assert!(!withheld("PATH"));
    }

    #[test]
    fn plain_arguments_stay_those_of_ask() {
        let args = print_args("sonnet", "high", Path::new("s.json"), SYSTEM, false, false);
        let expected = [
            "-p",
            "--model",
            "sonnet",
            "--effort",
            "high",
            "--output-format",
            "json",
            "--tools",
            "",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--safe-mode",
            "--settings",
            "s.json",
            "--system-prompt",
            SYSTEM,
        ];
        assert_eq!(args, expected.map(OsString::from));
    }

    #[test]
    fn web_search_and_images_add_their_arguments() {
        let args = print_args(
            "sonnet",
            "high",
            Path::new("s.json"),
            WEB_SYSTEM,
            true,
            true,
        );
        let has = |pair: [&str; 2]| {
            args.windows(2)
                .any(|w| w[0] == *pair[0] && w[1] == *pair[1])
        };
        assert!(has(["--tools", "WebSearch,WebFetch"]));
        assert!(has(["--allowedTools", "WebSearch,WebFetch"]));
        assert!(has(["--output-format", "stream-json"]));
        assert!(has(["--input-format", "stream-json"]));
    }

    #[test]
    fn stream_rows_give_result_and_model() {
        let rows = [
            json!({ "type": "system" }),
            json!({ "type": "assistant", "message": { "model": "claude-sonnet-test" } }),
            json!({
                "type": "result", "subtype": "success", "result": "ok",
                "usage": { "input_tokens": 2 }
            }),
        ];
        let out: String = rows.iter().map(|row| format!("{row}\n")).collect();
        let answer = parse_result(&final_row(out.as_bytes()), "sonnet").unwrap();
        assert_eq!(answer["model"], json!("claude-sonnet-test"));
        assert_eq!(answer["text"], json!("ok"));
        assert_eq!(answer["usage"]["input"], json!(2));
        assert_eq!(parse_result(&final_row(b"{}\n"), "sonnet"), Err("provider"));
    }

    #[test]
    fn schema_is_spelled_into_the_message() {
        let role = json!({ "instructions": " frame ", "outputSchema": { "type": "object" } });
        let text = message(&role, "prompt");
        assert!(text.starts_with("frame\n\nprompt\n\n# The answer"));
        assert!(text.ends_with("}\n"));
        assert_eq!(message(&json!({}), "prompt"), "prompt");
    }

    #[test]
    fn image_kinds_are_sniffed() {
        assert_eq!(media_of(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(media_of(b"RIFF0000WEBPVP8 "), Some("image/webp"));
        assert_eq!(media_of(b"GIF89a"), None);
    }

    #[test]
    fn attachments_must_match_the_request() {
        let dir = std::env::temp_dir().join(format!("zodchi-claude-job-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(b"body");
        fs::write(dir.join("in-0.png"), &png).unwrap();
        let request = |sha256: String| json!({ "images": [{ "index": 0, "ext": "png", "bytes": png.len(), "sha256": sha256 }] });
        let good = attachments(&dir, &request(crate::store::digest(&png)), "look");
        let bad = attachments(&dir, &request("0".repeat(64)), "look");
        let empty = attachments(&dir, &json!({ "images": [] }), "look");
        let _ = fs::remove_dir_all(&dir);
        let row: Value = serde_json::from_str(good.unwrap().unwrap().trim()).unwrap();
        assert_eq!(
            row["message"]["content"][1]["source"]["media_type"],
            json!("image/png")
        );
        assert!(bad.is_err());
        assert_eq!(empty, Ok(None));
    }

    #[test]
    fn relative_or_absent_program_is_missing() {
        assert_eq!(program(None), Err("missing_cli"));
        assert_eq!(
            program(Some(PathBuf::from("claude.exe"))),
            Err("missing_cli")
        );
    }
}
