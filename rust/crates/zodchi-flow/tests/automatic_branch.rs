//! Exercise the ordinary package entry with disposable repositories and a
//! local preflight stub. The launcher and approval receipts are fixtures.

use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::Barrier,
    thread,
    time::Duration,
};
use zodchi_core::{process::process_start, util::Result};
use zodchi_flow_code_package::{integrate, resume, start_detached, Exit};
use zodchi_flow_engine::{
    checks,
    git::Git,
    journal::{new_run_id, Journal},
};

const TARGET: &str = "refs/heads/main";
const FIXTURE: &str = "ZODCHI_AUTOMATIC_BRANCH_FIXTURE";

fn json_file(path: &Path, value: Value) {
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}

fn preflight(home: &Path) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    json_file(
        &home.join("flow.json"),
        json!({
            "server": format!("http://{}", server.local_addr().unwrap()),
            "tokenFile": "fixture-token",
        }),
    );
    fs::write(home.join("fixture-token"), "fixture").unwrap();
    thread::spawn(move || {
        for stream in server.incoming() {
            let mut stream = stream.unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(&mut stream);
            reader.read_line(&mut request).unwrap();
            let body = match request.split_ascii_whitespace().nth(1) {
                Some("/v1/roles") => r#"[{"role":"flow-patch"},{"role":"code-review"}]"#,
                Some("/v1/account") => r#"{"connected":true,"user":"fixture"}"#,
                other => panic!("unexpected preflight request: {other:?}"),
            };
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        }
    });
}

fn launch(journal: &Journal, id: &str) -> Result<Exit> {
    let pid = std::process::id();
    journal.write_value(
        "worker.json",
        &json!({"pid": pid, "start": process_start(pid)}),
    )?;
    Ok(Exit {
        code: 0,
        result: json!({"runId": id, "status": "submitted"}),
    })
}

fn start(args: &Value) -> Value {
    let exit = start_detached(args, launch, |_, _, _| Ok(())).unwrap();
    assert_eq!(exit.code, 0, "{}", exit.result);
    exit.result
}

fn run_id(receipt: &Value) -> &str {
    receipt["runId"].as_str().unwrap()
}

fn run_pin(home: &Path, receipt: &Value) -> Value {
    Journal::open(home, run_id(receipt)).unwrap().1
}

fn approve(home: &Path, receipt: &Value, path: &str) {
    let id = run_id(receipt);
    let (mut journal, run) = Journal::open(home, id).unwrap();
    let root = Path::new(run["repo"].as_str().unwrap());
    let git = Git::new(root);
    let base = run["base"].as_str().unwrap();
    let original = fs::read(root.join(path)).unwrap();
    fs::write(root.join(path), format!("approved {id}\n")).unwrap();
    let tree = git
        .candidate_tree(base, &[path.into()], &[], &journal.file("tmp"))
        .unwrap();
    fs::write(root.join(path), original).unwrap();
    let commit = git
        .run(&[
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            &tree,
            "-p",
            base,
            "-m",
            "Fixture approval",
        ])
        .unwrap();
    let reference = format!("refs/zodchi/candidates/{id}/1");
    git.run(&["update-ref", &reference, commit.trim()]).unwrap();
    journal
        .write_value(
            "result.json",
            &json!({
                "runId": id, "approved": true, "verdict": "approved",
                "candidate": {"ref": reference, "commit": commit.trim(), "tree": tree, "round": 1}
            }),
        )
        .unwrap();
    journal
        .append(json!({"kind":"finished", "verdict": "approved"}))
        .unwrap();
}

fn queue_entries() -> Value {
    let exit = integrate(&["--queue-status".into(), TARGET.into()]).unwrap();
    assert_eq!(exit.code, 0, "{}", exit.result);
    exit.result["queue"]["entries"].clone()
}

