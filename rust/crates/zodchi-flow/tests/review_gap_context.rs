use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_core::job::LIMIT_PROMPT;

#[path = "support/harness.rs"]
mod harness;
use harness::{git, Out, Scenario, Template};

const LIMIT: usize = LIMIT_PROMPT / 2;
const ATTACH: &str = "g1-1: attach context or verification\n";
const Z: &str = "evidence/z source.txt";
const A: &str = "evidence/a.txt";
const EXPLICIT: &str = "evidence/explicit.txt";
const ROOM: &str = "evidence/room.txt";
const KEEP: &str = "evidence/auto-keep.txt";
const DROP: &str = "evidence/auto-drop.txt";
const NON_TEXT: &str = "evidence/non-text.txt";

fn padded(bytes: usize) -> String {
    let line = "Fixture context padding.\n";
    let mut text = line.repeat(bytes.div_ceil(line.len()));
    text.truncate(bytes);
    text
}

fn build(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    fs::create_dir(repo.join("evidence")).unwrap();
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(repo.join(Z), "OWNER_Z_FROM_CANDIDATE\n").unwrap();
    fs::write(repo.join(A), "OWNER_A_FROM_CANDIDATE\n").unwrap();
    fs::write(repo.join(EXPLICIT), "EXPLICIT_FIXTURE\n").unwrap();
    fs::write(repo.join(ROOM), padded(LIMIT - 128)).unwrap();
    fs::write(repo.join(KEEP), "AUTO_KEEP_FIXTURE\n").unwrap();
    fs::write(repo.join(DROP), padded(1024)).unwrap();
    fs::write(repo.join(NON_TEXT), b"valid utf8 but\0not text\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "Fixture"]);
}

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("review-gap-context", build),
        "Change code.txt and leave the evidence files alone unless requested.",
    )
}

fn args(f: &Scenario) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "review-gap-context",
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

fn blocked(f: &Scenario, step: &str, what: &str) {
    f.answer(
        step,
        json!({
            "verdict": "blocked",
            "summary": "Review needs evidence",
            "findings": [],
            "notVerified": [],
            "gaps": [{"what": what, "why": "The source is missing.", "writerCloseable": false}]
        }),
    );
}

fn start_gap(f: &Scenario, args: Value) -> Value {
    f.writer("write", "candidate\n");
    blocked(f, "review 1", "First source");
    let result = f.start("code-package", args).expect_code(2).json();
    assert_eq!(result["status"], "waiting", "{result}");
    assert_eq!(result["stoppedAt"], "review gaps", "{result}");
    result
}

fn run_id(result: &Value) -> &str {
    result["runId"].as_str().unwrap()
}

fn reply(f: &Scenario, id: &str, answer: &str, paths: &[&str]) -> Out {
    let file = f.root().join("reply.txt");
    fs::write(&file, answer).unwrap();
    let mut argv = vec!["flow", "reply", id, "--file", file.to_str().unwrap()];
    for path in paths {
        argv.extend(["--context", *path]);
    }
    f.invoke(&argv)
}

fn refused(out: Out, expected: &str) {
    let out = out.expect_code(1);
    let diagnostic = format!("{}\n{}", out.stdout, out.stderr);
    assert!(diagnostic.contains(expected), "{diagnostic}");
}

fn review_prompt(f: &Scenario, step: &str) -> String {
    let turns = f.turns();
    let mut matching = turns.iter().filter(|turn| turn["step"] == step);
    let turn = matching
        .next()
        .unwrap_or_else(|| panic!("No turn for {step}"));
    assert!(matching.next().is_none(), "Repeated dispatch of {step}");
    turn["prompt"].as_str().unwrap().to_owned()
}

#[test]
fn context_needs_an_answer_file_and_the_right_wait() {
    let f = scenario();
    let mut input = args(&f);
    input["continuations"] = json!(0);
    f.answer(
        "write",
        json!({
            "status": "more", "flowWrites": {"code.txt": "unfinished\n"},
            "summary": "More work", "criteria": [], "questions": [],
            "changedFiles": [], "checks": []
        }),
    );
    let start = f.start("code-package", input).expect_code(2).json();
    let id = run_id(&start);
    assert_eq!(
        f.status(id).expect_code(0).json()["reason"],
        "writer continuation limit"
    );
    let before = f.events(id);
    refused(
        f.invoke(&["flow", "reply", id, "--context", Z]),
        "Reply needs --file <answer.txt> when using --context.",
    );
    refused(
        reply(&f, id, "continue 1\n", &[Z]),
        "Reply needs --context at a review-gap wait.",
    );
    assert_eq!(f.events(id), before);
}

