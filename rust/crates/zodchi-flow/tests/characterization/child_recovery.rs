use super::*;

#[cfg(windows)]
pub(super) fn windows_elevated() -> bool {
    // The same probe as the ops-script e2e scenarios: CI runners on Windows run elevated.
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
            "$p = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent()); $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)"])
        .output()
        .expect("cannot detect Windows elevation");
    match String::from_utf8_lossy(&out.stdout).trim() {
        "True" => true,
        "False" => false,
        other => panic!("cannot detect Windows elevation: {other}"),
    }
}

pub(super) fn assert_ops_host_refusal(w: &World) -> bool {
    #[cfg(target_os = "linux")]
    let reason = (unsafe { libc::getuid() == 0 || libc::geteuid() == 0 })
        .then_some("must not run as root or elevated");
    #[cfg(windows)]
    let reason = windows_elevated().then_some("must not run as root or elevated");
    #[cfg(all(unix, not(target_os = "linux")))]
    let reason = Some("cannot enforce the local dry-run privilege boundary");
    #[cfg(not(any(unix, windows)))]
    let reason = Some("Cannot verify the current privilege");

    let Some(reason) = reason else {
        return false;
    };
    let script = w.put("unsupported.sh", "#!/bin/sh\nexit 0\n");
    let tmp = w.dir.join("ops");
    fs::create_dir(&tmp).unwrap();
    let reply = w.start(
        "ops-script",
        &json!({"script":script,"tmp":tmp,"sudo":["sudo","bash","{script}"],"fixes":0}),
        None,
    );
    let result = &reply.code(2).result;
    assert_eq!(result["workflow"], "ops-script");
    assert_eq!(result["ready"], false);
    assert!(result["refused"].as_str().unwrap().contains(reason));
    assert!(w.runs("ops-script").is_empty());
    assert!(fs::read_dir(tmp).unwrap().next().is_none());
    true
}

