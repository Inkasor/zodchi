use super::*;

#[test]
fn formatter_is_included_once_in_candidate_round() {
    let root = temp_dir("test", "accounting-formatter").unwrap();
    let mut journal = Journal::create(&root, "accounting", &json!({})).unwrap();
    let evidence = vec![json!({"command":"check"})];
    journal.append(json!({"kind":"check ended", "step":"formatter", "attempt":1, "commandIndex":1, "result":{"command":"format"}})).unwrap();
    accounting::command(
        &mut journal,
        "formatter",
        1,
        1,
        json!({"cpuMs":2, "writeBytes":600 * 1024 * 1024}),
    )
    .unwrap();
    journal.append(json!({"kind":"check ended", "step":"checks", "attempt":1, "commandIndex":1, "result":evidence[0]})).unwrap();
    accounting::command(
        &mut journal,
        "checks",
        1,
        1,
        json!({"cpuMs":3, "writeBytes":1}),
    )
    .unwrap();
    accounting::round_with_prefix(
        &mut journal,
        "checks",
        1,
        &evidence,
        &["formatter".into(), "formatter".into()],
    )
    .unwrap();
    let row = journal.last("accounting", "checks", 1).unwrap();
    assert_eq!(row["writeBytes"], 600 * 1024 * 1024 + 1);
    assert_eq!(row["largest"]["command"], "format");
    assert_eq!(row["largest"]["step"], "formatter");
    remove(&root);
}

#[test]
fn accounting_rows_do_not_change_recovered_results() {
    let root = temp_dir("test", "accounting-replay").unwrap();
    let mut journal = Journal::create(&root, "accounting", &json!({})).unwrap();
    let commands = vec!["exit 0".to_string()];
    let logs = root.join("logs");
    let batch = CheckBatch {
        step: "checks",
        round: 1,
        attempt: 1,
        tree: "tree",
        head: None,
        logs: &logs,
        limit: Duration::from_secs(10),
        environment: CommandEnvironment::default(),
        checks: ("checks", &commands),
        verify: ("verify", &[]),
    };
    let groups = [("checks", commands.as_slice(), false)];
    let result = CommandExit {
        code: Some(0),
        ..CommandExit::default()
    }
    .evidence(&commands[0], "checks", &command_log(&logs, "checks", 1));
    journal.append(json!({"kind":"check started", "step":"checks", "attempt":1, "tree":"tree", "commandIndex":1, "pid":42})).unwrap();
    journal.append(json!({"kind":"check ended", "step":"checks", "attempt":1, "tree":"tree", "commandIndex":1, "pid":42, "result":result})).unwrap();
    let before = batch.recover(&journal, &groups).unwrap();
    let digest = sha256_hex(super::result(&before).unwrap().to_string());
    accounting::command(
        &mut journal,
        "checks",
        1,
        1,
        json!({"cpuMs": 12, "writeBytes": 34, "writeOps": 1, "readBytes": 5}),
    )
    .unwrap();
    accounting::round(&mut journal, "checks", 1, &before).unwrap();
    let (reopened, _) = Journal::open(&root, "accounting").unwrap();
    let after = batch.recover(&reopened, &groups).unwrap();
    assert_eq!(
        digest,
        sha256_hex(super::result(&after).unwrap().to_string())
    );
    remove(&root);
}

#[test]
fn single_command_round_is_recorded_once() {
    let root = temp_dir("test", "accounting-single").unwrap();
    let mut journal = Journal::create(&root, "accounting", &json!({})).unwrap();
    let evidence = vec![json!({"command":"check"})];
    journal
        .append(json!({"kind":"check ended", "step":"prepare", "attempt":1,
        "commandIndex":1, "result":evidence[0]}))
        .unwrap();
    accounting::command(
        &mut journal,
        "prepare",
        1,
        1,
        json!({"cpuMs":12, "writeBytes":34, "writeOps":1, "readBytes":5}),
    )
    .unwrap();
    accounting::round(&mut journal, "prepare", 1, &evidence).unwrap();
    accounting::round(&mut journal, "prepare", 1, &evidence).unwrap();
    let rows: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| row["kind"] == "accounting" && row["action"] == "round")
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["writeBytes"], 34);
    assert_eq!(rows[0]["largest"]["commandIndex"], 1);
    remove(&root);
}

#[cfg(not(windows))]
#[test]
fn non_windows_reports_unavailable() {
    accounting::reset();
    let row = accounting::take();
    assert_eq!(row["writeBytes"], "unavailable");
    assert!(row["reason"].is_string());
}

#[cfg(windows)]
#[test]
fn settled_job_reports_written_bytes_and_cpu() {
    let root = temp_dir("test", "accounting-job").unwrap();
    accounting::reset();
    let (exit, timed_out) = run_one(
        &find_bash(),
        "dd if=/dev/zero of=fixture bs=1048576 count=2",
        &root,
        &root.join("log"),
        Duration::from_secs(30),
        &CommandEnvironment::default(),
        None,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(exit.code, Some(0));
    assert!(!timed_out);
    let row = accounting::take();
    assert!(row["writeBytes"].as_u64().unwrap() >= 2 * 1024 * 1024);
    assert!(row["cpuMs"].as_u64().is_some());
    remove(&root);
}
