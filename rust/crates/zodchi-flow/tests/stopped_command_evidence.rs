//! Replay stopped runs through the status and live text entry points.

use serde_json::{json, Value};
use std::{fs, path::Path, process::Command, time::Duration};
use zodchi_flow::{
    checks,
    journal::{new_run_id, Journal},
    terminal_cli, Exit,
};

const FIXTURE_HOME: &str = "ZODCHI_STOPPED_EVIDENCE_FIXTURE";

fn cli(args: &[&str]) -> (Exit, String) {
    let (exit, text) =
        terminal_cli(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>()).unwrap();
    (exit, text.unwrap_or_default())
}

fn journal(home: &Path) -> (String, Journal) {
    let id = new_run_id();
    let journal = Journal::create(
        home,
        &id,
        &json!({
            "workflow": "code-package", "version": "1", "inputs": { "args": { "label": "fixture" } }
        }),
    )
    .unwrap();
    (id, journal)
}

fn record_stop(journal: &mut Journal, step: &str, receipt: &Value, pid: Option<u32>) -> Value {
    journal.append(json!({
        "kind": "check ended", "step": step, "attempt": 1, "commandIndex": 1, "pid": pid, "result": receipt,
    })).unwrap();
    let at = journal.events().last().unwrap()["at"].clone();
    journal.append(json!({
        "kind": "stop", "step": step, "attempt": 1, "stoppedAt": format!("checks (args.verify exit {})",
            receipt["exitCode"].as_i64().map_or_else(|| "none".into(), |code| code.to_string())),
        "next": "Fix the failing check and verify the candidate again.",
    })).unwrap();
    at
}

fn read_stop(id: &str) -> Value {
    let (short, _) = cli(&["status", id, "--short", "--json"]);
    short.result["run"]["stop"].clone()
}

