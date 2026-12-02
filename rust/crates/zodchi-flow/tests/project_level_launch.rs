use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_flow_engine::journal::{read_project_level, with_project_level, Journal, ProjectLevel};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    harness::git(repo, &["add", ".gitignore", "code.txt"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn fixture() -> Scenario {
    Scenario::copy_from(
        Template::prepared("project-level-launch", seed),
        "Keep the writer's edits.\n",
    )
}

fn args(f: &Scenario) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "project-level-launch",
        "repo": f.repo(),
        "brief": f.brief(),
        "files": ["code.txt"],
        "mode": "agent",
        "continuations": 0,
        "checks": [],
        "verify": [],
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn policy(f: &Scenario, value: Value) {
    let dir = f.repo().join(".zodchi");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("verify.json"),
        json!({"projectLevel": value}).to_string(),
    )
    .unwrap();
}

fn waiting_writer(f: &Scenario) {
    f.answer(
        "write",
        json!({
            "status": "more", "flowWrites": {"code.txt": "first\n"},
            "summary": "More work", "criteria": [], "questions": [],
            "changedFiles": [], "checks": []
        }),
    );
}

fn run_path(f: &Scenario, id: &str) -> std::path::PathBuf {
    f.root()
        .join("zodchi")
        .join("flows")
        .join(id)
        .join("run.json")
}

#[test]
fn checkout_default_is_pinned_and_resume_uses_the_original_args() {
    let f = fixture();
    policy(&f, json!("prototype"));
    f.git(&["add", "--", ".zodchi/verify.json"]);
    f.git(&["commit", "-qm", "Set a different committed default"]);
    policy(&f, json!("working"));
    waiting_writer(&f);
    f.writer("write continue 1", "final\n");
    f.review(1, true);

    let given = args(&f);
    let waiting = f.start("code-package", given.clone()).expect_code(2).json();
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let path = run_path(&f, id);
    let before = fs::read(&path).unwrap();
    let run: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(run["inputs"]["projectLevel"], "working");
    assert!(run["inputs"]["args"].get("level").is_none());
    assert!(run["inputs"]["args"].get("projectLevel").is_none());
    assert_eq!(
        f.status(id).expect_code(0).json()["projectLevel"],
        "working"
    );
    assert_eq!(
        f.invoke(&["flow", "status", id, "--short", "--json"])
            .expect_code(0)
            .json()["run"]["projectLevel"],
        "working"
    );
    assert!(f
        .invoke(&["flow", "status", id, "--short"])
        .expect_code(0)
        .stdout
        .contains("project level: working"));

    // Reading the checkout again would now refuse; comparing different args would also fail.
    policy(&f, Value::Null);
    f.reply(id, "continue 1").expect_code(0);
    let file = f.root().join("args.json");
    assert_eq!(
        f.invoke(&[
            "flow",
            "code-package",
            "--resume",
            id,
            "--args",
            file.to_str().unwrap(),
        ])
        .expect_code(0)
        .json()["approved"],
        true
    );
    assert_eq!(fs::read(path).unwrap(), before);
    assert_eq!(
        f.status(id).expect_code(0).json()["projectLevel"],
        "working"
    );
}

#[test]
fn an_explicit_option_wins_without_reading_an_invalid_checkout_default() {
    let f = fixture();
    policy(&f, Value::Null);
    waiting_writer(&f);
    let given = args(&f);
    let file = f.root().join("args.json");
    fs::write(&file, given.to_string()).unwrap();
    let path = file.to_str().unwrap();

    let bad = f
        .invoke(&["flow", "code-package", "--args", path, "--level", "Working"])
        .expect_code(1);
    assert!(format!("{}{}", bad.stdout, bad.stderr)
        .contains("--level: expected prototype, working, production, or enterprise."));
    let refused = f.start("code-package", given).expect_code(2).json();
    assert_eq!(
        refused["refused"],
        ".zodchi/verify.json.projectLevel: expected prototype, working, production, or enterprise."
    );
    let flows = f.root().join("zodchi").join("flows");
    assert!(!flows.exists() || fs::read_dir(&flows).unwrap().next().is_none());
    assert!(!f.root().join("codex").join("fake-turns.jsonl").exists());

    let waiting = f
        .invoke(&[
            "flow",
            "code-package",
            "--level",
            "enterprise",
            "--args",
            path,
        ])
        .expect_code(2)
        .json();
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let run: Value = serde_json::from_slice(&fs::read(run_path(&f, id)).unwrap()).unwrap();
    assert_eq!(run["inputs"]["projectLevel"], "enterprise");
    let events = f.events(id);
    let bad = f
        .invoke(&["flow", "code-package", "--resume", id, "--level", "working"])
        .expect_code(1);
    assert!(format!("{}{}", bad.stdout, bad.stderr).contains("--level is only for a new run."));
    assert_eq!(f.events(id), events);
}

#[test]
fn a_journal_scope_can_be_rebound_from_a_parent_without_leaking() {
    let f = fixture();
    let home = f.root().join("zodchi");
    let run = json!({"workflow": "research", "inputs": {"argsSha256": "unchanged"}});
    let create = |id: &str| {
        let journal = Journal::create(&home, id, &run).unwrap();
        journal.read_value("run.json").unwrap()
    };
    let parent = with_project_level(Some(ProjectLevel::Working), || {
        let parent = create("parent");
        assert_eq!(create("sync-child")["inputs"]["projectLevel"], "working");
        with_project_level(None, || {
            assert!(create("legacy-child")["inputs"]
                .get("projectLevel")
                .is_none());
        });
        assert_eq!(create("next-child")["inputs"]["projectLevel"], "working");
        parent
    });

    assert_eq!(parent["inputs"]["argsSha256"], "unchanged");
    assert!(run["inputs"].get("projectLevel").is_none());
    let pin = read_project_level(&parent).unwrap();
    assert_eq!(pin, Some(ProjectLevel::Working));
    with_project_level(pin, || {
        assert_eq!(create("resumed-child")["inputs"]["projectLevel"], "working");
    });
    assert!(create("unrelated")["inputs"].get("projectLevel").is_none());
    assert_eq!(
        read_project_level(&json!({"inputs": {"projectLevel": null}}))
            .unwrap_err()
            .0,
        "run.json inputs.projectLevel: expected prototype, working, production, or enterprise."
    );
}
