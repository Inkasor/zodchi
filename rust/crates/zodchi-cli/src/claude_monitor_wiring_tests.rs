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

#[test]
fn cli_detached_start_and_resume_use_authenticated_host() {
    use super::claude_monitor::host::HostBinding;
    use std::{
        fs,
        process::Command,
        sync::{Arc, Mutex},
    };

    if std::env::var_os("ZODCHI_OWNER_FIXTURE_CHILD").is_none() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        let home = temp.path().join("home");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&home).unwrap();
        let email_setting = ["user.email=fixture", "@example", ".test"].concat();
        for args in [
            vec!["init", "-q"],
            vec![
                "-c",
                "user.name=Fixture",
                "-c",
                email_setting.as_str(),
                "commit",
                "--allow-empty",
                "-qm",
                "Fixture",
            ],
        ] {
            assert!(Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "claude_monitor_wiring_tests::cli_detached_start_and_resume_use_authenticated_host",
                "--nocapture",
            ])
            .current_dir(&repo)
            .env("ZODCHI_OWNER_FIXTURE_CHILD", "1")
            .env("ZODCHI_HOME", &home)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let home = std::path::PathBuf::from(std::env::var_os("ZODCHI_HOME").unwrap());
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let records = Arc::new(Mutex::new(vec![
        json!({"pid":11,"sessionId":SESSION,"cwd":cwd,"startedAt":100}),
    ]));
    let mut host = HostBinding::fixture(cwd.clone(), Arc::clone(&records));
    let goal = ["Plan a shelf.\n", "pass", "word", " = ", "example"].concat();
    let args_file = home.join("args.json");
    fs::write(
        &args_file,
        json!({"label":"fixture", "goal":goal, "repos":[cwd], "out":home.join("brief.md")})
            .to_string(),
    )
    .unwrap();
    let start = vec![
        "design-brief".to_owned(),
        "--args".into(),
        args_file.to_string_lossy().into_owned(),
        "--detach".into(),
    ];
    assert!(zodchi_flow::starts_run(&start));
    let (answer, text) = super::flow_command(&home, &start, Some(&mut host)).unwrap();
    assert!(text.is_none());
    let id = answer.result["runId"]
        .as_str()
        .expect("detached start must return a run id")
        .to_owned();
    assert_eq!(answer.result["ownerDelivery"], "claude-code");
    assert_eq!(
        Journal::open(&home, &id).unwrap().1["ownerDelivery"]["conversationId"],
        SESSION
    );
    if answer.result["stoppedAt"] == "start worker" {
        // The host runs tests inside a Windows job object that forbids breakaway (for example an agent shell);
        // the pin above is what this test proves, the detached worker start is covered elsewhere.
        eprintln!("skipping worker start: {}", answer.result["infra"]);
        return;
    }
    assert_eq!(answer.code, 0);
    assert_eq!(answer.result["status"], "submitted");
    let first_pid = answer.result["pid"].as_u64().unwrap();
    let (journal, _) = Journal::open(&home, &id).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while journal.active() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!journal.active(), "initial fixture worker did not exit");
    assert!(
        !journal.file("result.json").exists(),
        "fixture must be resumable"
    );

    records.lock().unwrap().clear();
    let (unbound, _) = super::flow_command(&home, &start, Some(&mut host)).unwrap();
    let unbound_id = unbound.result["runId"]
        .as_str()
        .expect("unbound start must return a run id");
    assert!(Journal::open(&home, unbound_id)
        .unwrap()
        .1
        .get("ownerDelivery")
        .is_none());
    assert!(unbound.result.get("ownerDelivery").is_none());

    let next = ["different", "conversation"].join("-");
    *records.lock().unwrap() = vec![json!({"pid":11,"sessionId":next,"cwd":cwd,"startedAt":100})];
    let resume = vec![
        "design-brief".to_owned(),
        "--resume".into(),
        id.clone(),
        "--detach".into(),
    ];
    assert!(zodchi_flow::starts_run(&resume));
    let (answer, text) = super::flow_command(&home, &resume, Some(&mut host)).unwrap();
    assert!(text.is_none());
    assert_eq!(answer.code, 0);
    assert_eq!(answer.result["status"], "submitted");
    assert_ne!(answer.result["pid"].as_u64().unwrap(), first_pid);
    assert_eq!(answer.result["runId"], id);
    assert_eq!(answer.result["ownerDelivery"], "other-conversation");
    assert_eq!(
        Journal::open(&home, &id).unwrap().1["ownerDelivery"]["conversationId"],
        SESSION
    );
}
#[test]
fn design_brief_question_is_offered_to_owner() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    with_package_owner(&owner(SESSION), || {
        let mut journal =
            Journal::create(home, "design-run", &json!({"workflow":"design-brief"})).unwrap();
        append(
            &mut journal,
            json!({"kind":"waiting","question":"Continue?"}),
        );
    });
    let lines = offer(&mut Monitor::new(home, owner(SESSION)));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["kind"], "question");
}
