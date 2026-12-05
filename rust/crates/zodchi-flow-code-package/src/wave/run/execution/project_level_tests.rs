use super::{reconcile_at_home, Hooks};
use crate::wave::{journal as wave_journal, plan::tests::input_fixture};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
use zodchi_core::util::{sha256_hex, Result};
use zodchi_flow_engine::{
    boundary::Exit,
    git::Git,
    journal::{flows_dir, with_project_level, Journal, ProjectLevel},
};

const WAVE: &str = "wave-level";
const FIRST: &str = "wave-level-first";
const SECOND: &str = "wave-level-second";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn start_package(args: &Value) -> Result<Exit> {
    let id = match args["files"][0].as_str() {
        Some("first.txt") => FIRST,
        Some("second.txt") => SECOND,
        other => panic!("unexpected package file: {other:?}"),
    };
    let home = Path::new(args["repo"].as_str().unwrap()).join("home");
    let mut child = Journal::create(
        &home,
        id,
        &json!({"runId": id, "workflow": "code-package", "inputs": {"args": args}}),
    )?;
    let _lock = child.lock()?;
    child.append(json!({"kind": "waiting", "step": "write", "question": "Continue?"}))?;
    Ok(Exit {
        code: 0,
        result: json!({"runId": id, "status": "submitted"}),
    })
}

fn unexpected_resume(_: &str) -> Result<Exit> {
    panic!("an existing child should not be dispatched in this fixture")
}

fn unexpected_review(_: &Value) -> Result<Exit> {
    panic!("the wave should stop at a waiting child")
}

const HOOKS: Hooks = Hooks {
    start_package,
    resume_package: unexpected_resume,
    review: unexpected_review,
};

fn frozen(repo: &Path, base: &str) -> Value {
    let node = |id: &str, file: &str, after: &[&str]| {
        json!({
            "id": id,
            "argsPath": repo.join(format!("{id}-args.json")),
            "after": after,
            "files": [file],
            "args": {"repo": repo, "files": [file], "isolated": true},
        })
    };
    let package = |id: &str, file: &str| {
        let brief = "Fixture package brief.\n";
        json!({
            "id": id,
            "brief": brief,
            "briefSha256": sha256_hex(brief),
            "args": {"repo": repo, "files": [file], "isolated": true},
        })
    };
    json!({
        "baseCommit": base,
        "graph": {
            "label": WAVE, "repo": repo, "maxParallel": 1, "check": [], "derived": [],
            "layers": [["first"], ["second"]],
            "packages": [
                node("first", "first.txt", &[]),
                node("second", "second.txt", &["first"]),
            ],
        },
        "packages": [package("first", "first.txt"), package("second", "second.txt")],
    })
}

fn assert_pin(run: &Value, expected: Option<&str>) {
    if let Some(level) = expected {
        assert_eq!(run["inputs"]["projectLevel"], level);
    } else {
        assert!(run["inputs"].get("projectLevel").is_none());
    }
}

fn assert_child(home: &Path, id: &str, base: &str, expected: Option<&str>) -> Journal {
    let (journal, run) = Journal::open(home, id).unwrap();
    assert_pin(&run, expected);
    let args = &run["inputs"]["args"];
    assert_eq!(args["base"], base);
    assert!(args.get("level").is_none());
    assert!(args.get("projectLevel").is_none());
    journal
}

fn assert_links(home: &Path, expected: &[(&str, &str)]) {
    let (wave, _) = Journal::open(home, WAVE).unwrap();
    let events = wave.snapshot().unwrap();
    let links: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "wave-launch-run")
        .map(|event| {
            assert_eq!(event["attempt"], 1);
            (
                event["node"].as_str().unwrap(),
                event["runId"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(links.as_slice(), expected);
}

fn exercise(level: Option<ProjectLevel>, expected: Option<&str>) {
    let (repo, _, _) = input_fixture();
    let fixture = Fixture(repo);
    let repo = &fixture.0;
    let home = repo.join("home");
    let git = Git::new(repo);
    let base = git.rev("HEAD^{commit}").unwrap();
    let tree = git.rev("HEAD^{tree}").unwrap();
    let policy_dir = repo.join(".zodchi");
    fs::create_dir_all(&policy_dir).unwrap();
    let policy = policy_dir.join("verify.json");
    let initial = expected.map_or_else(|| json!({}), |level| json!({"projectLevel": level}));
    fs::write(&policy, initial.to_string()).unwrap();

    with_project_level(level, || {
        wave_journal::create(&home, WAVE, frozen(repo, &base)).unwrap();
    });
    let (_, parent) = Journal::open(&home, WAVE).unwrap();
    assert_pin(&parent, expected);

    // Initial reconciliation must take the saved value, not an enclosing scope.
    let first = with_project_level(Some(ProjectLevel::Enterprise), || {
        reconcile_at_home(&home, WAVE, HOOKS)
    })
    .unwrap();
    assert_eq!(first.code, 2);
    assert_links(&home, &[("first", FIRST)]);
    assert!(!flows_dir(&home).join(SECOND).exists());
    let mut child = assert_child(&home, FIRST, &base, expected);
    let first_run = child.file("run.json");
    let before = fs::read(&first_run).unwrap();

    fs::write(&policy, json!({"projectLevel": "production"}).to_string()).unwrap();

    // Settle a no-change integration using plain journal rows. The dependency
    // is satisfied on the actual base tree, without a worker or a ref update.
    {
        let _lock = child.lock().unwrap();
        child.load().unwrap();
        child
            .write_value("result.json", &json!({"verdict": "approved"}))
            .unwrap();
        child
            .append(json!({"kind": "finished", "verdict": "approved"}))
            .unwrap();
    }
    {
        let (mut wave, _) = Journal::open(&home, WAVE).unwrap();
        let _lock = wave.lock().unwrap();
        wave.load().unwrap();
        wave.append(json!({
            "kind": "wave-integrate-done", "wave": WAVE, "generation": 1,
            "node": "first", "attempt": 1, "runId": FIRST,
            "outcome": "green", "commit": base, "tree": tree,
            "receipt": {"ok": true, "tree": tree},
        }))
        .unwrap();
    }

    // Reopen the same wave on a fresh thread with no inherited launch scope.
    let resumed_home = home.clone();
    std::thread::spawn(move || {
        assert_eq!(
            reconcile_at_home(&resumed_home, WAVE, HOOKS).unwrap().code,
            2
        );
    })
    .join()
    .unwrap();

    assert_links(&home, &[("first", FIRST), ("second", SECOND)]);
    assert_child(&home, SECOND, &base, expected);
    assert_eq!(fs::read(first_run).unwrap(), before);
}

#[test]
fn both_launches_use_the_saved_level_after_the_default_changes() {
    exercise(Some(ProjectLevel::Working), Some("working"));
}

#[test]
fn both_launches_preserve_saved_absence() {
    exercise(None, None);
}

#[test]
fn malformed_parent_pin_stops_before_a_launch_intent() {
    let (repo, _, _) = input_fixture();
    let fixture = Fixture(repo);
    let home = fixture.0.join("home");
    let wave = wave_journal::create(&home, WAVE, json!({"projectLevel": null})).unwrap();
    let error = reconcile_at_home(&home, WAVE, HOOKS).err().unwrap();
    assert_eq!(
        error.0,
        "run.json inputs.projectLevel: expected prototype, working, production, or enterprise."
    );
    assert!(wave.snapshot().unwrap().is_empty());
}
