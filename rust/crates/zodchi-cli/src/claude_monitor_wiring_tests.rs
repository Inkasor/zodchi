use super::{
    claude_channel::{provision_original, Endpoint, NativePackage},
    claude_monitor::Monitor,
};
use serde_json::{json, Value};
use std::{io, path::Path};
use zodchi_core::util::Result;
use zodchi_flow::journal::{
    owner_delivery::{with_package_owner, Host, Owner},
    Journal,
};

const SESSION: &str = "7a861810-5f02-40bd-a07c-13f243b82f09";

fn owner(session: &str) -> Owner {
    Owner::new(Host::ClaudeCode, session).unwrap()
}

fn append(journal: &mut Journal, event: Value) {
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    journal.append(event).unwrap();
}

fn create(home: &Path, id: &str) -> Journal {
    let mut journal = Journal::create(home, id, &json!({"workflow":"code-package"})).unwrap();
    append(
        &mut journal,
        json!({"kind":"waiting","question":"Continue?\nAsk the owner."}),
    );
    journal
}

struct Native<'a>(&'a Path);

impl NativePackage for Native<'_> {
    fn start(&mut self, _: &Value) -> Result<Value> {
        create(self.0, "actual-a");
        Ok(json!({"runId":"actual-a","status":"running"}))
    }

    fn resume(&mut self, _: &str) -> Result<Value> {
        panic!("the monitor must not resume a package")
    }
}

fn check_line(line: &[u8]) -> Value {
    assert!(line.len() <= 1024);
    assert_eq!(line.last(), Some(&b'\n'));
    assert!(!line[..line.len() - 1]
        .iter()
        .any(|b| matches!(*b, b'\n' | b'\r')));
    serde_json::from_slice(line).unwrap()
}

fn offer(monitor: &mut Monitor) -> Vec<Value> {
    let mut lines = Vec::new();
    monitor
        .tick(
            || true,
            |line| {
                lines.push(check_line(line));
                Ok(())
            },
        )
        .unwrap();
    lines
}

fn quiet(monitor: &mut Monitor) {
    monitor
        .tick(
            || panic!("idle, foreign, or uncertain data must not query the host"),
            |_| panic!("unexpected stdout"),
        )
        .unwrap();
}

#[test]
fn release_cli_routes_monitor_without_flow_or_job_arguments() {
    let args = ["claude-monitor".to_owned(), "foreign-run".to_owned()];
    match super::main_inner(&args, false) {
        Err(error) => assert_eq!(error.diagnostic.unwrap().0, "Usage: zodchi claude-monitor"),
        Ok(_) => panic!("monitor command accepted a destination argument"),
    }
}

#[test]
fn default_mcp_pins_a_real_start_and_only_monitor_offers_it() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let binding = provision_original(home, SESSION).unwrap();
    let mut ep = Endpoint::open_tools_only(&binding).unwrap();
    let mut native = Native(home);
    let init = ep
        .receive(
            json!({
                "jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2024-11-05","capabilities":{},
                          "clientInfo":{"name":"fixture","version":"1"}}
            }),
            &mut native,
        )
        .unwrap();
    let caps = &init["result"]["capabilities"];
    assert!(caps["tools"].is_object());
    assert!(caps["experimental"].get("claude/channel").is_none());
    assert!(ep
        .receive(
            json!({
                "jsonrpc":"2.0","method":"notifications/initialized"
            }),
            &mut native
        )
        .is_none());

    let response = ep
        .receive(
            json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"start_code_package",
                          "arguments":{"operationId":"start-one","args":{}}}
            }),
            &mut native,
        )
        .unwrap();
    assert_ne!(response["result"]["isError"], true);
    let result: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(result["runId"], "actual-a");
    assert_eq!(
        zodchi_flow::journal::owner_delivery::operation_key(home, "actual-a", &owner(SESSION))
            .unwrap()
            .as_deref(),
        Some(zodchi_core::util::sha256_hex("start-one").as_str())
    );
    ep.poll(|_| panic!("default MCP must not send a notice"))
        .unwrap();

    let mut monitor = Monitor::new(home, owner(SESSION));
    let lines = offer(&mut monitor);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["event_id"], "actual-a:1");
    assert_eq!(lines[0]["kind"], "question");
    quiet(&mut monitor);

    let (mut journal, _) = Journal::open(home, "actual-a").unwrap();
    append(
        &mut journal,
        json!({"kind":"finished","verdict":"approved"}),
    );
    quiet(&mut monitor);
    journal
        .write_value("result.json", &json!({"verdict":"approved"}))
        .unwrap();
    let lines = offer(&mut monitor);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["event_id"], "actual-a:2");
    assert_eq!(lines[0]["kind"], "completed");
    quiet(&mut Monitor::new(home, owner(SESSION))); // flush was not acknowledgment
}