#[test]
fn standalone_branch_admission_is_pinned_and_queues_approvals_once() {
    let Some(root) = std::env::var_os(FIXTURE).map(PathBuf::from) else {
        let root = checks::temp_dir("automatic-branch", "fixture").unwrap();
        for dir in ["repo", "home", "zodchi", "codex", "slot", "tmp"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "automatic_branch::standalone_branch_admission_is_pinned_and_queues_approvals_once",
                "--nocapture",
            ])
            .current_dir(root.join("repo"))
            .env(FIXTURE, &root)
            .env("HOME", root.join("home"))
            .env("USERPROFILE", root.join("home"))
            .env("ZODCHI_HOME", root.join("zodchi"))
            .env("CODEX_HOME", root.join("codex"))
            .env("ZODCHI_CHECK_SLOT_DIR", root.join("slot"))
            .env("TMPDIR", root.join("tmp"))
            .env("TMP", root.join("tmp"))
            .env("TEMP", root.join("tmp"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("ZODCHI_FLOW_CUT")
            .output();
        checks::remove(&root);
        let output = output.unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    };
    let home = root.join("zodchi");
    let repo = root.join("repo");
    let linked = root.join("linked");
    let other = root.join("other");
    let git = Git::new(&repo);
    git.run(&["init", "-q", "-b", "main"]).unwrap();
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::create_dir(repo.join(".zodchi")).unwrap();
    json_file(
        &repo.join(".zodchi/verify.json"),
        json!({
            "checks": ["echo package"], "verify": ["echo integration"],
            "full": {"run": "local", "commands": ["echo full"]}
        }),
    );
    for path in ["one.txt", "two.txt", "three.txt"] {
        fs::write(repo.join(path), "base\n").unwrap();
    }
    git.run(&["add", "."]).unwrap();
    git.run(&["commit", "-qm", "Fixture base"]).unwrap();
    let base = git.rev(TARGET).unwrap();
    git.run(&[
        "worktree",
        "add",
        "--force",
        linked.to_str().unwrap(),
        "main",
    ])
    .unwrap();
    git.run(&[
        "worktree",
        "add",
        "-b",
        "other",
        other.to_str().unwrap(),
        "main",
    ])
    .unwrap();
    preflight(&home);

    let brief = root.join("brief.md");
    fs::write(&brief, "Change the named file.\n").unwrap();
    let args = |repo: &Path, label: &str, file: &str, isolated: bool| {
        json!({
            "repo": repo, "label": label, "brief": brief, "files": [file], "isolated": isolated,
            "checks": ["echo caller check"], "verify": ["echo caller verify"],
        })
    };
    let a = args(&repo, "first", "one.txt", true);
    let b = args(&linked, "second", "two.txt", true);
    let barrier = Barrier::new(2);
    let (first, second) = thread::scope(|scope| {
        let a = scope.spawn(|| {
            barrier.wait();
            start(&a)
        });
        let b = scope.spawn(|| {
            barrier.wait();
            start(&b)
        });
        (a.join().unwrap(), b.join().unwrap())
    });
    let (solo, grouped, solo_path, group_path, group_args) =
        if first["branchAdmission"]["mode"] == "solo" {
            (&first, &second, "one.txt", "two.txt", &b)
        } else {
            (&second, &first, "two.txt", "one.txt", &a)
        };
    let solo_pin = run_pin(&home, solo);
    assert_eq!(solo_pin["branchAdmission"]["mode"], "solo");
    assert_eq!(
        solo_pin["verificationPlan"]["verify"],
        json!(["echo caller verify"])
    );
    assert_eq!(grouped["branchAdmission"]["mode"], "grouped");
    assert_eq!(
        grouped["branchAdmission"]["reason"],
        "another live package targets this branch"
    );
    let grouped_pin = run_pin(&home, grouped);
    assert_eq!(
        grouped_pin["verificationPlan"]["checks"],
        json!(["echo package"])
    );
    assert_eq!(grouped_pin["verificationPlan"]["verify"], json!([]));
    assert_eq!(grouped_pin["verificationPlan"]["fullLocal"], json!([]));
    let unrelated = start(&args(&other, "other-branch", "three.txt", true));
    assert_eq!(unrelated["branchAdmission"]["mode"], "solo");
    let (interrupted, _) = Journal::open(&home, run_id(&unrelated)).unwrap();
    interrupted
        .write_value("worker.json", &json!({"pid": 0}))
        .unwrap();
    let after_interrupt = start(&args(&other, "after-interrupt", "three.txt", true));
    assert_eq!(after_interrupt["branchAdmission"]["mode"], "solo");

    approve(&home, grouped, group_path);
    assert!(queue_entries().as_array().unwrap().is_empty());
    let queued = resume(run_id(grouped), Some(group_args), None).unwrap();
    assert_eq!(
        queued.result["branchIntegration"]["position"], 1,
        "{}",
        queued.result
    );
    assert_eq!(
        resume(run_id(grouped), None, None).unwrap().result["branchIntegration"],
        queued.result["branchIntegration"]
    );
    // Reconcile the cut between the queue append and the result receipt.
    let (journal, _) = Journal::open(&home, run_id(grouped)).unwrap();
    let mut result = journal.read_value("result.json").unwrap();
    result.as_object_mut().unwrap().remove("branchIntegration");
    journal.write_value("result.json", &result).unwrap();
    let recovered = resume(run_id(grouped), None, None).unwrap();
    assert_eq!(recovered.result["branchIntegration"]["alreadyQueued"], true);
    assert_eq!(queue_entries().as_array().unwrap().len(), 1);
    approve(&home, solo, solo_path);
    let queued = resume(run_id(solo), None, None).unwrap();
    assert_eq!(
        queued.result["branchIntegration"]["position"], 2,
        "{}",
        queued.result
    );
    assert_eq!(run_pin(&home, solo), solo_pin);

    for _ in 0..2 {
        let drained = integrate(&["--drain".into(), TARGET.into()]).unwrap();
        assert_eq!(drained.code, 0, "{}", drained.result);
        assert_eq!(drained.result["status"], "green");
    }
    let third_args = args(&repo, "third", "three.txt", false);
    let third = start(&third_args);
    assert_eq!(
        third["branchAdmission"]["reason"],
        "the branch has an unlanded integration queue"
    );
    assert_eq!(run_pin(&home, &third)["inputs"]["args"]["isolated"], true);
    approve(&home, &third, "three.txt");
    assert_eq!(
        resume(run_id(&third), Some(&third_args), None)
            .unwrap()
            .result["branchIntegration"]["position"],
        3
    );
    assert_eq!(queue_entries().as_array().unwrap().len(), 3);
    assert_eq!(git.rev(TARGET).unwrap(), base);

    let changed_ref = start(&args(&repo, "changed-ref", "one.txt", true));
    approve(&home, &changed_ref, "one.txt");
    let reference = format!("refs/zodchi/candidates/{}/1", run_id(&changed_ref));
    git.run(&["update-ref", &reference, &base]).unwrap();
    let blocked = resume(run_id(&changed_ref), None, None).unwrap();
    assert_eq!(blocked.result["branchIntegration"]["status"], "blocked");
    assert_eq!(queue_entries().as_array().unwrap().len(), 3);

    let wave_id = new_run_id();
    let mut wave = Journal::create(&home, &wave_id, &json!({"workflow":"wave"})).unwrap();
    let wave_brief = wave
        .write_text("wave-inputs/0/brief.md", "Change the named file.\n")
        .unwrap();
    wave.append(
        json!({"kind":"wave-launch-intent", "wave": wave_id, "label":"wave-node", "base":base}),
    )
    .unwrap();
    let mut wave_args = args(&repo, "wave-node", "three.txt", true);
    wave_args["brief"] = json!(wave_brief);
    wave_args["base"] = json!(base);
    let node = start(&wave_args);
    assert_eq!(node["branchAdmission"]["mode"], "wave");
    approve(&home, &node, "three.txt");
    assert!(resume(run_id(&node), None, None).unwrap().result["branchIntegration"].is_null());
    assert_eq!(queue_entries().as_array().unwrap().len(), 3);
}
