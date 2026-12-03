use super::claude_channel::{provision_original, Endpoint, NativePackage};
use serde_json::{json, Value};
use std::{collections::VecDeque, path::Path};
use zodchi_core::util::Result;
use zodchi_flow::journal::Journal;

const CHAT_A: &str = "7a861810-5f02-40bd-a07c-13f243b82f09";
const CHAT_B: &str = "7a861810-5f02-40bd-a07c-13f243b82f10";

struct Flow<'a> {
    home: &'a Path,
    starts: VecDeque<&'static str>,
    resumes: Vec<String>,
}

fn append(journal: &mut Journal, row: Value) {
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    journal.append(row).unwrap();
}

impl NativePackage for Flow<'_> {
    fn start(&mut self, _: &Value) -> Result<Value> {
        let id = self.starts.pop_front().expect("unexpected native start");
        let mut journal = Journal::create(
            self.home,
            id,
            &json!({
                "workflow": "code-package",
                "ownerDelivery": {"host": "codex", "conversationId": "forged"}
            }),
        )?;
        // The first notice exists before native start returns.
        append(
            &mut journal,
            json!({"kind": "waiting", "question": "Continue?"}),
        );
        Ok(json!({"runId": id, "status": "running"}))
    }

    fn resume(&mut self, id: &str) -> Result<Value> {
        self.resumes.push(id.to_owned());
        let (mut journal, _) = Journal::open(self.home, id)?;
        append(&mut journal, json!({"kind": "stop", "stoppedAt": "checks"}));
        Ok(json!({"runId": id, "status": "running"}))
    }
}

fn ready(endpoint: &mut Endpoint, flow: &mut Flow<'_>) {
    let response = endpoint
        .receive(
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05", "capabilities": {},
                    "clientInfo": {"name": "fixture", "version": "1"}
                }
            }),
            flow,
        )
        .unwrap();
    assert_eq!(response["id"], 1);
    let caps = &response["result"]["capabilities"];
    assert_eq!(caps["experimental"]["claude/channel"], json!({}));
    assert!(caps["tools"].is_object());
    assert!(poll(endpoint).is_empty());
    assert!(endpoint
        .receive(
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            flow,
        )
        .is_none());
    let response = endpoint
        .receive(
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            flow,
        )
        .unwrap();
    let mut names: Vec<_> = response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["resume_code_package", "start_code_package"]);
}

fn call(ep: &mut Endpoint, flow: &mut Flow<'_>, name: &str, args: Value) -> Value {
    ep.receive(
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": name, "arguments": args}
        }),
        flow,
    )
    .unwrap()["result"]
        .clone()
}

fn start(ep: &mut Endpoint, flow: &mut Flow<'_>, op: &str) -> Value {
    call(
        ep,
        flow,
        "start_code_package",
        json!({"operationId": op, "args": {}}),
    )
}

fn run_id(result: &Value) -> String {
    assert_ne!(result["isError"], json!(true));
    let body: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    body["runId"].as_str().unwrap().to_owned()
}

fn poll(endpoint: &mut Endpoint) -> Vec<String> {
    let mut keys = Vec::new();
    endpoint
        .poll(|frame| {
            assert_eq!(frame["method"], "notifications/claude/channel");
            keys.push(
                frame["params"]["meta"]["event_id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            );
            Ok(())
        })
        .unwrap();
    keys
}

#[test]
fn packaged_stdio_manifest_selects_the_native_endpoint() {
    let manifest: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../plugins/claude-code/core/.claude-plugin/plugin.json"
    )))
    .unwrap();
    assert_eq!(manifest["name"], "zodchi-core");
    assert_eq!(
        manifest["mcpServers"]["zodchi-flow"],
        json!({"command": "${ZODCHI_CHANNEL_EXE}", "args": ["claude-channel", "stdio"]})
    );
    assert!(manifest.get("hooks").is_none());
}

#[test]
fn one_initialized_connection_registers_successive_native_runs() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let binding = provision_original(home, CHAT_A).unwrap();
    let mut ep = Endpoint::open(&binding).unwrap();
    let mut flow = Flow {
        home,
        starts: VecDeque::from(["actual-a1", "actual-a2"]),
        resumes: Vec::new(),
    };
    ready(&mut ep, &mut flow);
    assert!(poll(&mut ep).is_empty());

    let first = start(&mut ep, &mut flow, "start-one");
    assert_eq!(run_id(&first), "actual-a1");
    assert_eq!(poll(&mut ep), ["actual-a1:1"]);
    let (mut journal, _) = Journal::open(home, "actual-a1").unwrap();
    append(
        &mut journal,
        json!({"kind": "finished", "verdict": "approved"}),
    );
    assert!(poll(&mut ep).is_empty());
    journal
        .write_value("result.json", &json!({"verdict": "approved"}))
        .unwrap();
    assert_eq!(poll(&mut ep), ["actual-a1:2"]);
    assert!(poll(&mut ep).is_empty());

    assert_eq!(run_id(&start(&mut ep, &mut flow, "start-two")), "actual-a2");
    assert_eq!(poll(&mut ep), ["actual-a2:1"]);
    assert!(flow.starts.is_empty());
    assert!(flow.resumes.is_empty());
}

#[test]
fn reconnect_keeps_ownership_and_does_not_retry_an_uncertain_write() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let a = provision_original(home, CHAT_A).unwrap();
    let b = provision_original(home, CHAT_B).unwrap();
    let mut ea = Endpoint::open(&a).unwrap();
    let mut eb = Endpoint::open(&b).unwrap();
    let mut fa = Flow {
        home,
        starts: VecDeque::from(["actual-a"]),
        resumes: Vec::new(),
    };
    let mut fb = Flow {
        home,
        starts: VecDeque::from(["actual-b"]),
        resumes: Vec::new(),
    };
    ready(&mut ea, &mut fa);
    ready(&mut eb, &mut fb);
    assert_eq!(run_id(&start(&mut ea, &mut fa, "same-key")), "actual-a");
    assert_eq!(run_id(&start(&mut eb, &mut fb, "same-key")), "actual-b");

    let forged = call(
        &mut eb,
        &mut fb,
        "start_code_package",
        json!({"operationId": "forged", "conversationId": CHAT_A, "args": {}}),
    );
    assert_eq!(forged["isError"], true);
    let denied = call(
        &mut eb,
        &mut fb,
        "resume_code_package",
        json!({"operationId": "foreign", "runId": "actual-a"}),
    );
    assert_eq!(denied["isError"], true);
    assert!(fb.resumes.is_empty());
    assert_eq!(poll(&mut eb), ["actual-b:1"]);
    assert_eq!(poll(&mut ea), ["actual-a:1"]); // flushed, not inbox-acknowledged
    drop(ea);

    let mut ea = Endpoint::open(&a).unwrap();
    ready(&mut ea, &mut fa);
    assert_eq!(run_id(&start(&mut ea, &mut fa, "same-key")), "actual-a");
    assert!(poll(&mut ea).is_empty());
    let before = Journal::open(home, "actual-a").unwrap().1;
    let resumed = call(
        &mut ea,
        &mut fa,
        "resume_code_package",
        json!({"operationId": "resume-a", "runId": "actual-a"}),
    );
    assert_eq!(run_id(&resumed), "actual-a");
    assert_eq!(fa.resumes, ["actual-a"]);
    let after = Journal::open(home, "actual-a").unwrap().1;
    assert_eq!(before["ownerDelivery"], after["ownerDelivery"]);
    assert_eq!(poll(&mut ea), ["actual-a:2"]);
    assert!(poll(&mut eb).is_empty());
}
