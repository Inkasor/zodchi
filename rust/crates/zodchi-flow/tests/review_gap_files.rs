use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_core::job::LIMIT_PROMPT;

#[path = "support/harness.rs"]
mod harness;
use harness::{git, Scenario, Template};

const LIMIT: usize = LIMIT_PROMPT / 2;
const Z: &str = "evidence/z source.txt";
const A: &str = "evidence/a.txt";
const THIRD: &str = "evidence/third.txt";
const MISSING: &str = "evidence/local.txt";
const NON_TEXT: &str = "evidence/non-text.txt";
const LARGE: &str = "evidence/large.txt";
const ROOM: &str = "evidence/room.txt";
const EXPLICIT: &str = "evidence/explicit.txt";
const PRIVATE: &str = "evidence/private.txt";

fn padded(bytes: usize) -> String {
    let line = "Fixture context padding.\n";
    let mut text = line.repeat(bytes.div_ceil(line.len()));
    text.truncate(bytes);
    text
}

fn build(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    let evidence = repo.join("evidence");
    fs::create_dir(&evidence).unwrap();
    fs::write(repo.join(".gitignore"), ".agent-tmp/\nevidence/local.txt\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(evidence.join("z source.txt"), "GAP_Z_FROM_CANDIDATE\n").unwrap();
    fs::write(evidence.join("a.txt"), "GAP_A_FROM_CANDIDATE\n").unwrap();
    fs::write(evidence.join("third.txt"), "GAP_THIRD_FROM_CANDIDATE\n").unwrap();
    fs::write(evidence.join("local.txt"), "UNTRACKED_FIXTURE\n").unwrap();
    fs::write(evidence.join("non-text.txt"), b"text but\0not admissible\n").unwrap();
    fs::write(evidence.join("large.txt"), padded(LIMIT + 1)).unwrap();
    fs::write(evidence.join("room.txt"), padded(LIMIT - 16)).unwrap();
    fs::write(evidence.join("explicit.txt"), "EXPLICIT_FIXTURE_MARKER\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "Fixture"]);
}

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("review-gap-files", build),
        "Change code.txt and leave the evidence files alone.",
    )
}

fn args(f: &Scenario) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "review-gap-files",
        "repo": f.repo(),
        "brief": f.brief(),
        "files": ["code.txt"],
        "mode": "agent",
        "checks": [],
        "verify": [],
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn gap(what: &str, paths: Option<&[&str]>) -> Value {
    let mut gap = json!({
        "what": what,
        "why": "The evidence is not in the review material.",
        "writerCloseable": false
    });
    if let Some(paths) = paths {
        gap["candidateFiles"] = json!(paths);
    }
    gap
}

fn blocked(f: &Scenario, step: &str, gaps: Vec<Value>) {
    f.answer(
        step,
        json!({
            "verdict": "blocked",
            "summary": "Review needs evidence",
            "findings": [],
            "notVerified": [],
            "gaps": gaps
        }),
    );
}

fn run_id(result: &Value) -> &str {
    result["runId"].as_str().unwrap()
}

fn gap_wait(result: &Value) {
    assert_eq!(result["status"], "waiting", "{result}");
    assert_eq!(result["stoppedAt"], "review gaps", "{result}");
    assert!(result["next"]
        .as_str()
        .unwrap()
        .contains("--context <path>"));
}

fn prompt(f: &Scenario, step: &str) -> String {
    let turns = f.turns();
    let mut matching = turns.iter().filter(|turn| turn["step"] == step);
    let turn = matching
        .next()
        .unwrap_or_else(|| panic!("No turn for {step}"));
    assert!(matching.next().is_none(), "Repeated dispatch of {step}");
    String::from(turn["prompt"].as_str().unwrap())
}

fn assert_no_decision(f: &Scenario, id: &str) {
    assert!(!f
        .events(id)
        .iter()
        .any(|row| row["kind"] == "automatic gap context"));
    let status = f.status(id).expect_code(0).json();
    assert!(status.get("reviewGapContext").is_none(), "{status}");
}

fn assert_fallback(f: &Scenario, result: &Value, message: &str) {
    gap_wait(result);
    assert!(
        result["question"].as_str().unwrap().contains(message),
        "{result}"
    );
    let id = run_id(result);
    let events = f.events(id);
    let mut decisions = events
        .iter()
        .filter(|row| row["kind"] == "automatic gap context" && row["outcome"] == "owner");
    let row = decisions.next().unwrap();
    assert!(decisions.next().is_none());
    assert_eq!(row["message"], message);
    assert!(row.get("receipts").is_none());
    let status = f.status(id).expect_code(0).json();
    assert_eq!(
        status["reviewGapContext"].as_array().unwrap().last(),
        Some(&json!(message))
    );
}

