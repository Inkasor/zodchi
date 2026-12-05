use super::claude_monitor::Monitor;
use serde_json::{json, Value};
use std::{io, path::Path};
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