#[test]
fn stopped_command_evidence() {
    let Some(home) = std::env::var_os(FIXTURE_HOME).map(std::path::PathBuf::from) else {
        let root = checks::temp_dir("test", "stopped-evidence").unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "stopped_command_evidence::stopped_command_evidence",
                "--nocapture",
            ])
            .env(FIXTURE_HOME, &root)
            .env("ZODCHI_HOME", &root)
            .env("ZODCHI_DENYLIST", root.join("private-words.txt"))
            .output()
            .unwrap();
        checks::remove(&root);
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };

    fs::write(home.join("private-words.txt"), "fixture-internal-phrase\n").unwrap();
    let (id, mut failed) = journal(&home);
    let cwd = home.join("checkout");
    fs::create_dir(&cwd).unwrap();
    fs::write(cwd.join("output.txt"), format!(
        "{}\nfixture-internal-phrase\nAuthorization: Bearer fixture-value\nexpected widget count did not match\n",
        "padding ".repeat(200),
    )).unwrap();
    let (evidence, recorded) = checks::run_list(
        &["cat output.txt; exit 7".into()],
        "args.verify",
        &cwd,
        &failed.file("logs/checks-2-1"),
        Duration::from_secs(15),
        &mut |_, _| true,
    );
    assert!(recorded);
    failed.append(json!({ "kind": "heartbeat" })).unwrap();
    let heartbeat = failed.events().last().unwrap()["at"].clone();
    let evidence_at = record_stop(&mut failed, "checks 2.1", &evidence[0], Some(42));
    let stop = read_stop(&id);
    assert_eq!(stop["step"], "checks 2.1");
    assert_eq!(stop["failureKind"], "command_exit");
    assert_eq!(stop["commandStarted"], true);
    assert_eq!(
        stop["command"],
        json!({
            "source": "args.verify", "index": 1, "exitCode": 7, "log": "args-verify-1.log",
        })
    );
    assert_eq!(stop["evidenceAt"], evidence_at);
    assert!(stop["evidenceAgeSec"].is_u64());
    assert_eq!(stop["lastHeartbeat"], heartbeat);
    assert_eq!(
        stop["next"],
        "Fix the failing check and verify the candidate again."
    );
    let excerpt = stop["excerpt"].as_str().unwrap();
    assert!(excerpt.len() <= 1024);
    assert!(excerpt.contains("expected widget count did not match"));
    assert!(excerpt.contains("[private text removed]"));

    // Replacing the log after the check must never change what the status command reads.
    fs::write(
        failed.file("logs/checks-2-1/args-verify-1.log"),
        "replacement log",
    )
    .unwrap();
    let (full, _) = cli(&["status", &id]);
    assert_eq!(full.result["stop"]["excerpt"], stop["excerpt"]);
    let (_, text) = cli(&[
        "wait",
        &id,
        "--on",
        "stage",
        "--after",
        "start",
        "--timeout-min",
        "0",
    ]);
    for visible in [
        "step: checks 2.1",
        "args.verify 1 · exit 7",
        "log: args-verify-1.log",
        "last heartbeat:",
        "expected widget count did not match",
        "next: Fix the failing check",
    ] {
        assert!(text.contains(visible), "{text}");
    }
    for private in [
        "fixture-internal-phrase",
        "fixture-value",
        "replacement log",
        "cat output.txt",
    ] {
        assert!(
            !text.contains(private) && !stop.to_string().contains(private),
            "{private}"
        );
    }
    failed
        .write_value(
            "result.json",
            &json!({
                "verdict": "blocked", "stoppedAt": stop["stoppedAt"], "next": stop["next"],
                "verification": { "evidence": evidence },
            }),
        )
        .unwrap();
    failed
        .append(json!({ "kind": "finished", "verdict": "blocked", "stoppedAt": stop["stoppedAt"] }))
        .unwrap();
    let finished = read_stop(&id);
    assert_eq!(finished["step"], "checks 2.1");
    assert_eq!(finished["command"], stop["command"]);

    for (kind, notes, code, pid, next) in [
        (
            "process_start",
            "bash could not start (/private/shell): denied",
            None,
            None,
            "process startup permissions",
        ),
        (
            "log_setup",
            "the log could not be created",
            None,
            None,
            "Restore write access",
        ),
        (
            "shell_start",
            "",
            Some(-1073741502),
            Some(42),
            "Restore the Bash runtime",
        ),
    ] {
        let (id, mut stopped) = journal(&home);
        let log = stopped.file("logs/checks-1/args-verify-1.log");
        record_stop(
            &mut stopped,
            "checks 1",
            &json!({
                "source": "args.verify", "exitCode": code, "note": notes, "log": log,
            }),
            pid,
        );
        let stop = read_stop(&id);
        assert_eq!(stop["failureKind"], kind);
        assert_eq!(stop["commandStarted"], false);
        assert_eq!(stop["command"]["exitCode"], json!(code));
        assert!(stop["excerpt"].is_null());
        assert!(stop["next"].as_str().unwrap().contains(next));
        let (_, text) = cli(&["status", &id, "--short"]);
        assert!(text.contains("no command started for this stop"), "{text}");
        assert!(!text.contains("/private/shell"), "{text}");
    }

    let (id, mut preflight) = journal(&home);
    preflight
        .append(json!({
            "kind": "stop", "step": "verify full", "stoppedAt": "infrastructure at verify full",
            "what": "Verification environment is missing required tools: fixture-tool.",
        }))
        .unwrap();
    let stop = read_stop(&id);
    assert_eq!(stop["step"], "verify full");
    assert_eq!(stop["failureKind"], "preflight");
    assert_eq!(stop["commandStarted"], false);
    assert!(stop["command"].is_null());

    let (id, mut legacy) = journal(&home);
    let outside = home.join("unrelated.log");
    fs::write(&outside, "unrelated file contents").unwrap();
    record_stop(
        &mut legacy,
        "checks 1",
        &json!({
            "source": "args.verify", "exitCode": 125, "log": outside, "output": "untrusted raw output",
        }),
        Some(42),
    );
    let stop = read_stop(&id);
    assert_eq!(stop["failureKind"], "command_exit");
    assert_eq!(stop["command"]["exitCode"], 125);
    assert!(stop["command"]["log"].is_null());
    assert!(stop["excerpt"].is_null());

    for step in ["start worker", "collect", "write", "fix 2.1", "package"] {
        let (id, mut journal) = journal(&home);
        journal
            .append(json!({ "kind": "stop", "step": step, "next": "Inspect the recorded stop." }))
            .unwrap();
        let stop = read_stop(&id);
        assert_eq!(stop["step"], step);
        assert!(stop["command"].is_null());
        assert_eq!(stop["next"], "Inspect the recorded stop.");
    }
}
