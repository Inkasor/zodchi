use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "support/harness.rs"]
mod harness;
use harness::{git, Scenario, Template};

const GREEN: &str = "check:fixture.a-green";
const RED: &str = "check:fixture.b-red";
const MISSING: &str = "check:fixture.c-missing";
const CHECK_STEP: &str = "gap checks after review 1";

fn levels(gap: bool) -> Value {
    let phase = if gap { "gap" } else { "loop" };
    let mut checks = json!({
        "fixture.a-green": {
            "template": "fixture", "target": "green", "timeoutSec": 4, "uses": [phase]
        },
        "fixture.b-red": {
            "template": "fixture", "target": "red", "timeoutSec": 4, "uses": [phase]
        },
        "fixture.c-missing": {
            "template": "missing", "target": "fixture", "timeoutSec": 4, "uses": [phase]
        },
        "fixture.loop-only": {
            "template": "fixture", "target": "loop", "timeoutSec": 4, "uses": ["loop"]
        }
    });
    for index in 0..34 {
        checks.as_object_mut().unwrap().insert(
            format!("fixture.z-extra-{index:02}"),
            json!({
                "template": "fixture", "target": "extra", "timeoutSec": 4, "uses": [phase]
            }),
        );
    }
    json!({
        "version": 1,
        "package": ["printf 'package\\n'"],
        "integration": {
            "areas": [],
            "fallback": {"cargo": [], "e2e": ["fixture"], "commands": ["printf 'integration\\n'"]}
        },
        "release": {"run": "ci"},
        "namedChecks": {
            "templates": {
                "fixture": "node check.cjs {target}",
                "missing": "zodchi-gap-fixture-missing-command {target}"
            },
            "checks": checks
        }
    })
}

fn seed(repo: &Path, gap: Option<bool>) {
    git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join(".gitattributes"), "code.txt text eol=lf\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(repo.join("evidence.txt"), "FILE_EVIDENCE\n").unwrap();
    fs::write(
        repo.join("check.cjs"),
        "const target = process.argv[2];\n\
         const state = require('fs').readFileSync('code.txt', 'utf8').trim();\n\
         console.log('named gap observed ' + target + ' ' + state);\n\
         console.log(['password', 'fixture-withheld-value'].join('='));\n\
         for (let n = 0; n < 160; n++) console.log('GAP_CHECK_PADDING ' + 'x'.repeat(100));\n\
         console.log('GAP_END_BEYOND_LIMIT');\n\
         if (target === 'red' && state !== 'base') process.exitCode = 7;\n",
    )
    .unwrap();
    if let Some(gap) = gap {
        let dir = repo.join(".zodchi");
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join("verify.json"),
            json!({"levels": levels(gap)}).to_string(),
        )
        .unwrap();
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-qm", "Fixture"]);
}

fn managed(repo: &Path) {
    seed(repo, Some(true));
}

fn loop_only(repo: &Path) {
    seed(repo, Some(false));
}

fn legacy(repo: &Path) {
    seed(repo, None);
}

fn scenario(tag: &str, build: fn(&Path)) -> Scenario {
    Scenario::copy_from(
        Template::prepared(tag, build),
        "Change code.txt and leave the committed checks alone.",
    )
}

fn opted_in() -> Scenario {
    scenario("named-gap-managed", managed)
}

fn args(f: &Scenario) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "named-review-gap", "repo": f.repo(), "brief": f.brief(),
        "files": ["code.txt"], "mode": "agent", "isolated": true,
        "rounds": 1, "fixes": 0, "continuations": 0,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn gap(what: &str) -> Value {
    json!({"what": what, "why": "The result is not attached.", "writerCloseable": false})
}

fn blocked_with(f: &Scenario, number: u32, gaps: Vec<Value>) {
    f.answer(
        &format!("review {number}"),
        json!({
            "verdict": "blocked", "summary": "Review needs evidence",
            "findings": [], "notVerified": [], "gaps": gaps
        }),
    );
}

