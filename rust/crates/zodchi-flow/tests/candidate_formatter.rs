use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

const FORMAT: &str = "IFS= read -r state < code.txt; \
    if [ \"$state\" = 'raw green' ]; then printf 'green\\n' > code.txt; fi";
const CHECK: &str = "IFS= read -r state < code.txt; \
    if [ \"$state\" = green ] || [ \"$state\" = base ]; then exit 0; fi; exit 7";
const DRAFT: &str = "draft checks after write continue 1 attempt 1";

fn seed(repo: &Path, command: Option<&str>) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\nignored.txt\n").unwrap();
    fs::write(repo.join(".gitattributes"), "code.txt text eol=lf\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(repo.join("other.txt"), "base\n").unwrap();
    fs::create_dir(repo.join(".zodchi")).unwrap();
    let mut policy = json!({
        "writerBlockedTools": ["cargo", "rustc"],
        "levels": {
            "version": 1,
            "package": [CHECK],
            "integration": {
                "areas": [],
                "fallback": {"cargo": ["fixture"], "e2e": [], "commands": ["exit 0"]}
            },
            "release": {"run": "ci"}
        }
    });
    if let Some(cmd) = command {
        policy["candidateFormatter"] = json!({
            "cmd": cmd,
            "timeoutSec": if cmd == "exec sleep 4" { 1 } else { 30 }
        });
    }
    fs::write(repo.join(".zodchi").join("verify.json"), policy.to_string()).unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn seed_active(repo: &Path) {
    seed(repo, Some(FORMAT));
}

fn seed_inactive(repo: &Path) {
    seed(repo, None);
}

fn seed_forbidden(repo: &Path) {
    seed(
        repo,
        Some(
            "printf 'green\\n' > code.txt; printf 'x\\n' > other.txt; printf 'x\\n' > ignored.txt",
        ),
    );
}

fn seed_timeout(repo: &Path) {
    seed(repo, Some("exec sleep 4"));
}

fn seed_nonzero(repo: &Path) {
    seed(repo, Some("printf 'green\\n' > code.txt; exit 23"));
}

fn scenario(tag: &str, build: fn(&Path)) -> Scenario {
    let f = Scenario::copy_from(Template::prepared(tag, build), "Change code.txt.\n");
    f.review(1, true);
    f
}

fn args(f: &Scenario, continuations: u32, fixes: u32) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "candidate-formatter", "repo": f.repo(), "brief": f.brief(),
        "files": ["code.txt"], "mode": "agent", "isolated": true,
        "rounds": 1, "fixes": fixes, "continuations": continuations,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn more(f: &Scenario, step: &str, text: &str) {
    f.answer(
        step,
        json!({
            "status": "more", "summary": "There is still work to do.",
            "flowWrites": {"code.txt": text},
            "criteria": [], "questions": [], "changedFiles": [], "checks": []
        }),
    );
}

fn rows<'a>(events: &'a [Value], kind: &str, step: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|row| row["kind"] == kind && row["step"] == step)
        .collect()
}

fn one<'a>(events: &'a [Value], kind: &str, step: &str) -> &'a Value {
    let found = rows(events, kind, step);
    assert_eq!(found.len(), 1, "{kind} at {step}: {found:?}");
    found[0]
}

fn seq(row: &Value) -> u64 {
    row["seq"].as_u64().unwrap()
}

fn formatter_starts(events: &[Value]) -> usize {
    events
        .iter()
        .filter(|row| {
            row["kind"] == "check started"
                && row["step"]
                    .as_str()
                    .is_some_and(|step| step.starts_with("format candidate for "))
        })
        .count()
}

fn run_file(f: &Scenario, id: &str) -> std::path::PathBuf {
    f.root()
        .join("zodchi")
        .join("flows")
        .join(id)
        .join("run.json")
}

#[test]
fn format_cut_reuses_the_receipt_and_checks_and_publishes_only_the_output_tree() {
    let f = scenario("candidate-formatter-active", seed_active);
    f.writer("write", "red\n");
    f.writer("fix 1.1", "raw green\n");

    let waiting = f
        .start("code-package", args(&f, 0, 0))
        .expect_code(2)
        .json();
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let events = f.events(id);
    let noop = one(&events, "candidate formatted", "checks 1");
    assert_eq!(noop["inputTree"], noop["outputTree"]);
    let first_slot = one(&events, "check slot acquired", "checks 1");
    let first_format = one(&events, "check started", "format candidate for checks 1");
    let first_check = one(&events, "check started", "checks 1");
    assert!(seq(first_slot) < seq(first_format) && seq(first_format) < seq(first_check));
    assert!(!events.iter().any(|row| {
        row["kind"] == "check slot acquired"
            && seq(first_format) < seq(row)
            && seq(row) < seq(first_check)
    }));

    f.reply(id, "fix 1").expect_code(0);
    f.resume_with_cut(id, "candidate formatted checks 1.1")
        .expect_code(75);
    let cut = f.events(id);
    let formatted = one(&cut, "candidate formatted", "checks 1.1").clone();
    assert_ne!(formatted["inputTree"], formatted["outputTree"]);
    assert_eq!(formatter_starts(&cut), 2);
    let ended = one(&cut, "check ended", "format candidate for checks 1.1");
    assert_eq!(ended["result"]["source"], "project.formatter");
    assert_eq!(ended["result"]["command"], FORMAT);
    assert_eq!(ended["result"]["exitCode"], 0);
    assert!(seq(ended) < seq(&formatted));
    for kind in ["integration plan", "intent", "check started", "done"] {
        assert!(rows(&cut, kind, "checks 1.1").is_empty(), "{kind}");
    }

    let result = f.resume(id).expect_code(0).json();
    let events = f.events(id);
    assert_eq!(formatter_starts(&events), 2);
    assert_eq!(
        one(&events, "candidate formatted", "checks 1.1"),
        &formatted
    );
    let output = &formatted["outputTree"];
    let plan = one(&events, "integration plan", "checks 1.1");
    let intent = one(&events, "intent", "checks 1.1");
    assert_eq!(&plan["plan"]["tree"], output);
    assert_eq!(&intent["tree"], output);
    assert!(seq(&formatted) < seq(plan) && seq(plan) < seq(intent));
    let starts = rows(&events, "check started", "checks 1.1");
    assert_eq!(starts.len(), 2);
    assert!(starts.iter().all(|row| &row["tree"] == output));
    assert_eq!(
        &one(&events, "done", "checks 1.1")["result"]["tree"],
        output
    );
    assert_eq!(&result["candidate"]["tree"], output);
    let commit = result["candidate"]["commit"].as_str().unwrap();
    assert_eq!(f.git(&["show", &format!("{commit}:code.txt")]), "green");
    let turns = f.turns();
    f.resume(id).expect_code(0);
    assert_eq!(f.events(id), events);
    assert_eq!(f.turns(), turns);
}

