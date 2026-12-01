//! Tests-first packages carry their frozen source into ordinary and same-candidate reviews.
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

#[path = "../../zodchi-flow-code-package/src/code_package/automatic_context_selection.rs"]
mod automatic_context_selection;
use automatic_context_selection::select_automatic_context;

const FROZEN_PATH: &str = "crates/demo/tests/frozen.rs";
const UNIT_PATH: &str = "crates/demo/src/code_package/review_repair_request_tests.rs";
const REGISTRATION_PATH: &str = "crates/demo/src/code_package.rs";
const FROZEN: &str = "// frozen marker\n";
const UNIT: &str = "#[test]\nfn frozen_unit_requirement() {}\n";
const REGISTRATION_BEFORE: &str = "fn implementation() {}\n";
const REGISTRATION_LINE: &str = "#[cfg(test)] mod review_repair_request_tests;";
const REVERTED: &str = "// restored path marker\n";
const CUSTOM: &str = "// custom protected path marker\n";
const EXPLICIT: &str = "// explicit review context marker\n";
const ORDINARY: &str = "ordinary base note\n";

#[test]
fn automatic_context_selection_contract() {
    let cases = [
        ("nothing changed", vec![], vec![], 10, vec![], vec![]),
        (
            "explicit bytes reserve space and explicit duplicates are not reconsidered",
            vec![("tests/explicit.rs", 4)],
            vec![
                ("tests/large.rs", 4),
                ("tests/explicit.rs", 1),
                ("tests/small.rs", 2),
            ],
            7,
            vec!["tests/small.rs"],
            vec!["tests/large.rs"],
        ),
        (
            "smallest first, exact fit, ties by exact path",
            vec![],
            vec![
                ("tests/z.rs", 2),
                ("tests/a.rs", 2),
                ("tests/a.rs", 2),
                ("tests/large.rs", 9),
                ("tests/min.rs", 1),
            ],
            3,
            vec!["tests/min.rs", "tests/a.rs"],
            vec!["tests/z.rs", "tests/large.rs"],
        ),
        (
            "Git path identity is case-sensitive",
            vec![("tests/A.rs", 1)],
            vec![("tests/A.rs", 1), ("tests/a.rs", 1)],
            2,
            vec!["tests/a.rs"],
            vec![],
        ),
        (
            "zero-byte source fits in a full budget",
            vec![("manual.txt", 1)],
            vec![("tests/nonempty.rs", 1), ("tests/empty.rs", 0)],
            1,
            vec!["tests/empty.rs"],
            vec!["tests/nonempty.rs"],
        ),
        (
            "a huge size cannot wrap the remaining budget",
            vec![],
            vec![("tests/huge.rs", usize::MAX), ("tests/small.rs", 1)],
            2,
            vec!["tests/small.rs"],
            vec!["tests/huge.rs"],
        ),
    ];
    for (name, explicit, changed, limit, selected, omitted) in cases {
        assert_eq!(
            select_automatic_context(&explicit, &changed, limit),
            (selected, omitted),
            "{name}"
        );
    }
}

fn put(repo: &Path, name: &str, contents: impl AsRef<[u8]>) {
    let path = repo.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    for (path, contents) in [
        (".gitignore", ".agent-tmp/\n"),
        ("code.txt", "base\n"),
        ("docs/before.txt", "renamed base source\n"),
        (REGISTRATION_PATH, REGISTRATION_BEFORE),
        ("tests/explicit.rs", "// old explicit source\n"),
        ("tests/removed.rs", "// removed source\n"),
        ("tests/reverted.rs", REVERTED),
    ] {
        put(repo, path, contents);
    }
    harness::git(repo, &["add", "--all"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("frozen-review-context", seed),
        "Change only the named implementation file.\n",
    )
}

fn agent_args(f: &Scenario, base: &str) -> Value {
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    json!({"label":"frozen-context", "repo":f.repo(), "brief":f.brief(),
        "files":["code.txt"], "mode":"agent", "isolated":true, "base":base,
        "protect":["fixtures"], "reviewContext":["tests/explicit.rs"],
        "rounds":1, "continuations":0, "checks":["git --version"], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}})
}

fn preview(f: &Scenario, args: &Value) -> Value {
    let file = f.root().join("preview-args.json");
    fs::write(&file, args.to_string()).unwrap();
    f.invoke(&[
        "flow",
        "code-package",
        "--args",
        file.to_str().unwrap(),
        "--dry-run",
    ])
    .expect_code(0)
    .json()
}

fn blocked_review(f: &Scenario, n: u32) {
    f.answer(
        &format!("review {n}"),
        json!({"verdict":"blocked", "summary":"Need separate verification evidence",
            "findings":[], "notVerified":["Separate verification"], "gaps":[]}),
    );
}

