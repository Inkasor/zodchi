//! CLI argument and legacy compatibility boundaries for reviewer-authored repair.
use serde_json::{json, Value};
use std::{fs, path::Path};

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

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("review-repair-public", seed),
        "Fix the named file.\n",
    )
}

fn args(f: &Scenario) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "review-repair-public",
        "repo": f.repo(),
        "brief": f.brief(),
        "files": ["code.txt"],
        "mode": "agent",
        "isolated": true,
        "rounds": 1,
        "continuations": 0,
        "checks": ["git --version"],
        "verify": [],
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "hardWriter": {"candidates": [model("fake-expert")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn preview_refusal(f: &Scenario, args: &Value) -> Value {
    let file = f.root().join("review-repair-args.json");
    fs::write(&file, args.to_string()).unwrap();
    f.invoke(&[
        "flow",
        "code-package",
        "--args",
        file.to_str().unwrap(),
        "--dry-run",
    ])
    .expect_code(2)
    .json()
}

#[test]
fn true_passes_option_parsing_and_still_requires_a_label() {
    let f = scenario();
    let mut raw = args(&f);
    raw["reviewRepair"] = json!(true);
    raw.as_object_mut().unwrap().remove("label");

    let refused = preview_refusal(&f, &raw);
    assert!(
        refused["refused"]
            .as_str()
            .unwrap()
            .contains("code-package needs args.label"),
        "{refused}"
    );
}

#[test]
fn non_boolean_review_repair_values_keep_the_existing_diagnostic() {
    let f = scenario();
    let mut raw = args(&f);
    for value in [json!("true"), json!(1), json!({}), json!([])] {
        raw["reviewRepair"] = value;
        let refused = preview_refusal(&f, &raw);
        assert!(
            refused["refused"]
                .as_str()
                .unwrap()
                .contains("args.reviewRepair is true or false"),
            "{}: {refused}",
            raw["reviewRepair"]
        );
    }
}

fn assert_legacy_round_limit(review_repair: Option<bool>) {
    let f = scenario();
    let mut raw = args(&f);
    if let Some(enabled) = review_repair {
        raw["reviewRepair"] = json!(enabled);
    }
    f.writer("write", "first\n");
    f.review(1, false);

    let waiting = f.start("code-package", raw).expect_code(2).json();
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review round limit");
    let id = waiting["runId"].as_str().unwrap();

    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["reason"], "review round limit");
    assert_eq!(status["answerForm"]["options"], json!(["expert", "accept"]));

    let handoff = f
        .invoke(&["flow", "status", id, "--handoff", "--text"])
        .expect_code(0)
        .stdout;
    assert!(
        handoff.contains("model: <provider model effort>")
            && handoff.contains("direction: <one sentence>"),
        "{handoff}"
    );

    let turns = f.turns();
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert_eq!(turns[0]["step"], "write");
    assert_eq!(turns[1]["step"], "review 1");
    assert_eq!(
        fs::read_to_string(f.repo().join("code.txt")).unwrap(),
        "base\n"
    );
}

#[test]
fn omitted_review_repair_keeps_the_legacy_round_limit() {
    assert_legacy_round_limit(None);
}

#[test]
fn false_review_repair_keeps_the_legacy_round_limit() {
    assert_legacy_round_limit(Some(false));
}

#[test]
fn ordinary_package_applies_the_reviewers_edit_and_confirms_its_checked_tree() {
    let f = scenario();
    let mut raw = args(&f);
    raw["reviewRepair"] = json!(true);
    raw["models"]["repairConfirmer"] = json!({
        "candidates": [{"provider":"codex","model":"fake-confirmer","effort":"high"}]
    });
    raw["checks"] = json!(["git grep --no-index -e fixture- -- code.txt"]);
    raw["verify"] = json!(["git grep --no-index -e fixture-repaired -- code.txt"]);
    fs::write(f.root().join("codex").join("fake-enable-repair-steps"), []).unwrap();
    let provisional = f.root().join("fixture-provisional.txt");
    fs::write(&provisional, "fixture-written\n").unwrap();
    let before_blob = f.git(&["hash-object", "--no-filters", provisional.to_str().unwrap()]);
    let review = json!({
        "verdict":"changes_requested", "summary":"The candidate writes the provisional value.",
        "findings":[{"id":"F1","severity":"important","location":"code.txt:1",
          "problem":"The temporary value remains.","consequence":"The requested value is missing.",
          "fix":"Write the final value.","blocker":null}],
        "notVerified":[], "gaps":[],
        "repair":{"kind":"proposed",
          "patch":{"status":"done","summary":"Correct the single value.","unverified":[],"questions":[],
            "changes":[{"op":"modify","path":"code.txt","from":null,"baseBlob":before_blob.trim(),
              "content":"fixture-repaired\n","edits":null}]},
          "fileFindings":[{"path":"code.txt","mustFixIds":["F1"]}]}
    });
    f.writer("write", "fixture-written\n");
    for step in ["rr review 1.0", "rr review 1.1"] {
        f.answer(step, review.clone());
    }
    f.answer("rr confirm 1", json!({
        "verdict":"confirmed","summary":"Inspected the effective checked repair.",
        "dispositions":[{"id":"F1","state":"resolved","evidence":"code.txt contains the final value."}],
        "newMustFix":[],"unaccountedHunks":[],"siblingCases":[]
    }));
    let result = f.start("code-package", raw).expect_code(0).json();
    assert_eq!(result["approved"], true, "{result}");
    let commit = result["candidate"]["commit"].as_str().unwrap();
    let tree = f.git(&["rev-parse", &format!("{commit}^{{tree}}")]);
    assert_eq!(
        f.git(&["show", &format!("{commit}:code.txt")]).trim(),
        "fixture-repaired"
    );
    assert_eq!(
        fs::read_to_string(f.repo().join("code.txt")).unwrap(),
        "base\n"
    );
    let id = result["runId"].as_str().unwrap();
    let events = f.events(id);
    let exactly_one = |kind: &str, step: &str| {
        let rows: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == kind && e["step"] == step)
            .collect();
        assert_eq!(rows.len(), 1, "{kind} {step}: {rows:?}");
        rows[0]
    };
    let pin = exactly_one("rr confirm pin", "rr confirm 1");
    assert_eq!(pin["input"]["pick"]["model"], "fake-confirmer");
    let binding = &pin["input"]["binding"];
    assert_eq!(binding["checkedTree"], tree.trim());
    assert_eq!(binding["commit"], commit);
    let check = events
        .iter()
        .find(|e| e["seq"] == binding["check"]["seq"])
        .unwrap();
    assert_eq!(check["kind"], "done");
    assert!(check["step"].as_str().unwrap().starts_with("rr checks 1"));
    assert_eq!(check["result"]["tree"], tree.trim());
    assert_eq!(check["result"]["ok"], true);
    let result_row = exactly_one("done", "rr outcome 1");
    assert_eq!(result_row["result"]["assessment"], "confirmed");
    assert_eq!(result_row["result"]["ledger"]["F1"]["state"], "resolved");
    let turns = f.turns();
    assert_eq!(turns.len(), 3, "{turns:?}");
    assert_eq!(turns[0]["step"], "write");
    assert!(turns[1]["step"]
        .as_str()
        .unwrap()
        .starts_with("rr review 1."));
    assert_eq!(turns[2]["step"], "rr confirm 1");
    f.resume(id).expect_code(0);
    assert_eq!(
        f.turns().len(),
        3,
        "a completed replay submitted another provider turn"
    );
}