#[test]
fn draft_output_is_installed_before_continuation_and_is_not_formatted_twice() {
    let f = scenario("candidate-formatter-active", seed_active);
    more(&f, "write", "first\n");
    more(&f, "write continue 1", "raw green\n");
    f.writer("write continue 2", "green\n");

    let waiting = f
        .start("code-package", args(&f, 1, 0))
        .expect_code(2)
        .json();
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(
        f.status(id).expect_code(0).json()["reason"],
        "writer continuation limit"
    );
    assert_eq!(formatter_starts(&f.events(id)), 0);
    f.reply(id, "continue 2").expect_code(0);
    f.resume_with_cut(id, &format!("writer draft checked after {DRAFT}"))
        .expect_code(75);

    let events = f.events(id);
    let receipt = one(&events, "candidate formatted", DRAFT);
    let applied = one(
        &events,
        "done",
        &format!("apply candidate format for {DRAFT}"),
    );
    assert_eq!(applied["result"]["tree"], receipt["outputTree"]);
    let workspace = Path::new(applied["result"]["workspace"].as_str().unwrap());
    assert_ne!(workspace, f.repo());
    assert_eq!(
        fs::read_to_string(workspace.join("code.txt")).unwrap(),
        "green\n"
    );
    assert_eq!(f.turns().len(), 2);
    assert_eq!(formatter_starts(&events), 1);
    assert_eq!(
        one(&events, "done", DRAFT)["result"]["tree"],
        receipt["outputTree"]
    );

    let approved = f.resume(id).expect_code(0).json();
    assert_eq!(approved["candidate"]["tree"], receipt["outputTree"]);
    let events = f.events(id);
    assert_eq!(formatter_starts(&events), 1);
    assert_eq!(
        one(&events, "done", "checks 1")["result"]["tree"],
        receipt["outputTree"]
    );
}

#[test]
fn rejected_formatter_outputs_do_not_enter_the_check_or_writer_fix_loop() {
    for (tag, build, error) in [
        (
            "candidate-formatter-forbidden",
            seed_forbidden as fn(&Path),
            "project.formatter changed forbidden paths: ignored.txt, other.txt",
        ),
        (
            "candidate-formatter-timeout",
            seed_timeout,
            "project.formatter timed out",
        ),
        (
            "candidate-formatter-nonzero",
            seed_nonzero,
            "project.formatter exited 23",
        ),
    ] {
        let f = scenario(tag, build);
        f.writer("write", "raw green\n");

        let result = f
            .start("code-package", args(&f, 0, 2))
            .expect_code(2)
            .json();
        assert_eq!(result["stoppedAt"], "candidate formatter");
        assert_eq!(result["formatterError"], error);
        let events = f.events(result["runId"].as_str().unwrap());
        assert_eq!(formatter_starts(&events), 1);
        one(&events, "check ended", "format candidate for checks 1");
        assert!(rows(&events, "candidate formatted", "checks 1").is_empty());
        assert!(rows(&events, "check started", "checks 1").is_empty());
        assert!(rows(&events, "intent", "apply candidate format for checks 1").is_empty());
        assert_eq!(f.turns().len(), 1);
    }
}

#[test]
fn absent_setting_and_older_pin_do_not_start_a_formatter() {
    let plain = scenario("candidate-formatter-inactive", seed_inactive);
    plain.writer("write", "green\n");
    let result = plain
        .start("code-package", args(&plain, 0, 0))
        .expect_code(0)
        .json();

    let older = scenario("candidate-formatter-active", seed_active);
    more(&older, "write", "first\n");
    more(&older, "write continue 1", "green\n");
    older.writer("write continue 2", "green\n");
    let waiting = older
        .start("code-package", args(&older, 1, 0))
        .expect_code(2)
        .json();
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(formatter_starts(&older.events(id)), 0);
    let file = run_file(&older, id);
    let mut pin: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    pin["verificationPlan"]
        .as_object_mut()
        .unwrap()
        .remove("candidateFormatter")
        .expect("the new run has a formatter pin to remove");
    fs::write(file, pin.to_string()).unwrap();

    older.reply(id, "continue 2").expect_code(0);
    older.resume(id).expect_code(0);
    for events in [
        plain.events(result["runId"].as_str().unwrap()),
        older.events(id),
    ] {
        assert_eq!(formatter_starts(&events), 0);
        assert_eq!(rows(&events, "check started", "checks 1").len(), 2);
        assert!(events
            .iter()
            .all(|row| row["kind"] != "candidate formatted"));
    }
}