fn run_record(f: &Scenario, id: &str) -> PathBuf {
    f.root().join("zodchi/flows").join(id).join("run.json")
}

fn review_prompt<'a>(turns: &'a [Value], step: &str) -> &'a str {
    turns.iter().find(|turn| turn["step"] == step).unwrap()["prompt"]
        .as_str()
        .unwrap()
}

#[test]
fn isolated_frozen_context_is_previewed_and_pinned_across_reviews() {
    let f = scenario();
    let common = f.git(&["rev-parse", "HEAD"]);
    let equal = preview(&f, &agent_args(&f, &common));
    let equal_plan = &equal["automaticReviewContext"];
    assert_eq!(equal_plan["targetTip"], common);
    assert_eq!(equal_plan["selected"], json!([]));
    assert_eq!(equal_plan["omitted"], json!([]));
    let limit = usize::try_from(equal_plan["limitBytes"].as_u64().unwrap()).unwrap();

    f.git(&["checkout", "-qb", "frozen-red"]);
    let registration = format!("{REGISTRATION_BEFORE}{REGISTRATION_LINE}\n");
    put(f.repo(), FROZEN_PATH, FROZEN);
    put(f.repo(), UNIT_PATH, UNIT);
    put(f.repo(), REGISTRATION_PATH, &registration);
    put(f.repo(), "code.txt", "base prerequisite version\n");
    put(f.repo(), "fixtures/custom.rs", CUSTOM);
    put(f.repo(), "tests/explicit.rs", EXPLICIT);
    put(f.repo(), "tests/reverted.rs", "// intermediate version\n");
    put(f.repo(), "tests/opaque.rs", b"not\0text\n");
    put(f.repo(), "tests/oversize.rs", vec![b'x'; limit + 1]);
    put(f.repo(), "unprotected.txt", ORDINARY);
    f.git(&["rm", "--", "tests/removed.rs"]);
    f.git(&["add", "--all"]);
    f.git(&["commit", "-qm", "Frozen test changes"]);
    put(f.repo(), "tests/reverted.rs", REVERTED);
    f.git(&["add", "--", "tests/reverted.rs"]);
    f.git(&["commit", "-qm", "Restore the shared version"]);
    let base = f.git(&["rev-parse", "HEAD"]);

    f.git(&["checkout", "-q", "main"]);
    put(f.repo(), "tests/target-only.rs", "// target-only source\n");
    f.git(&["add", "--", "tests/target-only.rs"]);
    f.git(&["commit", "-qm", "Target-only change"]);
    let target = f.git(&["rev-parse", "HEAD"]);

    let args = agent_args(&f, &base);
    let dry = preview(&f, &args);
    let plan = &dry["automaticReviewContext"];
    assert_eq!(dry["base"], base);
    assert_eq!(plan["targetTip"], target);
    assert_eq!(plan["unsafePathCount"], 0);
    assert_eq!(
        plan["selected"],
        json!([
            {"path": FROZEN_PATH, "bytes": FROZEN.len()},
            {"path": "unprotected.txt", "bytes": ORDINARY.len()},
            {"path": "tests/reverted.rs", "bytes": REVERTED.len()},
            {"path": "fixtures/custom.rs", "bytes": CUSTOM.len()},
            {"path": UNIT_PATH, "bytes": UNIT.len()},
            {"path": REGISTRATION_PATH, "bytes": registration.len()},
        ])
    );
    assert_eq!(
        plan["omitted"],
        json!([
            {"path": "tests/opaque.rs", "reason": "non-text"},
            {"path": "tests/oversize.rs", "reason": "size"},
            {"path": "tests/removed.rs", "reason": "deleted"},
        ])
    );

    f.writer("write", "implementation change\n");
    blocked_review(&f, 1);
    blocked_review(&f, 2);
    let waiting = f.start("code-package", args).expect_code(2).json();
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review gaps");
    let id = waiting["runId"].as_str().unwrap();
    let run: Value = serde_json::from_slice(&fs::read(run_record(&f, id)).unwrap()).unwrap();
    assert_eq!(&run["automaticReviewContext"], plan);

    // A fresh revision walk would now find no commits reachable only from base.
    f.git(&["merge", "-q", "--no-ff", "--no-edit", "frozen-red"]);
    f.reply(id, "g1-0: review again").expect_code(0).json();
    let waiting = f.resume(id).expect_code(2).json();
    assert_eq!(waiting["stoppedAt"], "review gaps");
    let turns = f.turns();
    for step in ["review 1", "review 2"] {
        let prompt = review_prompt(&turns, step);
        for text in [
            FROZEN.trim_end(),
            ORDINARY.trim_end(),
            REVERTED.trim_end(),
            CUSTOM.trim_end(),
            "fn frozen_unit_requirement() {}",
            REGISTRATION_BEFORE.trim_end(),
            REGISTRATION_LINE,
            "Automatic review context not attached (size): tests/oversize.rs",
            "Automatic review context not attached (non-text): tests/opaque.rs",
            "Automatic review context not attached (deleted): tests/removed.rs",
        ] {
            assert!(prompt.contains(text), "{step} is missing {text:?}");
        }
        for (index, item) in plan["selected"].as_array().unwrap().iter().enumerate() {
            let path = item["path"].as_str().unwrap();
            let mapping = format!("frozen-context-{}.txt: {path}", index + 1);
            assert!(prompt.contains(&mapping), "{step} is missing {mapping:?}");
        }
        assert_eq!(prompt.matches(EXPLICIT.trim_end()).count(), 1, "{step}");
    }
}

