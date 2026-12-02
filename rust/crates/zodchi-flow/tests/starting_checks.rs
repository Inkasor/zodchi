use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "support/harness.rs"]
mod harness;

use harness::{Out, Scenario, Template};

const STEP: &str = "starting checks";
const FIRST: &str = "node check.cjs first";
const SECOND: &str = "node check.cjs second";
const FAST: &str = "node check.cjs fast";
const INTEGRATION: &str = "node check.cjs integration";
const DIAGNOSTIC: &str = "check.cjs:1:1: starting fixture deliberately failed";
const SCRIPT: &str = r#"
const fs = require('node:fs');
const path = require('node:path');
const check = process.argv[2];
const state = fs.readFileSync('code.txt', 'utf8').trim();
const log = path.join(process.env.ZODCHI_VERIFY_REPOSITORY, '..', 'starting-calls.txt');
fs.appendFileSync(log, `${check}:${state}\n`);
if (check === 'first' && state === 'red') {
    console.log('check.cjs:1:1: starting fixture deliberately failed');
    for (let i = 0; i < 8; i++) console.log('leading fixture detail');
    console.log('LATE_FIXTURE_DETAIL');
    process.exitCode = 17;
}
"#;

fn seed(repo: &Path, input: &str, managed: bool) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join(".gitattributes"), "code.txt text eol=lf\n").unwrap();
    fs::write(repo.join("code.txt"), input).unwrap();
    fs::write(repo.join("check.cjs"), SCRIPT).unwrap();
    let policy = if managed {
        json!({
            "levels": {
                "version": 1,
                "package": [FIRST, SECOND],
                "preReview": {
                    "always": [{"id": "fixture.fast", "cmd": FAST, "timeoutSec": 30}]
                },
                "integration": {
                    "areas": [],
                    "fallback": {
                        "cargo": [], "e2e": ["fixture"], "commands": [INTEGRATION]
                    }
                },
                "release": {"run": "ci"}
            }
        })
    } else {
        json!({"checks": [FIRST], "verify": [INTEGRATION]})
    };
    let settings = repo.join(".zodchi");
    fs::create_dir(&settings).unwrap();
    fs::write(settings.join("verify.json"), policy.to_string()).unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn seed_green(repo: &Path) {
    seed(repo, "base\n", true);
}

fn seed_red(repo: &Path) {
    seed(repo, "red\n", true);
}

fn seed_legacy(repo: &Path) {
    seed(repo, "red\n", false);
}

fn scenario(tag: &str, build: fn(&Path)) -> Scenario {
    let f = Scenario::copy_from(
        Template::prepared(tag, build),
        "Change code.txt to candidate. Do not edit the checker.\n",
    );
    f.writer("write", "candidate\n");
    f.review(1, true);
    f
}

fn args(f: &Scenario) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "starting-checks", "repo": f.repo(), "brief": f.brief(),
        "files": ["code.txt"], "protect": ["check.cjs"], "mode": "agent",
        "isolated": true, "rounds": 1, "fixes": 0, "continuations": 0,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn assert_calls(f: &Scenario, expected: &[&str]) {
    let log = fs::read_to_string(f.root().join("starting-calls.txt")).unwrap();
    let mut actual = 0;
    for (index, row) in log.lines().enumerate() {
        actual = index + 1;
        assert!(
            actual <= expected.len(),
            "operation: check start; row: {row}; actual: {actual}; budget: {}",
            expected.len()
        );
        assert_eq!(row, expected[index], "check start {actual}");
    }
    assert_eq!(actual, expected.len(), "check starts: {log}");
}

fn assert_no_turns(f: &Scenario) {
    let trace = f.root().join("codex").join("fake-turns.jsonl");
    assert!(!trace.try_exists().unwrap() || f.turns().is_empty());
}

fn gate_rows(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|row| row["step"] == STEP || row["checkStep"] == STEP)
        .collect()
}

fn start_cut_after_green(f: &Scenario) -> String {
    let file = f.root().join("args.json");
    fs::write(&file, args(f).to_string()).unwrap();
    let out: Out = f
        .cli()
        .args(["flow", "code-package", "--args", file.to_str().unwrap()])
        .env("ZODCHI_FLOW_CUT", "starting checks green")
        .output()
        .unwrap()
        .into();
    out.expect_code(75);
    let mut runs = fs::read_dir(f.root().join("zodchi").join("flows")).unwrap();
    let id = runs
        .next()
        .unwrap()
        .unwrap()
        .file_name()
        .into_string()
        .unwrap();
    assert!(runs.next().is_none());
    id
}

