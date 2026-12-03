use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use zodchi_core::util::sha256_hex;

#[path = "support/harness.rs"]
mod harness;

use harness::{git, Out, Scenario, Template};

const WORD: &str = "fixture-orchid-glade";
const WORDS: &str = "  # fixture comment\n\n  Fixture-Orchid-Glade  \n";
const READ_ERROR: &str = "Cannot read the selected workflow private-words file.";
const CHANGED_ERROR: &str = "The selected workflow private-words file changed since admission.";

fn fixture(brief: &str) -> Scenario {
    let template = Template::prepared("repo-private-words", |repo| {
        git(repo, &["init", "-q", "-b", "main"]);
        fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(repo.join("code.txt"), "base\n").unwrap();
        fs::write(
            repo.join("REVIEW.md"),
            format!("Retain the public garden criterion.\n{WORD}\n"),
        )
        .unwrap();
        git(repo, &["add", ".gitignore", "code.txt", "REVIEW.md"]);
        git(repo, &["commit", "-qm", "Fixture"]);
    });
    Scenario::copy_from(template, brief)
}

fn slot(f: &Scenario) -> PathBuf {
    let common = f.repo().join(".git").canonicalize().unwrap();
    let path = common.to_str().unwrap();
    let key = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        sha256_hex(format!(r"\\{rest}"))
    } else {
        sha256_hex(path.strip_prefix(r"\\?\").unwrap_or(path))
    };
    f.root().join("zodchi").join("repo-private-words").join(key)
}

fn args(repo: &std::path::Path, f: &Scenario) -> Value {
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    json!({
        "label": "repo-private-words",
        "repo": repo,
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

fn refuse_before_run(out: &Out) -> Value {
    let value = out.json();
    assert!(value["runId"].is_null(), "{value}");
    assert!(value["refused"].is_string(), "{value}");
    assert!(!out.stdout.contains(WORD));
    assert!(!out.stderr.contains(WORD));
    value
}

fn start_with_override(f: &Scenario, path: &std::path::Path) -> Out {
    let file = f.root().join("args.json");
    fs::write(&file, args(f.repo(), f).to_string()).unwrap();
    f.cli()
        .args(["flow", "code-package", "--args"])
        .arg(file)
        .env("ZODCHI_DENYLIST", path)
        .output()
        .unwrap()
        .into()
}

fn waiting_writer(f: &Scenario) {
    f.answer(
        "write",
        json!({
            "status": "more",
            "flowWrites": {"code.txt": "retained\n"},
            "summary": "Edited",
            "criteria": [],
            "questions": [],
            "changedFiles": [],
            "checks": []
        }),
    );
}

#[test]
fn linked_worktree_uses_the_operator_slot() {
    let f = fixture("A FIXTURE-ORCHID-GLADE appears in the brief.\n");
    let slot = slot(&f);
    fs::create_dir_all(&slot).unwrap();
    fs::write(slot.join("private-words.txt"), WORDS).unwrap();
    let worktree = f.root().join("linked checkout");
    f.git(&[
        "worktree",
        "add",
        "-qb",
        "linked",
        worktree.to_str().unwrap(),
    ]);

    let decoy = worktree.join(".zodchi");
    fs::create_dir(&decoy).unwrap();
    fs::write(decoy.join("private-words.txt"), "fixture-meadow\n").unwrap();

    for repo in [f.repo(), worktree.as_path()] {
        let out = f.start("code-package", args(repo, &f));
        let refusal = refuse_before_run(&out);
        assert!(!out.stdout.to_lowercase().contains(WORD));
        assert!(!out.stderr.to_lowercase().contains(WORD));
        assert_ne!(refusal["refused"], READ_ERROR);
    }
    assert!(!f.root().join("codex").join("fake-turns.jsonl").exists());
}

#[test]
fn selected_slot_missing_or_invalid_does_not_fall_back() {
    let f = fixture("Keep the existing garden edits.\n");
    let slot = slot(&f);
    let list = slot.join("private-words.txt");
    fs::create_dir_all(&slot).unwrap();
    fs::write(
        f.root().join("zodchi").join("private-words.txt"),
        "fixture-meadow\n",
    )
    .unwrap();

    let assert_refused = || {
        let out = f.start("code-package", args(f.repo(), &f));
        assert_eq!(refuse_before_run(&out)["refused"], READ_ERROR);
        assert!(!out.stderr.contains(list.to_str().unwrap()));
    };
    assert_refused();
    fs::write(&list, [0xff]).unwrap();
    assert_refused();
    fs::remove_file(&list).unwrap();
    fs::create_dir(&list).unwrap();
    assert_refused();
    assert!(!f.root().join("codex").join("fake-turns.jsonl").exists());
}

#[test]
fn explicit_environment_wins_and_implicit_home_fallback_still_screens() {
    let f = fixture("A fixture-orchid-glade appears in the brief.\n");
    fs::write(f.root().join("zodchi").join("private-words.txt"), WORDS).unwrap();
    let slot = slot(&f);
    let list = slot.join("private-words.txt");
    fs::create_dir_all(&slot).unwrap();
    fs::write(&list, WORDS).unwrap();

    let override_file = f.root().join("override.txt");
    let out = start_with_override(&f, &override_file);
    assert_eq!(refuse_before_run(&out)["refused"], READ_ERROR);

    fs::remove_file(list).unwrap();
    fs::remove_dir(slot).unwrap();
    let out = f.start("code-package", args(f.repo(), &f));
    assert_ne!(refuse_before_run(&out)["refused"], READ_ERROR);
    assert!(!f.root().join("codex").join("fake-turns.jsonl").exists());

    fs::write(override_file.as_path(), "fixture-meadow\n").unwrap();
    fs::create_dir_all(slot_for_override(&f)).unwrap();
    waiting_writer(&f);
    let out = start_with_override(&f, &override_file).expect_code(2);
    assert_eq!(out.json()["status"], "waiting");
    assert_eq!(f.turns().len(), 1);
}

fn slot_for_override(f: &Scenario) -> PathBuf {
    slot(f)
}

#[test]
fn resume_requires_the_binding_and_screens_review_input() {
    let f = fixture("Keep the existing garden edits.\n");
    let slot = slot(&f);
    let list = slot.join("private-words.txt");
    fs::create_dir_all(&slot).unwrap();
    fs::write(&list, WORDS).unwrap();
    waiting_writer(&f);
    f.writer("write continue 1", "final\n");
    f.review(1, true);

    let run = f
        .start("code-package", args(f.repo(), &f))
        .expect_code(2)
        .json();
    assert_eq!(run["status"], "waiting");
    let id = run["runId"].as_str().unwrap();
    f.reply(id, "continue 1").expect_code(0);

    let events = f.events(id);
    let turns = f.turns();
    let assert_stopped = |message: &str| {
        let out = f.resume(id);
        assert_ne!(out.code, 0);
        assert!(
            out.stdout.contains(message) || out.stderr.contains(message),
            "stdout: {}\nstderr: {}",
            out.stdout,
            out.stderr
        );
        assert!(!out.stdout.contains(WORD));
        assert!(!out.stderr.contains(WORD));
        assert_eq!(f.events(id), events);
        assert_eq!(f.turns(), turns);
    };
    fs::remove_file(&list).unwrap();
    assert_stopped(READ_ERROR);
    fs::write(&list, "fixture-meadow\n").unwrap();
    assert_stopped(CHANGED_ERROR);
    fs::write(&list, WORDS).unwrap();

    let finished = f.resume(id).expect_code(0).json();
    assert_eq!(finished["approved"], true);
    let turns = f.turns();
    assert!(turns.iter().any(|turn| {
        turn["step"] == "review 1"
            && turn["prompt"]
                .as_str()
                .is_some_and(|prompt| prompt.contains("Retain the public garden criterion."))
    }));
    assert!(turns.iter().all(|turn| {
        !turn["prompt"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains(WORD)
    }));
}