fn blocked(f: &Scenario, number: u32, requests: &[&str]) {
    blocked_with(f, number, requests.iter().map(|what| gap(what)).collect());
}

fn run_id(result: &Value) -> &str {
    result["runId"].as_str().unwrap()
}

fn assert_wait(result: &Value) {
    assert_eq!(result["status"], "waiting", "{result}");
    assert_eq!(result["stoppedAt"], "review gaps", "{result}");
    assert!(result["next"]
        .as_str()
        .unwrap()
        .contains("--context <path>"));
}

fn budget<'a>(
    rows: &'a [Value],
    operation: &str,
    limit: usize,
    mut matching: impl FnMut(&Value) -> bool,
) -> Vec<&'a Value> {
    let mut result = Vec::new();
    for row in rows {
        if matching(row) {
            result.push(row);
            assert!(
                result.len() <= limit,
                "{operation}: rows={}, actual={}, budget={limit}",
                rows.len(),
                result.len()
            );
        }
    }
    result
}

fn prompt(f: &Scenario, step: &str) -> String {
    let turns = f.turns();
    let found = budget(&turns, "model dispatch", 1, |row| row["step"] == step);
    String::from(found[0]["prompt"].as_str().unwrap())
}

fn check_starts(events: &[Value], limit: usize) -> Vec<&Value> {
    budget(events, "gap check start", limit, |row| {
        row["step"] == CHECK_STEP && row["kind"] == "check started"
    })
}

fn receipts(events: &[Value], limit: usize) -> Vec<&Value> {
    budget(events, "gap evidence receipt", limit, |row| {
        row["kind"] == "named gap receipt"
    })
}

fn assert_no_batch(events: &[Value]) {
    check_starts(events, 0);
    budget(events, "named gap reservation or receipt", 0, |row| {
        matches!(
            row["kind"].as_str(),
            Some("named gap plan" | "named gap receipt")
        )
    });
}

fn start_before_review(f: &Scenario, requests: &[&str]) -> Value {
    f.writer("write", "candidate\n");
    blocked(f, 1, requests);
    let mut input = args(f);
    input["budget"] = json!({"calls": 1});
    let result = f.start("code-package", input).expect_code(2).json();
    let id = run_id(&result);
    assert!(f
        .events(id)
        .iter()
        .any(|row| row["kind"] == "waiting" && row["reason"] == "budget"));
    f.invoke(&["flow", "budget", id, "--add-calls", "2"])
        .expect_code(0);
    result
}