#[test]
fn widened_preview_reports_rename_and_screening_outcomes() {
    let f = scenario();
    let target = f.git(&["rev-parse", "HEAD"]);
    f.git(&["checkout", "-qb", "frozen-red"]);
    f.git(&["mv", "--", "docs/before.txt", "docs/after.txt"]);
    put(f.repo(), "docs/invalid.txt", b"\xff\n");
    put(f.repo(), ".env", "FIXTURE_ONLY=sample\n");
    f.git(&["add", "--all"]);
    // A Git link exercises a non-regular entry without requiring filesystem symlinks.
    let link = format!("160000,{target},docs/link.txt");
    f.git(&["update-index", "--add", "--cacheinfo", &link]);
    f.git(&["commit", "-qm", "Rename source and add screened entries"]);
    let base = f.git(&["rev-parse", "HEAD"]);
    f.git(&["checkout", "-q", "main"]);

    let dry = preview(&f, &agent_args(&f, &base));
    let plan = &dry["automaticReviewContext"];
    assert_eq!(plan["targetTip"], target);
    assert_eq!(
        plan["selected"],
        json!([{"path": "docs/after.txt", "bytes": "renamed base source\n".len()}])
    );
    assert_eq!(
        plan["omitted"],
        json!([
            {"path": "docs/before.txt", "reason": "deleted"},
            {"path": "docs/invalid.txt", "reason": "non-text"},
            {"path": "docs/link.txt", "reason": "not-regular"},
        ])
    );
    assert_eq!(plan["unsafePathCount"], 1);
    assert!(!plan.to_string().contains(".env"));
}

#[test]
fn same_candidate_review_keeps_a_legacy_narrow_pin() {
    let f = scenario();
    f.git(&["checkout", "-qb", "frozen-red"]);
    put(f.repo(), FROZEN_PATH, FROZEN);
    put(f.repo(), UNIT_PATH, UNIT);
    f.git(&["add", "--all"]);
    f.git(&["commit", "-qm", "Freeze both kinds of test"]);
    let base = f.git(&["rev-parse", "HEAD"]);
    f.git(&["checkout", "-q", "main"]);

    f.writer("write", "implementation change\n");
    blocked_review(&f, 1);
    blocked_review(&f, 2);
    let waiting = f
        .start("code-package", agent_args(&f, &base))
        .expect_code(2)
        .json();
    assert_eq!(waiting["stoppedAt"], "review gaps");
    let id = waiting["runId"].as_str().unwrap();
    let record = run_record(&f, id);
    let mut run: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();

    // Emulate the v1 record Part A would have written for this base. The target
    // stays put, so rediscovery under B1 would incorrectly add the unit source.
    assert_eq!(run["automaticReviewContextVersion"], 1);
    run["automaticReviewContext"]["selected"] =
        json!([{"path": FROZEN_PATH, "bytes": FROZEN.len()}]);
    fs::write(&record, run.to_string()).unwrap();

    f.reply(id, "g1-0: review again").expect_code(0).json();
    let waiting = f.resume(id).expect_code(2).json();
    assert_eq!(waiting["stoppedAt"], "review gaps");
    let turns = f.turns();
    assert!(review_prompt(&turns, "review 1").contains(UNIT_PATH));
    let replayed = review_prompt(&turns, "review 2");
    assert!(replayed.contains(FROZEN_PATH));
    assert!(replayed.contains(FROZEN.trim_end()));
    assert!(!replayed.contains(UNIT_PATH));
    assert!(!replayed.contains("fn frozen_unit_requirement() {}"));
    let saved: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
    assert_eq!(
        saved["automaticReviewContext"],
        run["automaticReviewContext"]
    );
}
