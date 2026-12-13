use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Output, Stdio};

const LIMIT: usize = 1024 * 1024;

fn command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"));
    cmd.env_remove("ZODCHI_CLAUDE_BIN").env("PATH", "");
    cmd
}

fn once(input: &[u8]) -> Output {
    let mut child = command()
        .arg("once")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // An oversized request may be rejected before the pipe is drained
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

fn assert_failure(input: &[u8], code: &str) {
    let out = once(input);
    let head = String::from_utf8_lossy(&input[..input.len().min(200)]);
    assert_eq!(out.status.code(), Some(2), "{head}");
    assert!(out.stderr.is_empty(), "{head}");
    let body: Value = serde_json::from_slice(&out.stdout).expect("stdout must be one JSON value");
    assert_eq!(body, json!({"ok": false, "error": code}), "{head}");
}

fn request() -> Value {
    json!({
        "provider": "claude",
        "model": "haiku",
        "effort": "low",
        "prompt": "PRIVATE-PROMPT-7f3a",
        "timeout_ms": 1000
    })
}

fn with(key: &str, value: Value) -> Vec<u8> {
    let mut body = request();
    body[key] = value;
    body.to_string().into_bytes()
}

#[test]
fn version() {
    let out = command().arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"zodchi-gateway 1.0.14\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn valid_requests_need_the_cli() {
    for model in ["haiku", "sonnet", "opus"] {
        assert_failure(&with("model", json!(model)), "missing_cli");
    }
    for effort in ["low", "medium", "high"] {
        assert_failure(&with("effort", json!(effort)), "missing_cli");
    }
    for timeout in [100, 540000] {
        assert_failure(&with("timeout_ms", json!(timeout)), "missing_cli");
    }
    assert_failure(&with("prompt", json!("Привет\n\"мир\"")), "missing_cli");
}

#[test]
fn size_limit() {
    let mut input = request().to_string().into_bytes();
    input.resize(LIMIT, b' ');
    assert_failure(&input, "missing_cli");
    input.push(b' ');
    assert_failure(&input, "invalid_request");
}

#[test]
fn malformed_input() {
    let valid = request().to_string();
    let inputs = [
        Vec::new(),
        b"PRIVATE-RAW-91c2".to_vec(),
        b"null".to_vec(),
        b"[]".to_vec(),
        b"{}".to_vec(),
        valid.as_bytes()[..valid.len() - 1].to_vec(),
        format!("{valid}{valid}").into_bytes(),
        vec![0xff, 0xfe],
    ];
    for input in inputs {
        assert_failure(&input, "invalid_request");
    }
}

#[test]
fn missing_and_unknown_fields() {
    for key in ["provider", "model", "effort", "prompt", "timeout_ms"] {
        let mut body = request();
        body.as_object_mut().unwrap().remove(key);
        assert_failure(body.to_string().as_bytes(), "invalid_request");
    }
    for key in ["tools", "fast", "PRIVATE-FIELD-44d0"] {
        assert_failure(&with(key, json!(false)), "invalid_request");
    }
}

#[test]
fn invalid_values() {
    let cases = [
        ("provider", json!("codex")),
        ("provider", json!("Claude")),
        ("provider", json!(null)),
        ("model", json!("PRIVATE-MODEL-0b8e")),
        ("model", json!("")),
        ("model", json!(1)),
        ("effort", json!("max")),
        ("effort", json!("")),
        ("effort", json!(true)),
        ("prompt", json!("")),
        ("prompt", json!(" \r\n\t")),
        ("prompt", json!(["PRIVATE-PROMPT-7f3a"])),
        ("prompt", json!(null)),
        ("timeout_ms", json!(99)),
        ("timeout_ms", json!(540001)),
        ("timeout_ms", json!(-1)),
        ("timeout_ms", json!(100.5)),
        ("timeout_ms", json!("1000")),
        ("timeout_ms", json!(null)),
    ];
    for (key, value) in cases {
        assert_failure(&with(key, value), "invalid_request");
    }
}