#[test]
fn rejected_context_leaves_the_gap_wait_unchanged() {
    let f = scenario();
    let start = start_gap(&f, args(&f));
    let id = run_id(&start);
    let before = f.events(id);
    for (answer, paths, error) in [
        (
            "g1-1: review again\n",
            &[Z][..],
            "Reply needs at least one 'attach context or verification' decision when using --context.",
        ),
        (
            ATTACH,
            &[Z, "../brief.md"],
            "Reply needs --context path #2 to be an exact repository-relative Git path.",
        ),
        (
            ATTACH,
            &[Z, "evidence/untracked.txt"],
            "Reply needs --context path #2 to be a regular file in the checked candidate.",
        ),
        (
            ATTACH,
            &[Z, NON_TEXT],
            "Reply needs --context path #2 to be UTF-8 text without NUL.",
        ),
    ] {
        fs::write(f.repo().join("evidence/untracked.txt"), "local only\n").unwrap();
        refused(reply(&f, id, answer, paths), error);
        assert_eq!(f.events(id), before);
    }
}

#[test]
fn answer_and_context_have_independent_limits() {
    let f = scenario();
    let mut input = args(&f);
    input["reviewContext"] = json!([DROP]);
    let start = start_gap(&f, input);
    let id = run_id(&start);
    let before = f.events(id);
    let answer = format!("{ATTACH}{}", "x".repeat(8001 - ATTACH.chars().count()));
    refused(
        reply(&f, id, &answer, &[Z]),
        "Text input exceeds 8000 characters: actual 8001, over by 1.",
    );
    refused(
        reply(&f, id, ATTACH, &[ROOM]),
        &format!("Reply needs explicit and owner review context within {LIMIT} bytes."),
    );
    assert_eq!(f.events(id), before);
}

#[test]
fn owner_context_cannot_override_screening() {
    let f = scenario();
    let root = f.git(&["rev-parse", "--show-toplevel"]);
    fs::write(
        f.repo().join("evidence/private.txt"),
        format!("{root}\n{}\n", f.repo().display()),
    )
    .unwrap();
    f.git(&["add", "evidence/private.txt"]);
    f.git(&["commit", "-qm", "Add private fixture"]);
    let start = start_gap(&f, args(&f));
    let id = run_id(&start);
    let before = f.events(id);
    let out = reply(&f, id, ATTACH, &[Z, "evidence/private.txt"]);
    assert!(!out.stdout.contains(&root));
    assert!(!out.stderr.contains(&root));
    refused(
        out,
        "Reply needs --context path #2 that review screening does not withhold.",
    );
    assert_eq!(f.events(id), before);
}

#[test]
fn ordered_candidate_receipts_survive_a_cut_and_a_later_review() {
    let f = scenario();
    let mut input = args(&f);
    input["reviewContext"] = json!([EXPLICIT]);
    let start = start_gap(&f, input);
    let id = run_id(&start);
    assert!(start["question"]
        .as_str()
        .unwrap()
        .contains("--context <path>"));
    assert!(start["next"].as_str().unwrap().contains("--context <path>"));
    let status = f.status(id).expect_code(0).json();
    let form = &status["answerForm"];
    assert!(form["flags"].as_array().unwrap().iter().any(|flag| {
        flag.as_str().is_some_and(|text| {
            text.contains("--context <path>") && text.contains("attach context or verification")
        })
    }));
    assert_eq!(form["maxChars"], 8000);
    assert_eq!(form["maxBytes"], 32768);

    let z_blob = f.git(&["rev-parse", &format!("HEAD:{Z}")]);
    let a_blob = f.git(&["rev-parse", &format!("HEAD:{A}")]);
    f.git(&["update-index", "--assume-unchanged", Z]);
    fs::write(f.repo().join(Z), "LIVE_WORKTREE_ONLY\n").unwrap();
    reply(&f, id, ATTACH, &[Z, EXPLICIT, A, Z]).expect_code(0);
    let events = f.events(id);
    let event = events.last().unwrap();
    assert_eq!(event["kind"], "rerun");
    assert_eq!(event["step"], "review gaps 1");
    assert_eq!(
        event["ownerReviewContext"],
        json!([{"path": Z, "blob": z_blob}, {"path": A, "blob": a_blob}])
    );
    assert!(!event.to_string().contains("OWNER_Z_FROM_CANDIDATE"));
    assert!(!events.iter().any(|e| e["step"] == "review 2"));
    fs::remove_file(f.root().join("reply.txt")).unwrap();

    blocked(&f, "review 2", "Different source");
    f.resume_with_cut(id, "intent review 2").expect_code(75);
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 2"));
    let second = f.resume(id).expect_code(2).json();
    assert_eq!(second["stoppedAt"], "review gaps");
    f.reply(id, "g2-1: review again\n").expect_code(0);
    f.review(3, true);
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);

    assert!(!review_prompt(&f, "review 1").contains("OWNER_Z_FROM_CANDIDATE"));
    for step in ["review 2", "review 3"] {
        let prompt = review_prompt(&f, step);
        let z = prompt.find("owner-context-1.txt: evidence/z source.txt");
        let a = prompt.find("owner-context-2.txt: evidence/a.txt");
        assert!(z.unwrap() < a.unwrap());
        assert!(prompt.contains("OWNER_Z_FROM_CANDIDATE"));
        assert!(prompt.contains("OWNER_A_FROM_CANDIDATE"));
        assert!(prompt.contains("EXPLICIT_FIXTURE"));
        assert!(!prompt.contains("LIVE_WORKTREE_ONLY"));
    }
    let events = f.events(id);
    let intents: Vec<_> = events
        .iter()
        .filter(|e| e["kind"] == "intent" && e["step"] == "review 2")
        .collect();
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0]["gapReplySeq"], event["seq"]);
}

