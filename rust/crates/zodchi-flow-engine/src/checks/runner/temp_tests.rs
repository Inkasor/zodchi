use super::*;

#[test]
fn round_temp_records_and_removes_files_after_all_exit_modes() {
    let root = temp_dir("test", "round-temp").unwrap();
    let checkout = root.join("checkout");
    let mut journal = Journal::create(&root, "round", &json!({})).unwrap();
    for (index, cmd) in [
        "printf x > \"$TEMP/item-one\"",
        "printf x > \"$TEMP/item-two\"; exit 3",
        "printf x > \"$TEMP/item-three\"; sleep 3",
    ]
    .iter()
    .enumerate()
    {
        let temp = RoundTemp::for_attempt(&checkout, &mut journal, "checks", index as u32).unwrap();
        let path = temp.path.clone();
        let mut extra = BTreeMap::new();
        temp.bind(&mut extra);
        for name in ["TMP", "TEMP", "TMPDIR"] {
            assert_eq!(extra[name], path.to_string_lossy());
        }
        let env = CommandEnvironment {
            repo: None,
            extra: Some(&extra),
        };
        let log = root.join(format!("{index}.log"));
        let (exit, timed_out) = run_one(
            &find_bash(),
            cmd,
            &root,
            &log,
            Duration::from_secs(1),
            &env,
            None,
            |_, _| Ok(()),
        )
        .unwrap();
        if index == 0 {
            assert_eq!(exit.code, Some(0));
        }
        if index == 1 {
            assert_eq!(exit.code, Some(3));
        }
        if index == 2 {
            assert!(timed_out);
        }
        temp.finish(&mut journal, "checks", index as u32);
        assert!(!path.exists());
        let event = journal.events().last().unwrap();
        assert_eq!(event["tempLeftovers"]["count"], 1);
        assert_eq!(event["tempLeftovers"]["bytes"], 1);
        assert_eq!(event["tempLeftovers"]["prefixes"]["item-*"], 1);
    }
    remove(&root);
}

#[test]
fn stale_round_temp_is_removed() {
    let root = temp_dir("test", "round-stale").unwrap();
    let checkout = root.join("checkout");
    let mut child = Command::new(find_bash())
        .arg("-c")
        .arg("exit 0")
        .spawn()
        .unwrap();
    let pid = child.id();
    child.wait().unwrap();
    let stale = RoundTemp::temp_root(&checkout).join(format!(".zt-{pid}-deadbeef"));
    fs::create_dir_all(stale.parent().unwrap()).unwrap();
    fs::create_dir(&stale).unwrap();
    write_json_atomic(
        &RoundTemp::owner_path(&stale),
        &json!({ "pid": pid, "start": "old" }),
    )
    .unwrap();
    let mut journal = Journal::create(&root, "stale", &json!({})).unwrap();
    let temp = RoundTemp::for_attempt(&checkout, &mut journal, "checks", 1).unwrap();
    assert!(!stale.exists());
    temp.finish(&mut journal, "checks", 1);
    remove(&root);
}

#[test]
fn check_created_owner_directory_is_measured_and_removed() {
    let root = temp_dir("test", "round-dot-owner").unwrap();
    let mut journal = Journal::create(&root, "owner-entry", &json!({})).unwrap();
    let temp = RoundTemp::for_attempt(&root.join("checkout"), &mut journal, "checks", 1).unwrap();
    let path = temp.path.clone();
    let mut env = BTreeMap::new();
    temp.bind(&mut env);
    let status = Command::new(find_bash())
        .args([
            "-c",
            r#"mkdir "$TEMP/.owner" && printf abc > "$TEMP/.owner/data""#,
        ])
        .envs(env)
        .status()
        .unwrap();
    assert!(status.success());
    temp.finish(&mut journal, "checks", 1);
    assert!(!path.exists());
    assert!(!RoundTemp::owner_path(&path).exists());
    let data = journal::latest_temp_leftovers(journal.events()).unwrap();
    assert_eq!(data["count"], 2);
    assert_eq!(data["bytes"], 3);
    assert_eq!(data["prefixes"], json!({ ".owner": 1 }));
    remove(&root);
}