#[test]
fn gap_files_v1011_checked_batch_survives_decision_and_intent_cuts() {
    let f = scenario();
    f.writer("write", "candidate\n");
    blocked(&f, "review 1", vec![gap("First owner gap", None)]);
    let start = f.start("code-package", args(&f)).expect_code(2).json();
    gap_wait(&start);
    let id = run_id(&start);
    assert_no_decision(&f, id);

    let z_blob = f.git(&["rev-parse", &format!("HEAD:{Z}")]);
    let a_blob = f.git(&["rev-parse", &format!("HEAD:{A}")]);
    f.git(&["update-index", "--assume-unchanged", Z]);
    fs::write(
        f.repo().join("evidence").join("z source.txt"),
        "LIVE_WORKTREE_ONLY\n",
    )
    .unwrap();
    f.reply(id, "g1-1: review again\n").expect_code(0);
    blocked(
        &f,
        "review 2",
        vec![
            gap("Two source definitions", Some(&[Z, A])),
            gap("One shared definition", Some(&[Z])),
        ],
    );
    f.review(3, true);
    f.resume_with_cut(id, "automatic gap context review 2")
        .expect_code(75);

    let events = f.events(id);
    let row = events
        .iter()
        .find(|row| row["kind"] == "automatic gap context")
        .unwrap();
    assert_eq!(row["step"], "review 2");
    assert_eq!(row["outcome"], "attached");
    assert_eq!(row["nextReview"], 3);
    assert_eq!(
        row["receipts"],
        json!([{"path": Z, "blob": z_blob}, {"path": A, "blob": a_blob}])
    );
    assert_eq!(
        row["candidate"],
        events
            .iter()
            .find(|event| event["kind"] == "waiting" && event["reason"] == "review gaps")
            .unwrap()["candidate"]
    );
    assert!(!row.to_string().contains("GAP_Z_FROM_CANDIDATE"));
    assert!(!events.iter().any(|event| event["step"] == "review 3"));

    f.resume_with_cut(id, "intent review 3").expect_code(75);
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 3"));
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);

    let review = prompt(&f, "review 3");
    let z = review.find("gap-context-1.txt: evidence/z source.txt");
    let a = review.find("gap-context-2.txt: evidence/a.txt");
    assert!(z.unwrap() < a.unwrap(), "{review}");
    assert!(review.contains("GAP_Z_FROM_CANDIDATE"));
    assert!(review.contains("GAP_A_FROM_CANDIDATE"));
    assert!(!review.contains("LIVE_WORKTREE_ONLY"));
    assert!(!review.contains("owner-gap-reply.json"));

    let final_events = f.events(id);
    assert_eq!(
        final_events
            .iter()
            .filter(|event| event["kind"] == "automatic gap context")
            .count(),
        1
    );
    let mut intents = final_events
        .iter()
        .filter(|event| event["kind"] == "intent" && event["step"] == "review 3");
    let intent = intents.next().unwrap();
    assert!(intents.next().is_none());
    assert_eq!(intent["gapContextSeq"], row["seq"]);
    assert!(intent.get("gapReplySeq").is_none());
    assert!(!final_events
        .iter()
        .any(|event| event["kind"] == "waiting" && event["step"] == "review gaps 2"));

    let status = f.status(id).expect_code(0).json();
    assert_eq!(
        status["reviewGapContext"],
        json!([format!(
            "Automatic gap context attached after review 2: {}.",
            json!([Z, A])
        )])
    );
}

#[test]
fn gap_files_v1011_two_different_requests_then_owner() {
    let f = scenario();
    f.writer("write", "candidate\n");
    blocked(&f, "review 1", vec![gap("First source", Some(&[Z]))]);
    blocked(&f, "review 2", vec![gap("Second source", Some(&[A]))]);
    blocked(&f, "review 3", vec![gap("Third source", Some(&[THIRD]))]);
    let start = f.start("code-package", args(&f)).expect_code(2).json();
    let id = run_id(&start);
    assert_fallback(
        &f,
        &start,
        "Automatic gap context not attached after review 3: the automatic re-review limit is reached.",
    );

    let events = f.events(id);
    let plans: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "automatic gap context" && row["outcome"] == "attached")
        .collect();
    assert_eq!(plans.len(), 2);
    assert_eq!(plans[0]["round"], plans[1]["round"]);
    assert_eq!(plans[0]["candidate"], plans[1]["candidate"]);
    assert!(prompt(&f, "review 2").contains("GAP_Z_FROM_CANDIDATE"));
    let third = prompt(&f, "review 3");
    assert!(third.contains("GAP_Z_FROM_CANDIDATE"));
    assert!(third.contains("GAP_A_FROM_CANDIDATE"));
    assert!(!third.contains("GAP_THIRD_FROM_CANDIDATE"));
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 4"));

    f.reply(id, "g3-1: attach context or verification\n")
        .expect_code(0);
    f.review(4, true);
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);
    let fourth = prompt(&f, "review 4");
    assert!(fourth.contains("GAP_Z_FROM_CANDIDATE"));
    assert!(fourth.contains("GAP_A_FROM_CANDIDATE"));
    assert!(fourth.contains("owner-gap-reply.json"));
}

