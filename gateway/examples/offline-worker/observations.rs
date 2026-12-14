//! Additional measurements for a completed CLI scenario. This adapter exposes
//! internal limits, decoded protocol events and cross-platform path selection
//! that cannot be observed in a success receipt. It ships in no installer.
use crate::provider::{
    self,
    codex::{self, Event, Frame},
    decisions,
};
use serde_json::{json, Value};
use std::{
    io::{self, Cursor},
    path::Path,
    process::ExitCode,
    sync::mpsc::channel,
};

fn event(item: Event) -> Value {
    match item {
        Event::End(message) => json!({"end":message}),
        Event::Frame(Frame::Notice { method, params }) => json!({"notice":method,"params":params}),
        Event::Frame(Frame::Request { id, method }) => json!({"request":method,"id":id}),
        Event::Frame(Frame::Response { id, reply }) => match reply {
            Ok(result) => json!({"id":id,"result":result}),
            Err(error) => json!({"id":id,"error":error}),
        },
    }
}

fn report(value: crate::Res<Value>) -> Value {
    match value {
        Ok(v) => json!({"Ok":v}),
        Err(reason) => json!({"Err":reason}),
    }
}

fn observe(request: &Value) -> Value {
    let raw = request["stream"].as_str().unwrap_or_default().as_bytes();
    let limit = request["limit"].as_u64().unwrap_or(1024) as usize;
    match request["op"].as_str().unwrap() {
        "home" => json!(decisions::journal_home()),
        "decisions" => report(decisions::call(Path::new("."), &request["request"])),
        "claude-time" => {
            report(provider::role_timeout(&request["role"]).map(|t| json!(t.as_nanos())))
        }
        "codex-time" => report(codex::timeout(&request["role"]).map(|t| json!(t.as_nanos()))),
        "locate" => {
            let path = std::env::join_paths(
                request["path"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap()),
            )
            .unwrap();
            report(
                codex::locate(
                    request["explicit"].as_str().map(Into::into),
                    &path,
                    request["windows"] == true,
                    request["arm"] == true,
                )
                .map(|file| json!(file)),
            )
        }
        "frames" => {
            let (tx, rx) = channel();
            codex::read_frames(
                Cursor::new(raw),
                tx,
                limit,
                request["total"].as_u64().unwrap_or(4096) as usize,
            );
            json!(rx.into_iter().map(event).collect::<Vec<_>>())
        }
        "lines" => {
            let mut cursor = Cursor::new(raw);
            let mut out = Vec::new();
            loop {
                match codex::line(&mut cursor, limit) {
                    Ok(Some(line)) => out.push(json!(String::from_utf8_lossy(&line))),
                    Ok(None) => {
                        out.push(Value::Null);
                        break;
                    }
                    Err(e) => {
                        out.push(json!({"error":e}));
                        break;
                    }
                }
            }
            Value::Array(out)
        }
        _ => panic!("unknown observation"),
    }
}

pub fn run() -> ExitCode {
    let input: Value = serde_json::from_reader(io::stdin().lock()).unwrap();
    println!("{}", observe(&input));
    ExitCode::SUCCESS
}
