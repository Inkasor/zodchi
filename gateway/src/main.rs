mod claude;
mod jobs;
mod process;
mod provider;
mod queue;
mod roles;
mod store;

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub type Res<T> = Result<T, String>;

const LIMIT: u64 = 1 << 20;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [a] if a == "--version" => emit(concat!("zodchi-gateway ", env!("CARGO_PKG_VERSION")), 0),
        [a] if a == "once" => match once() {
            Ok(v) => emit(&v.to_string(), 0),
            Err(e) => fail(e),
        },
        [cmd, ..] if cmd == "run" || cmd == "work" || cmd == "status" => {
            match jobs::dispatch(&args) {
                Ok(code) => ExitCode::from(code),
                Err(e) => {
                    eprintln!("zodchi-gateway: {e}");
                    ExitCode::from(2)
                }
            }
        }
        _ => fail("usage"),
    }
}

fn emit(line: &str, code: u8) -> ExitCode {
    match writeln!(std::io::stdout(), "{line}") {
        Ok(()) => ExitCode::from(code),
        Err(_) => ExitCode::from(2),
    }
}

fn fail(error: &str) -> ExitCode {
    let code = if error == "timeout" { 3 } else { 2 };
    emit(&json!({"ok": false, "error": error}).to_string(), code)
}

fn once() -> Result<Value, &'static str> {
    let mut input = Vec::new();
    std::io::stdin()
        .lock()
        .take(LIMIT + 1)
        .read_to_end(&mut input)
        .map_err(|_| "invalid_request")?;
    let (model, effort, prompt, timeout) = parse(&input).ok_or("invalid_request")?;
    let start = Instant::now();
    let reply = claude::ask(&model, &effort, &prompt, timeout)?;
    Ok(json!({
        "ok": true,
        "text": reply["text"],
        "model": reply["model"],
        "elapsed_ms": start.elapsed().as_millis() as u64,
        "usage": reply["usage"]
    }))
}

fn parse(input: &[u8]) -> Option<(String, String, String, Duration)> {
    if input.len() as u64 > LIMIT {
        return None;
    }
    let value: Value = serde_json::from_slice(input).ok()?;
    let object = value.as_object()?;
    if object.len() != 5 || pairs(input) != 5 {
        return None;
    }
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    if text("provider")? != "claude" {
        return None;
    }
    let model = text("model").filter(|v| matches!(v.as_str(), "haiku" | "sonnet" | "opus"))?;
    let effort = text("effort").filter(|v| matches!(v.as_str(), "low" | "medium" | "high"))?;
    let prompt = text("prompt").filter(|v| !v.trim().is_empty())?;
    let ms = object
        .get("timeout_ms")?
        .as_u64()
        .filter(|v| (100..=540_000).contains(v))?;
    Some((model, effort, prompt, Duration::from_millis(ms)))
}

// Counts key separators outside strings, so duplicate keys cannot hide in a parsed map.
fn pairs(input: &[u8]) -> usize {
    let (mut count, mut quoted, mut escaped) = (0, false, false);
    for &byte in input {
        if escaped {
            escaped = false;
        } else if quoted && byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            quoted = !quoted;
        } else if !quoted && byte == b':' {
            count += 1;
        }
    }
    count
}