pub(super) fn ops_args(w: &World, repair: bool) -> (Value, PathBuf) {
    let python = ["python3", "python"]
        .into_iter()
        .find(|python| {
            w.command(python)
                .args(["-c", "import sys; assert sys.version_info.major == 3"])
                .output()
                .is_ok_and(|out| out.status.success())
        })
        .expect("the ops-script fixture needs Python 3");
    let script = w.put(
        "repo/example.py",
        if repair {
            "if True print('bad syntax')\n"
        } else {
            "print('fixture')\n"
        },
    );
    w.git(&["add", "example.py"]);
    w.git(&["commit", "-qm", "Add the script"]);
    let tmp = w.dir.join("ops");
    fs::create_dir(&tmp).unwrap();
    let mut args = json!({"script":script, "tmp":tmp,
        "check":[python,"{copy}","--check"],"sudo":["sudo",python,"{script}","--apply"],"fixes":0});
    if repair {
        args["fixes"] = json!(1);
        args["repo"] = json!(w.repo);
    }
    // As in flow-ops-script.mjs, the Python-only fixture needs Bash and sha256sum for preflight.
    // It runs neither a shell script nor the proposed sudo command.
    let source = w.put("bash.rs", r#"fn main() {
        let exe = std::env::current_exe().unwrap();
        if exe.file_stem().unwrap() == "sha256sum" { println!("sha256sum (GNU coreutils) fixture"); }
        else { println!("GNU bash, version fixture"); }
    }"#);
    let bash = w.tool(&source, "bash");
    fs::copy(
        &bash,
        w.dir.join(format!("sha256sum{}", env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    (args, bash)
}

pub(super) fn ops_start(
    w: &World,
    args: &Value,
    bash: &Path,
    point: &str,
    trace: Option<&Path>,
) -> Reply {
    let input = w.write("ops.json", args);
    let path = env::join_paths(
        std::iter::once(w.dir.clone())
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let mut extra = vec![
        ("ZODCHI_BASH", bash.to_str().unwrap()),
        ("PATH", path.to_str().unwrap()),
        ("ZODCHI_FLOW_CUT", point),
    ];
    if let Some(trace) = trace {
        extra.push(("GIT_TRACE2_EVENT", trace.to_str().unwrap()));
    }
    w.flow_env(&["ops-script", "--args", input.to_str().unwrap()], &extra)
}

pub(super) fn asset_args(w: &World) -> Value {
    let args = package(w);
    let package = w.write("package.json", &args);
    let ledger = w.write("repo/ledger.json", &json!({"method":"timber","rounds":[]}));
    json!({"repo":w.repo,"ledger":ledger,"tmp":w.dir.join("asset"),"label":"shelf",
        "stage":1,"summary":"Check the shelf support","package":package})
}

pub(super) fn child_gate_attempts(trace: &Path) -> usize {
    // Trace Git outside of the child journal. Every start attempt with these valid,
    // unchanged args checks the repository's ignore rules, even if journal creation then fails.
    // The package's Git wrapper adds -c core.quotepath=false. The gateway's own ignore check omits it.
    jsonl(trace)
        .into_iter()
        .filter(|row| {
            row["event"] == "start"
                && row["argv"].as_array().is_some_and(|argv| {
                    argv.windows(6).any(|args| {
                        args == [
                            "-c",
                            "core.quotepath=false",
                            "check-ignore",
                            "-q",
                            "--",
                            ".agent-tmp/gateway/",
                        ]
                    })
                })
        })
        .count()
}

#[test]
pub(super) fn asset_child_context_cut_reenters_the_existing_child() {
    let w = World::new();
    let args = asset_args(&w);
    let input = w.write("asset.json", &args);
    let trace = w.dir.join("git-trace.jsonl");
    let extra = [
        ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ("ZODCHI_FLOW_CUT", "code-package context"),
    ];
    w.flow_env(&["asset-round", "--args", input.to_str().unwrap()], &extra)
        .code(CUT_EXIT);
    let parent = w.one_run("asset-round");
    let child = w.one_run("code-package");
    let parent_events = w.run(&parent).join("events.jsonl");
    let pin = jsonl(&parent_events)
        .into_iter()
        .find(|e| e["kind"] == "child intent" && e["workflow"] == "code-package")
        .unwrap();
    assert_eq!(pin["runId"], child);
    assert_eq!(pin["step"], "package");
    assert_eq!(pin["attempt"], 1);
    let starts = child_gate_attempts(&trace);
    assert_eq!(starts, 1);
    let dir = w.run(&child);
    assert!(!dir.join("initialized").exists());
    assert!(!dir.join("brief.md").exists());
    assert!(jsonl(&dir.join("events.jsonl")).is_empty());

    // A valid but different args record distinguishes control's argument gate
    // from the code-package resume function's own argument error.
    let child_run = dir.join("run.json");
    let original = fs::read(&child_run).unwrap();
    let mut different: Value = serde_json::from_slice(&original).unwrap();
    different["inputs"]["args"]["label"] = json!("different fixture");
    fs::write(&child_run, serde_json::to_vec(&different).unwrap()).unwrap();
    let mismatch = w.flow_env(&["asset-round", "--resume", &parent], &extra[..1]);
    assert_eq!(
        mismatch.code(1).err.trim(),
        format!("The args differ from those run {child} started with.")
    );
    fs::write(&child_run, &original).unwrap();

    // Resume finishes the existing child and leaves the round waiting for the owner.
    let resumed = w.flow_env(&["asset-round", "--resume", &parent], &extra[..1]);
    assert_eq!(resumed.code(2).result["status"], "waiting");
    assert!(resumed.result["stoppedAt"].is_null());
    assert_eq!(
        child_gate_attempts(&trace),
        starts,
        "resume must not reach another child start gate"
    );
    assert_eq!(
        w.runs("code-package").as_slice(),
        std::slice::from_ref(&child)
    );
    assert_eq!(fs::read(child_run).unwrap(), original);
    assert_eq!(
        fs::read(dir.join("brief.md")).unwrap(),
        fs::read(w.dir.join("brief.md")).unwrap()
    );
    assert_eq!(fs::read_to_string(dir.join("initialized")).unwrap(), "1\n");
    assert!(jsonl(&dir.join("events.jsonl"))
        .iter()
        .any(|event| event["kind"] == "finished"));
    let events = jsonl(&parent_events);
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0], pin);
    assert_eq!(events[1]["kind"], "done");
    assert_eq!(events[1]["step"], "package");
    assert_eq!(events[1]["result"]["runId"], child);
    assert_eq!(events[1]["result"]["ok"], true);
    assert_eq!(events[2]["kind"], "waiting");
    assert!(!w.run(&parent).join("result.json").exists());
    assert_eq!(w.steps(), ["write", "review 1"]);
}

#[test]
pub(super) fn ops_repair_context_cut_stays_unresolved_without_starting_again() {
    let w = World::new();
    if assert_ops_host_refusal(&w) {
        return;
    }
    let (args, bash) = ops_args(&w, true);
    let trace = w.dir.join("git-trace.jsonl");
    ops_start(&w, &args, &bash, "code-package context", Some(&trace)).code(CUT_EXIT);
    let parent = w.one_run("ops-script");
    let child = w.one_run("code-package");
    let parent_events = w.run(&parent).join("events.jsonl");
    let before = jsonl(&parent_events);
    let intent = before.last().unwrap();
    assert_eq!(intent["kind"], "ops-repair");
    assert_eq!(intent["attempt"], 0);
    let failed = &before[before.len() - 2];
    assert_eq!(failed["kind"], "ops-done");
    assert_eq!(failed["step"], "static 0");
    assert_eq!(failed["result"]["ok"], false);
    assert_eq!(intent["child"], child);
    assert_eq!(intent["args"]["label"], format!("ops-{parent}-0"));
    assert_eq!(
        Path::new(intent["args"]["brief"].as_str().unwrap())
            .file_name()
            .unwrap(),
        format!("repair-0-{child}.md").as_str()
    );
    let child_run = w.run(&child).join("run.json");
    let frozen = fs::read(&child_run).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&frozen).unwrap()["inputs"]["args"],
        intent["args"]
    );
    assert!(Path::new(intent["args"]["brief"].as_str().unwrap()).is_file());
    assert!(!w.run(&child).join("initialized").exists());
    assert!(jsonl(&w.run(&child).join("events.jsonl")).is_empty());
    let starts = child_gate_attempts(&trace);
    assert_eq!(starts, 1);
    let resumed = w.flow_env(
        &["ops-script", "--resume", &parent],
        &[("GIT_TRACE2_EVENT", trace.to_str().unwrap())],
    );
    assert_eq!(resumed.code(2).result["status"], "unresolved");
    assert_eq!(resumed.result["runId"], parent);
    assert_eq!(resumed.result["step"], format!("repair 0 ({child})"));
    assert_eq!(
        child_gate_attempts(&trace),
        starts,
        "the recorded repair intent prevents another start"
    );
    assert_eq!(
        w.runs("code-package").as_slice(),
        std::slice::from_ref(&child)
    );
    assert_eq!(fs::read(child_run).unwrap(), frozen);
    assert!(!w.run(&child).join("initialized").exists());
    assert!(!w.run(&child).join("brief.md").exists());
    assert!(jsonl(&w.run(&child).join("events.jsonl")).is_empty());
    assert_eq!(jsonl(&parent_events), before);
    assert!(!w.run(&parent).join("result.json").exists());
    assert!(w.steps().is_empty());
}

#[test]
pub(super) fn ops_cut_after_snapshot_effect_does_not_repeat_it() {
    let w = World::new();
    if assert_ops_host_refusal(&w) {
        return;
    }
    let (args, bash) = ops_args(&w, false);
    ops_start(&w, &args, &bash, "ops-effect snapshot 0", None).code(CUT_EXIT);
    let id = w.one_run("ops-script");
    let events = w.run(&id).join("events.jsonl");
    let before = fs::read(&events).unwrap();
    assert_eq!(jsonl(&events).last().unwrap()["kind"], "ops-start");
    let snapshots = || {
        fs::read_dir(w.dir.join("ops"))
            .unwrap()
            .map(|row| row.unwrap().file_name())
            .collect::<Vec<_>>()
    };
    let saved = snapshots();
    assert_eq!(saved.len(), 1);
    let resumed = w.flow(&["ops-script", "--resume", &id]);
    assert_eq!(resumed.code(2).result["status"], "unresolved");
    assert_eq!(resumed.result["step"], "snapshot 0");
    assert_eq!(snapshots(), saved);
    assert_eq!(fs::read(events).unwrap(), before);
}