#[test]
fn gap_files_v1011_rejected_batches_attach_nothing() {
    for (path, reason) in [
        (
            MISSING,
            "requested path #2 is missing or not a regular file in the checked candidate.",
        ),
        (NON_TEXT, "requested path #2 is not UTF-8 text without NUL."),
        (
            LARGE,
            "requested path #2 exceeds the individual context size limit.",
        ),
        (ROOM, "requested path #2 exceeds the shared context budget."),
        (
            "../brief.md",
            "requested path #2 is not an exact repository-relative Git path.",
        ),
    ] {
        let f = scenario();
        let mut input = args(&f);
        input["reviewContext"] = json!([EXPLICIT]);
        f.writer("write", "candidate\n");
        blocked(&f, "review 1", vec![gap("Two sources", Some(&[Z, path]))]);
        let start = f.start("code-package", input).expect_code(2).json();
        assert_fallback(
            &f,
            &start,
            &format!("Automatic gap context not attached after review 1: {reason}"),
        );
        let id = run_id(&start);
        assert!(!f.turns().iter().any(|turn| turn["step"] == "review 2"));
        f.reply(id, "g1-1: review again\n").expect_code(0);
        f.review(2, true);
        assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);
        assert!(!prompt(&f, "review 2").contains("GAP_Z_FROM_CANDIDATE"));
    }
}

#[test]
fn gap_files_v1011_screened_file_stays_out_of_status_and_review() {
    let f = scenario();
    let root = f.git(&["rev-parse", "--show-toplevel"]);
    fs::write(
        f.repo().join("evidence").join("private.txt"),
        format!("{root}\n{}\n", f.repo().display()),
    )
    .unwrap();
    f.git(&["add", PRIVATE]);
    f.git(&["commit", "-qm", "Add private fixture"]);
    f.writer("write", "candidate\n");
    blocked(
        &f,
        "review 1",
        vec![gap("Two sources", Some(&[Z, PRIVATE]))],
    );
    let start = f.start("code-package", args(&f)).expect_code(2).json();
    assert_fallback(
        &f,
        &start,
        "Automatic gap context not attached after review 1: requested path #2 was withheld by review screening.",
    );
    let id = run_id(&start);
    let status = f.status(id).expect_code(0).json();
    assert!(!status["reviewGapContext"].to_string().contains(&root));
    f.reply(id, "g1-1: review again\n").expect_code(0);
    f.review(2, true);
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);
    let review = prompt(&f, "review 2");
    assert!(!review.contains(&root));
    assert!(!review.contains("GAP_Z_FROM_CANDIDATE"));
}

#[test]
fn gap_files_v1011_repeated_path_is_not_a_new_attachment() {
    let f = scenario();
    f.writer("write", "candidate\n");
    blocked(&f, "review 1", vec![gap("One source", Some(&[Z]))]);
    blocked(&f, "review 2", vec![gap("One source", Some(&[Z]))]);
    let start = f.start("code-package", args(&f)).expect_code(2).json();
    assert_fallback(
        &f,
        &start,
        "Automatic gap context not attached after review 2: requested path #1 is already attached.",
    );
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 3"));
}

#[test]
fn gap_files_v1011_file_and_verification_gaps_do_not_form_a_batch() {
    let f = scenario();
    f.writer("write", "candidate\n");
    let mut verification = gap("Proof the scenario ran on the checked tree", None);
    verification["candidateFiles"] = Value::Null;
    blocked(
        &f,
        "review 1",
        vec![gap("A source definition", Some(&[Z])), verification],
    );
    let start = f.start("code-package", args(&f)).expect_code(2).json();
    gap_wait(&start);
    assert_no_decision(&f, run_id(&start));
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 2"));
}

#[test]
fn gap_files_v1011_legacy_resume_keeps_the_old_contract() {
    let f = scenario();
    let mut input = args(&f);
    input["budget"] = json!({"calls": 1});
    f.writer("write", "candidate\n");
    let start = f.start("code-package", input).expect_code(2).json();
    let id = run_id(&start);
    assert!(f
        .events(id)
        .iter()
        .any(|row| row["kind"] == "waiting" && row["reason"] == "budget"));
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 1"));

    let manifest = f
        .root()
        .join("zodchi")
        .join("flows")
        .join(id)
        .join("run.json");
    let mut run: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(
        run.as_object_mut()
            .unwrap()
            .remove("reviewGapContextVersion"),
        Some(json!(1))
    );
    fs::write(manifest, run.to_string()).unwrap();

    blocked(&f, "review 1", vec![gap("Legacy evidence", None)]);
    f.invoke(&["flow", "budget", id, "--add-calls", "3"])
        .expect_code(0);
    let resumed = f.resume(id).expect_code(2).json();
    gap_wait(&resumed);
    assert_no_decision(&f, id);
    assert!(!prompt(&f, "review 1").contains("candidateFiles"));
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 2"));
}