#[test]
fn sweep_finds_directories_without_readable_owners_and_preserves_live_ones() {
    let root = temp_dir("test", "round-orphans").unwrap();
    let checkout = root.join("checkout");
    let mut journal = Journal::create(&root, "orphans", &json!({})).unwrap();
    let live = RoundTemp::for_attempt(&checkout, &mut journal, "checks", 1).unwrap();
    let temp_root = RoundTemp::temp_root(&checkout);
    let missing = temp_root.join("missing");
    let damaged = temp_root.join("damaged");
    let outside = checkout.join("untouched");
    fs::create_dir(&missing).unwrap();
    fs::create_dir(&damaged).unwrap();
    fs::write(RoundTemp::owner_path(&damaged), b"{").unwrap();
    fs::create_dir_all(&outside).unwrap();
    RoundTemp::sweep(&checkout);
    assert!(!missing.exists());
    assert!(!damaged.exists());
    assert!(!RoundTemp::owner_path(&damaged).exists());
    assert!(outside.is_dir());
    assert!(live.path.is_dir());
    live.finish(&mut journal, "checks", 1);
    remove(&root);
}

#[test]
fn reconcile_discards_records_for_an_absent_directory() {
    let root = temp_dir("test", "round-uncreated").unwrap();
    let checkout = root.join("checkout");
    let mut journal = Journal::create(&root, "allocation", &json!({})).unwrap();
    let temp = RoundTemp::for_attempt(&checkout, &mut journal, "checks", 1).unwrap();
    fs::remove_dir(&temp.path).unwrap();
    RoundTemp::reconcile(&checkout, &mut journal, "checks", 1);
    assert!(!RoundTemp::owner_path(&temp.path).exists());
    assert!(journal
        .read_value(&RoundTemp::record_name("checks", 1))
        .is_none());
    assert!(journal.last("cleanup", "checks", 1).is_none());
    remove(&root);
}

#[test]
fn batch_reconciles_temp_when_the_settled_command_has_no_result() {
    let root = temp_dir("test", "round-unknown").unwrap();
    let mut journal = Journal::create(&root, "unknown", &json!({})).unwrap();
    let paths = ProjectPaths {
        cache: root.join("cache"),
        parent: root.join("checks").join("repo"),
        repository: None,
    };
    let files = open_slot_in(&root.join("locks")).unwrap();
    let mut slot = CheckSlot::acquire_open(&root, &mut journal, "checks", 1, vec![files]).unwrap();
    let temp =
        RoundTemp::for_attempt(&paths.parent.join("checkout"), &mut journal, "checks", 1).unwrap();
    fs::write(temp.path.join("partial"), b"abc").unwrap();
    let mut event = json!({ "kind": "check started", "step": "checks", "attempt": 1, "tree": "tree", "commandIndex": 1, "pid": 42 });
    journal.append(event.clone()).unwrap();
    event["kind"] = json!("check ended");
    event["reaped"] = json!("absent");
    journal.append(event).unwrap();

    let logs = journal.file("logs");
    let commands = ["exit 0".into()];
    let batch = CheckBatch {
        step: "checks",
        attempt: 1,
        round: 1,
        tree: "tree",
        head: None,
        logs: &logs,
        limit: Duration::from_secs(15),
        environment: CommandEnvironment::default(),
        checks: ("checks", &commands),
        verify: ("verify", &[]),
    };
    let outcome = batch
        .run(&mut slot, &mut journal, &paths, &[], |_| {
            panic!("unexpected export")
        })
        .unwrap();
    assert!(matches!(outcome, CheckOutcome::Unknown(_)));
    assert!(journal.last("done", "checks", 1).is_none());
    assert_eq!(
        journal::latest_temp_leftovers(journal.events()).unwrap()["bytes"],
        3
    );
    assert!(!temp.path.exists());
    drop(slot);
    remove(&root);
}

#[test]
fn reaping_a_formatter_child_records_its_own_temp() {
    let root = temp_dir("test", "round-formatter").unwrap();
    let mut journal = Journal::create(&root, "formatter", &json!({})).unwrap();
    let checkout = root.join("checkout");
    let step = "format candidate for checks";
    let temp = RoundTemp::for_attempt(&checkout, &mut journal, step, 2).unwrap();
    let mut env = BTreeMap::new();
    temp.bind(&mut env);
    let mut child = Command::new(find_bash())
        .args(["-c", r#"printf x > "$TEMP/partial""#])
        .envs(env)
        .spawn()
        .unwrap();
    let pid = child.id();
    journal.append(json!({ "kind": "check started", "step": step, "attempt": 2, "pid": pid, "start": process_start(pid) })).unwrap();
    assert!(child.wait().unwrap().success());
    reap_unended(&mut journal).unwrap();
    assert!(!temp.path.exists());
    assert_eq!(
        journal.last("cleanup", step, 2).unwrap()["tempLeftovers"]["bytes"],
        1
    );
    assert!(journal
        .last("check ended", step, 2)
        .unwrap()
        .get("result")
        .is_none());
    remove(&root);
}