#[test]
fn only_exact_owner_data_wakes_the_host_and_uncertain_write_survives_restart() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let a = owner(SESSION);
    with_package_owner(&owner("different-session"), || create(home, "foreign"));
    create(home, "unbound");
    let mut monitor = Monitor::new(home, a.clone());
    quiet(&mut monitor);

    let mut journal = with_package_owner(&a, || create(home, "actual-a"));
    let mut checked = false;
    monitor
        .tick(
            || {
                checked = true;
                false
            },
            |_| panic!("stale binding wrote"),
        )
        .unwrap();
    assert!(checked);
    assert!(monitor
        .tick(
            || true,
            |line| {
                assert_eq!(check_line(line)["event_id"], "actual-a:1");
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
        )
        .is_err());
    drop(monitor);

    let mut rejoined = Monitor::new(home, a);
    quiet(&mut rejoined);
    append(&mut journal, json!({"kind":"stop","stoppedAt":"checks"}));
    let lines = offer(&mut rejoined);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["event_id"], "actual-a:2");
    assert_eq!(lines[0]["kind"], "stopped");
}

#[test]
fn resumed_host_selects_authorized_conversation_and_rejects_foreign_records() {
    use super::{
        claude_channel::LiveBinding,
        claude_monitor::{host::HostBinding, tick_host},
    };
    use std::sync::{Arc, Mutex};
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let cwd = home.canonicalize().unwrap();
    let resumed = ["conversation", "a"].join("-");
    let next = ["conversation", "b"].join("-");
    let record = |pid: u32, id: &str, dir: &Path| json!({"pid": pid, "sessionId": id, "cwd": dir, "startedAt": 100});
    let records = Arc::new(Mutex::new(vec![record(11, &resumed, &cwd)]));
    let fixture = || {
        let mut host = HostBinding::fixture(cwd.clone(), Arc::clone(&records));
        host.set_fixture_session(&["conversation", "env"].join("-"));
        host
    };
    let mut host = fixture();
    let mut channel_host = fixture();
    assert!(channel_host.authorize());
    let binding = LiveBinding::from_fixture(home, channel_host).unwrap();
    let mut ep = Endpoint::open_tools_only(&binding).unwrap();
    let mut native = Native(home);
    ep.receive(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2024-11-05","capabilities":{},
            "clientInfo":{"name":"fixture","version":"1"}}}),
        &mut native,
    )
    .unwrap();
    assert!(ep
        .receive(
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            &mut native,
        )
        .is_none());
    let response = ep
        .receive(
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"start_code_package",
                "arguments":{"operationId":"start-one","args":{}}}}),
            &mut native,
        )
        .unwrap();
    assert_ne!(response["result"]["isError"], true);
    let mut current = None;
    let mut tick = || {
        let mut events = Vec::new();
        tick_host(home, &mut host, &mut current, |line| {
            events.push(check_line(line)["event_id"].as_str().unwrap().to_owned());
            Ok(())
        })
        .unwrap();
        events
    };
    records.lock().unwrap().clear();
    assert!(tick().is_empty(), "missing agent record allowed a write");
    *records.lock().unwrap() = vec![record(11, &resumed, &cwd)];
    assert_eq!(tick(), ["actual-a:1"]);

    provision_original(home, &next).unwrap();
    with_package_owner(&owner(&next), || create(home, "actual-b"));
    *records.lock().unwrap() = vec![record(11, &next, &cwd)];
    assert_eq!(tick(), ["actual-b:1"]);

    with_package_owner(&owner(&next), || create(home, "actual-c"));
    *records.lock().unwrap() = vec![record(12, &next, &cwd)];
    assert!(tick().is_empty(), "foreign process wrote");
    let other = home.join("other");
    std::fs::create_dir(&other).unwrap();
    *records.lock().unwrap() = vec![record(11, &next, &other)];
    assert!(tick().is_empty(), "foreign directory wrote");
    *records.lock().unwrap() = vec![record(11, &next, &cwd)];
    assert_eq!(tick(), ["actual-c:1"]);
}