#[test]
fn catalog_is_bounded_and_needs_no_git_starts() {
    let off = scenario("named-gap-loop-only", loop_only);
    off.writer("write", "candidate\n");
    off.review(1, true);
    let approved = off.start("code-package", args(&off)).expect_code(0).json();
    assert_no_batch(&off.events(run_id(&approved)));
    assert!(!prompt(&off, "review 1").contains("- check:"));
    let limit = off.git_starts();

    let on = opted_in();
    on.writer("write", "candidate\n");
    on.review(1, true);
    let approved = on.start("code-package", args(&on)).expect_code(0).json();
    assert_no_batch(&on.events(run_id(&approved)));
    let trace = fs::read_to_string(on.root().join("git-trace.jsonl")).unwrap();
    let mut actual = 0;
    for line in trace.lines() {
        let row: Value = serde_json::from_str(line).unwrap();
        if row.get("via").is_none() {
            actual += 1;
            assert!(
                actual <= limit,
                "Git process starts with catalog: rows=38, actual={actual}, budget={limit}"
            );
        }
    }

    let initial = prompt(&on, "review 1");
    let mut listed = Vec::new();
    for line in initial.lines().filter_map(|line| line.strip_prefix("- ")) {
        if line.starts_with("check:") {
            listed.push(line);
            assert!(
                listed.len() <= 32,
                "advertised gap ID: rows=37, actual={}, budget=32",
                listed.len()
            );
        }
    }
    let mut expected = vec![
        String::from(GREEN),
        String::from(RED),
        String::from(MISSING),
    ];
    expected.extend((0..29).map(|index| format!("check:fixture.z-extra-{index:02}")));
    assert_eq!(
        listed,
        expected.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert!(!initial.contains("node check.cjs"));
}

#[test]
fn named_gap_reuses_the_checked_tree_and_receipt_across_cuts() {
    let f = opted_in();
    let start = start_before_review(&f, &[GREEN]);
    let id = run_id(&start);
    f.review(2, true);

    f.resume_with_cut(id, "named gap checks settled review 1")
        .expect_code(75);
    let settled = f.events(id);
    assert_eq!(check_starts(&settled, 1).len(), 1);
    receipts(&settled, 0);

    f.resume_with_cut(id, "named gap receipt review 1")
        .expect_code(75);
    f.resume_with_cut(id, "intent review 2").expect_code(75);
    let approved = f.resume(id).expect_code(0).json();
    assert_eq!(approved["approved"], true);
    assert_eq!(approved["rounds"].as_array().unwrap().len(), 1);
    assert_eq!(f.turns().len(), 3);

    let events = f.events(id);
    let launched = check_starts(&events, 1);
    let plans = budget(&events, "gap batch reservation", 1, |row| {
        row["kind"] == "named gap plan"
    });
    let plan = plans[0];
    let commit = approved["candidate"]["commit"].as_str().unwrap();
    let tree = f.git(&["rev-parse", &format!("{commit}^{{tree}}")]);
    // A Git object path, not a file-system path: the committed policy of the fixture repository.
    let policy = zodchi_flow_engine::verify::CONFIG;
    assert_eq!(plan["binding"]["checkIds"], json!(["fixture.a-green"]));
    assert_eq!(plan["binding"]["tree"], tree);
    assert_eq!(plan["binding"]["candidate"], commit);
    assert_eq!(
        plan["binding"]["policyBlob"],
        f.git(&["rev-parse", &format!("HEAD:{policy}")])
    );
    assert_eq!(
        fs::read_to_string(f.repo().join("code.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(launched[0]["tree"], plan["binding"]["tree"]);
    assert!(plan["seq"].as_u64().unwrap() < launched[0]["seq"].as_u64().unwrap());

    let saved = receipts(&events, 1);
    let receipt = saved[0];
    assert_eq!(receipt["outcome"], "attached");
    assert_eq!(receipt["nextReview"], 2);
    assert_eq!(receipt["evidence"]["checks"][0]["exitCode"], 0);
    let intents = budget(&events, "gap re-review intent", 1, |row| {
        row["kind"] == "intent" && row["step"] == "review 2"
    });
    assert_eq!(intents[0]["gapCheckSeq"], receipt["seq"]);
    assert!(intents[0].get("gapContextSeq").is_none());
    assert!(intents[0].get("gapReplySeq").is_none());
    assert!(!events
        .iter()
        .any(|row| row["kind"] == "waiting" && row["reason"] == "review gaps"));

    let review = prompt(&f, "review 2");
    assert!(review.contains("gap-check-evidence.json"));
    assert!(review.contains("named gap observed green candidate"));
    assert!(!review.contains("- check:"));
    assert!(!review.contains("fixture-withheld-value"));
    assert!(!receipt.to_string().contains("fixture-withheld-value"));
    assert!(!review.contains("GAP_END_BEYOND_LIMIT"));
    assert!(!review.contains("owner-gap-reply.json"));
    assert_eq!(receipt["evidence"]["checks"][0]["truncated"], true);
    assert!(receipt["evidence"]["checks"][0]["output"]
        .as_str()
        .is_some_and(|output| output.len() <= 4096));

    f.resume(id).expect_code(0);
    assert_eq!(f.events(id), events);
    assert_eq!(f.turns().len(), 3);
}

fn assert_red(result: &Value) {
    assert_ne!(result["approved"], true, "{result}");
    assert_eq!(result["verdict"], "blocked");
    assert_eq!(result["rounds"][0]["verdict"], "blocked");
    assert_eq!(result["stoppedAt"], "named gap check failed");
    assert_eq!(
        result["next"],
        "Inspect the named gap check evidence. This tree cannot be approved."
    );
}

#[test]
fn named_gap_attaches_red_then_green_and_vetoes_reviewer_approval() {
    let f = opted_in();
    f.writer("write", "candidate\n");
    blocked(&f, 1, &[RED, GREEN]);
    f.review(2, true);
    let result = f.start("code-package", args(&f)).expect_code(2).json();
    assert_red(&result);
    assert_eq!(result["rounds"].as_array().unwrap().len(), 1);
    assert_eq!(f.turns().len(), 3);

    let events = f.events(run_id(&result));
    assert_eq!(check_starts(&events, 2).len(), 2);
    let saved = receipts(&events, 1);
    assert_eq!(saved[0]["outcome"], "attached");
    let checks = saved[0]["evidence"]["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0]["id"], "fixture.b-red");
    assert_eq!(checks[0]["status"], "failed");
    assert_eq!(checks[0]["exitCode"], 7);
    assert_eq!(checks[1]["id"], "fixture.a-green");
    assert_eq!(checks[1]["status"], "passed");
    assert_eq!(checks[1]["exitCode"], 0);
    let review = prompt(&f, "review 2");
    assert!(review.contains("named gap observed red candidate"));
    assert!(review.contains("named gap observed green candidate"));
}

#[test]
fn a_cut_after_the_first_red_keeps_the_veto_and_never_runs_the_second_check() {
    let f = opted_in();
    let start = start_before_review(&f, &[RED, GREEN]);
    let id = run_id(&start);

    f.resume_with_cut(id, "gap checks after review 1 project.levels.preReview #1")
        .expect_code(75);
    let waiting = f.resume(id).expect_code(2).json();
    assert_wait(&waiting);
    let events = f.events(id);
    assert_eq!(check_starts(&events, 1).len(), 1);
    let saved = receipts(&events, 1);
    assert_eq!(saved[0]["outcome"], "owner");
    assert_eq!(
        saved[0]["reason"],
        "The reserved named gap batch has no complete recorded result."
    );
    assert_eq!(saved[0]["evidence"]["checks"][0]["exitCode"], 7);

    f.reply(
        id,
        "g1-1: accept\nRed acknowledged.\ng1-2: accept\nNo more evidence.\n",
    )
    .expect_code(0);
    assert_red(&f.resume(id).expect_code(2).json());
    assert_eq!(check_starts(&f.events(id), 1).len(), 1);
    assert_eq!(f.turns().len(), 2);
}

#[test]
fn named_rereview_does_not_chain_file_automation() {
    let f = opted_in();
    f.writer("write", "candidate\n");
    blocked(&f, 1, &[GREEN]);
    let mut file = gap("A different source gap");
    file["candidateFiles"] = json!(["evidence.txt"]);
    blocked_with(&f, 2, vec![file]);
    let waiting = f.start("code-package", args(&f)).expect_code(2).json();
    assert_wait(&waiting);
    let id = run_id(&waiting);
    assert_eq!(waiting["openGaps"][0]["id"], "g2-1");
    let events = f.events(id);
    assert_eq!(check_starts(&events, 1).len(), 1);
    budget(&events, "automatic file gap decision", 0, |row| {
        row["kind"] == "automatic gap context"
    });
    assert_eq!(f.turns().len(), 3);

    f.reply(
        id,
        "g2-1: attach context or verification\nOwner evidence.\n",
    )
    .expect_code(0);
    f.review(3, true);
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);
    assert!(prompt(&f, "review 3").contains("owner-gap-reply.json"));
    assert_eq!(check_starts(&f.events(id), 1).len(), 1);
}

fn assert_owner_only(f: &Scenario, gaps: Vec<Value>) {
    f.writer("write", "candidate\n");
    blocked_with(f, 1, gaps);
    let result = f.start("code-package", args(f)).expect_code(2).json();
    assert_wait(&result);
    let events = f.events(run_id(&result));
    assert_no_batch(&events);
    budget(&events, "automatic file gap decision", 0, |row| {
        row["kind"] == "automatic gap context"
    });
    assert_eq!(f.turns().len(), 2);
}

#[test]
fn legacy_named_looking_gap_keeps_the_old_contract() {
    let f = scenario("named-gap-legacy", legacy);
    assert_owner_only(&f, vec![gap(GREEN)]);
    assert!(!prompt(&f, "review 1").contains("- check:"));
}

#[test]
fn unknown_named_gap_uses_the_owner_path() {
    assert_owner_only(&opted_in(), vec![gap("check:fixture.unknown")]);
}

#[test]
fn wrong_phase_named_gap_uses_the_owner_path() {
    assert_owner_only(&opted_in(), vec![gap("check:fixture.loop-only")]);
}

#[test]
fn named_gap_does_not_mine_prose_or_run_a_partial_batch() {
    assert_owner_only(
        &opted_in(),
        vec![gap(GREEN), gap("Please run check:fixture.b-red")],
    );
}

#[test]
fn a_gap_cannot_request_both_a_name_and_a_candidate_file() {
    let mut request = gap(GREEN);
    request["candidateFiles"] = json!(["evidence.txt"]);
    assert_owner_only(&opted_in(), vec![request]);
}

#[test]
fn named_gap_refuses_duplicate_ids() {
    assert_owner_only(&opted_in(), vec![gap(GREEN), gap(GREEN)]);
}

#[test]
fn named_gap_refuses_more_than_two_ids() {
    assert_owner_only(&opted_in(), vec![gap(GREEN), gap(RED), gap(MISSING)]);
}

#[test]
fn named_gap_needs_budget_for_the_followup_before_reserving() {
    let f = opted_in();
    f.writer("write", "candidate\n");
    blocked(&f, 1, &[GREEN]);
    let mut input = args(&f);
    input["budget"] = json!({"calls": 2});
    let result = f.start("code-package", input).expect_code(2).json();
    assert_wait(&result);
    assert_no_batch(&f.events(run_id(&result)));
    assert_eq!(f.turns().len(), 2);
}

#[test]
fn named_gap_command_not_found_uses_the_owner_path() {
    let f = opted_in();
    f.writer("write", "candidate\n");
    blocked(&f, 1, &[MISSING]);
    let result = f.start("code-package", args(&f)).expect_code(2).json();
    assert_wait(&result);
    let id = run_id(&result);
    let events = f.events(id);
    assert_eq!(check_starts(&events, 1).len(), 1);
    let saved = receipts(&events, 1);
    assert_eq!(saved[0]["outcome"], "owner");
    assert_eq!(
        saved[0]["reason"],
        "A named gap check could not start or finish with a known result."
    );
    assert_eq!(f.turns().len(), 2);

    assert_wait(&f.resume(id).expect_code(2).json());
    assert_eq!(f.events(id), events);
    assert_eq!(f.turns().len(), 2);
}

#[test]
fn named_gap_reservation_without_a_result_is_never_relaunched() {
    let f = opted_in();
    let start = start_before_review(&f, &[GREEN]);
    let id = run_id(&start);

    f.resume_with_cut(id, "named gap plan review 1")
        .expect_code(75);
    check_starts(&f.events(id), 0);
    let result = f.resume(id).expect_code(2).json();
    assert_wait(&result);
    let events = f.events(id);
    check_starts(&events, 0);
    let saved = receipts(&events, 1);
    assert_eq!(saved[0]["outcome"], "owner");
    assert_eq!(
        saved[0]["reason"],
        "The reserved named gap batch has no complete recorded result."
    );
    assert_eq!(f.turns().len(), 2);
}