#[test]
fn green_records_only_the_pinned_verdict_and_replays_before_first_write() {
    let f = scenario("starting-green", seed_green);
    let tree = f.git(&["rev-parse", "HEAD^{tree}"]);
    let id = start_cut_after_green(&f);
    assert_no_turns(&f);
    assert_calls(&f, &["first:base", "second:base"]);

    let before = f.events(&id);
    let rows = gate_rows(&before);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["kind"], "starting checks passed");
    assert_eq!(rows[0]["tree"], tree);
    assert_eq!(rows[0]["commands"], json!([FIRST, SECOND]));
    assert!(!before.iter().any(|row| row["step"] == "write"));

    let finished = f.resume(&id).expect_code(0).json();
    assert_eq!(finished["approved"], true);
    assert_calls(
        &f,
        &[
            "first:base",
            "second:base",
            "first:candidate",
            "second:candidate",
            "fast:candidate",
            "integration:candidate",
        ],
    );
    let events = f.events(&id);
    assert_eq!(gate_rows(&events), rows);
    let turns = f.turns();
    let steps: Vec<_> = turns
        .iter()
        .map(|turn| turn["step"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["write", "review 1"]);
    assert!(!turns[0]["prompt"]
        .as_str()
        .unwrap()
        .contains("starting-check-failure.txt"));
}

#[test]
fn red_waits_without_a_round_and_proceed_delivers_the_saved_diagnostic() {
    let f = scenario("starting-red", seed_red);
    let tree = f.git(&["rev-parse", "HEAD^{tree}"]);
    let waiting = f.start("code-package", args(&f)).expect_code(2).json();
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], STEP);
    assert_eq!(waiting["rounds"], json!([]));
    let question = waiting["question"].as_str().unwrap();
    assert!(question.contains(&format!("Starting checks failed: {FIRST} (exit 17).")));
    assert!(question.contains(DIAGNOSTIC));
    assert!(!question.contains("LATE_FIXTURE_DETAIL"));
    assert_no_turns(&f);
    assert_calls(&f, &["first:red", "second:red"]);

    let before = f.events(id);
    let rows = gate_rows(&before);
    assert_eq!(rows.len(), 1);
    let red = rows[0];
    assert_eq!(red["kind"], "waiting");
    assert_eq!(red["reason"], "starting checks failed");
    assert_eq!(red["tree"], tree);
    assert_eq!(red["commands"], json!([FIRST, SECOND]));
    assert_eq!(red["question"], question);
    assert_eq!(red["failure"]["index"], 0);
    assert_eq!(red["failure"]["command"], FIRST);
    assert_eq!(red["failure"]["exitCode"], 17);
    assert_eq!(red["failure"]["protectedPaths"], json!(["check.cjs"]));

    let status = f.status(id).expect_code(0).json();
    let form = &status["answerForm"];
    assert_eq!(form["options"], json!(["proceed"]));
    assert!(form["maxBytes"].is_u64() && form["maxChars"].is_u64());
    assert!(form["closeCommand"].is_array());
    assert!(!form.to_string().contains("--allow-files"));
    for invalid in ["fix", "proceed 1", "proceed\ndirection: no", "proceed\0"] {
        f.reply(id, invalid).expect_code(1);
        assert_eq!(f.events(id), before);
    }
    let replay = f.resume(id).expect_code(2).json();
    assert_eq!(replay["question"], question);
    assert_eq!(f.events(id), before);
    assert_no_turns(&f);
    assert_calls(&f, &["first:red", "second:red"]);

    f.reply(id, "proceed\n").expect_code(0);
    assert_no_turns(&f);
    let answered = f.events(id);
    let rows = gate_rows(&answered);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["kind"], "rerun");
    assert_eq!(rows[1]["answerType"], "starting checks failed");
    assert_eq!(rows[1]["ownerAnswer"], "proceed");
    assert_eq!(rows[1]["questionSeq"], red["seq"]);
    assert_eq!(rows[1]["tree"], tree);
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);

    let turns = f.turns();
    assert_eq!(turns[0]["step"], "write");
    let prompt = turns[0]["prompt"].as_str().unwrap();
    assert_eq!(prompt.matches(DIAGNOSTIC).count(), 1);
    assert!(!prompt.contains("LATE_FIXTURE_DETAIL"));
    assert_calls(
        &f,
        &[
            "first:red",
            "second:red",
            "first:candidate",
            "second:candidate",
            "fast:candidate",
            "integration:candidate",
        ],
    );
    let events = f.events(id);
    f.resume(id).expect_code(0);
    assert_eq!(f.events(id), events);
    assert_eq!(f.turns(), turns);
}

#[test]
fn red_can_close_without_spending_a_writer_turn() {
    let f = scenario("starting-red", seed_red);
    let waiting = f.start("code-package", args(&f)).expect_code(2).json();
    assert_eq!(waiting["stoppedAt"], STEP);
    let id = waiting["runId"].as_str().unwrap();
    f.invoke(&[
        "flow",
        "close",
        id,
        "--reason",
        "Replace the starting commit",
    ])
    .expect_code(0);
    assert_eq!(f.status(id).expect_code(0).json()["status"], "closed");
    assert_calls(&f, &["first:red", "second:red"]);
    assert_no_turns(&f);
}

#[test]
fn legacy_checks_run_only_on_the_candidate() {
    let f = scenario("starting-legacy", seed_legacy);
    let result = f.start("code-package", args(&f)).expect_code(0).json();
    let id = result["runId"].as_str().unwrap();
    assert!(gate_rows(&f.events(id)).is_empty());
    assert_calls(&f, &["first:candidate", "integration:candidate"]);
}