#[test]
fn owner_context_displaces_automatic_duplicates_and_reserves_space() {
    let f = scenario();
    let base = f.git(&["rev-parse", "HEAD"]);
    let start = start_gap(&f, args(&f));
    let id = run_id(&start);
    // Supply Part A's persisted input directly. This scenario tests packing at
    // review time, not which history or protected paths Part A discovers.
    let file = f.root().join("zodchi/flows").join(id).join("run.json");
    let mut run: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let selected: Vec<_> = [KEEP, Z, DROP]
        .into_iter()
        .map(
            |path| json!({"path": path, "bytes": fs::metadata(f.repo().join(path)).unwrap().len()}),
        )
        .collect();
    run["automaticReviewContext"] = json!({
        "targetTip": base, "limitBytes": LIMIT, "selected": selected,
        "omitted": [], "unsafePathCount": 0
    });
    fs::write(file, run.to_string()).unwrap();

    reply(&f, id, ATTACH, &[ROOM, Z]).expect_code(0);
    f.review(2, true);
    f.resume(id).expect_code(0);
    let prompt = review_prompt(&f, "review 2");
    assert!(prompt.contains("owner-context-1.txt: evidence/room.txt"));
    assert!(prompt.contains("owner-context-2.txt: evidence/z source.txt"));
    assert_eq!(prompt.matches(": evidence/z source.txt").count(), 1);
    assert!(prompt.contains("AUTO_KEEP_FIXTURE"));
    assert!(prompt.contains("Automatic review context not attached (size): evidence/auto-drop.txt"));
}

#[test]
fn later_explicit_growth_stops_before_dispatch() {
    let f = scenario();
    let mut input = args(&f);
    input["files"] = json!(["code.txt", EXPLICIT]);
    input["reviewContext"] = json!([EXPLICIT]);
    input["budget"] = json!({"calls": 3});
    let start = start_gap(&f, input);
    let id = run_id(&start);
    reply(&f, id, ATTACH, &[ROOM]).expect_code(0);
    f.review(2, false);
    f.resume(id).expect_code(2);

    // The initial writer and the first two reviews consume the three calls.
    // Read the next writer step from the budget wait instead of guessing its name.
    let events = f.events(id);
    let wait = events
        .iter()
        .rfind(|event| event["kind"] == "waiting" && event["reason"] == "budget")
        .expect("budget wait before writer repairs the finding");
    let step = wait["step"].as_str().unwrap();
    f.answer(
        step,
        json!({
            "status": "done",
            "flowWrites": {"code.txt": "corrected\n", "evidence/explicit.txt": padded(256)},
            "summary": "Corrected text and expanded explicit evidence",
            "criteria": [], "questions": [], "changedFiles": [], "checks": []
        }),
    );
    f.invoke(&["flow", "budget", id, "--add-calls", "3"])
        .expect_code(0);
    f.review(3, true);
    let stopped = f.resume(id).expect_code(2);
    let events = f.events(id);
    let diagnostic = format!("{}\n{}\n{events:?}", stopped.stdout, stopped.stderr);
    assert!(
        diagnostic.contains(&format!(
            "Explicit review context conflicts with the owner review context reservation ({LIMIT} bytes)."
        )),
        "{diagnostic}"
    );
    assert!(!events.iter().any(|event| {
        event["step"] == "review 3"
            && matches!(event["kind"].as_str(), Some("intent" | "submitted"))
    }));
    assert!(!f.turns().iter().any(|turn| turn["step"] == "review 3"));
}
