use crate::harness;

use harness::{git, Scenario, Template};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
use zodchi_core::util::sha256_hex;
use zodchi_flow::journal::Journal;

const TARGET: &str = "refs/heads/release";
const CODE_CHECK: &str = r#"test "$(cat code.txt)" = base"#;
const EXTRA_CHECK: &str = r#"test "$(cat extra.txt)" = candidate"#;

fn policy_path(repo: &Path) -> PathBuf {
    repo.join(".zodchi").join("verify.json")
}

fn source_policy() -> Value {
    json!({
        "levels": {
            "version": 1,
            "package": ["true"],
            "integration": {
                "areas": [{
                    "paths": ["code.txt", "extra.txt"],
                    "cargo": [],
                    "e2e": ["fixture-code"],
                    "commands": ["true"]
                }],
                "fallback": {"cargo": [], "e2e": ["fixture-code"], "commands": ["true"]}
            },
            "release": {"run": "ci"}
        }
    })
}

fn target_policy() -> Value {
    let mut policy = source_policy();
    let levels = &mut policy["levels"];
    levels["preReview"] =
        json!({"always": [{"id": "fixture.full", "cmd": "true", "timeoutSec": 600}]});
    levels["integration"]["areas"] = json!([
        {
            "paths": ["code.txt"], "cargo": [], "e2e": ["fixture-code"],
            "commands": [CODE_CHECK]
        },
        {
            "paths": ["extra.txt"], "cargo": [], "e2e": ["fixture-extra"],
            "commands": [EXTRA_CHECK]
        }
    ]);
    levels["namedChecks"] = json!({
        "templates": {"e2e": "node scripts/e2e.mjs --cargo-profile check {target}"},
        "checks": {
            "fixture.code": {
                "template": "e2e", "target": "fixture-code", "timeoutSec": 600, "uses": ["land"]
            },
            "fixture.extra": {
                "template": "e2e", "target": "fixture-extra", "timeoutSec": 600, "uses": ["land"]
            }
        }
    });
    levels["pathChecks"] = json!([
        {"paths": ["code.txt"], "land": ["fixture.code"]},
        {"paths": ["extra.txt"], "land": ["fixture.extra"]}
    ]);
    policy
}

fn build(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    fs::create_dir(repo.join(".zodchi")).unwrap();
    fs::create_dir(repo.join("scripts")).unwrap();
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(repo.join("extra.txt"), "base\n").unwrap();
    fs::write(policy_path(repo), source_policy().to_string()).unwrap();
    fs::write(
        repo.join("scripts").join("e2e.mjs"),
        concat!(
            "import { readFileSync } from 'node:fs';\n",
            "const [flag, profile, name] = process.argv.slice(2);\n",
            "if (flag !== '--cargo-profile' || profile !== 'check'",
            " || !['fixture-code', 'fixture-extra'].includes(name)",
            " || readFileSync('code.txt', 'utf8') !== 'base\\n'",
            " || readFileSync('extra.txt', 'utf8') !== 'candidate\\n') process.exit(41);\n",
        ),
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "Fixture"]);
}

fn approve(scenario: &Scenario, label: &str, files: &[&str], writes: Value) -> String {
    scenario.answer(
        "write",
        json!({
            "status": "done", "flowWrites": writes, "summary": "Edited",
            "criteria": [], "questions": [], "changedFiles": [], "checks": []
        }),
    );
    scenario.review(1, true);
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let result = scenario
        .start(
            "code-package",
            json!({
                "label": label,
                "repo": scenario.repo(),
                "brief": scenario.brief(),
                "files": files,
                "mode": "agent",
                "isolated": true,
                "models": {
                    "writer": {"candidates": [model("fake-writer")]},
                    "reviewer": {"candidates": [model("fake-reviewer")]}
                }
            }),
        )
        .expect_code(0)
        .json();
    assert_eq!(result["approved"], true, "{result}");
    result["runId"].as_str().unwrap().to_string()
}

struct Fixture {
    scenario: Scenario,
    ids: [String; 2],
    expect: String,
}

impl Fixture {
    fn new(conflict: bool) -> Self {
        let scenario = Scenario::copy_from(
            Template::prepared("approved-package-batch-landing", build),
            "Make only the requested edits to code.txt and extra.txt.",
        );
        let base = scenario.git(&["rev-parse", "HEAD"]);
        let first = approve(
            &scenario,
            "batch-first",
            &["code.txt"],
            json!({"code.txt": "prefix\n"}),
        );

        scenario.git(&["switch", "-c", "prepared", &base]);
        fs::write(scenario.repo().join("code.txt"), "prefix\n").unwrap();
        scenario.git(&["add", "--", "code.txt"]);
        scenario.git(&["commit", "-qm", "Prepare second package"]);
        let second = approve(
            &scenario,
            "batch-second",
            &["code.txt", "extra.txt"],
            json!({"code.txt": "base\n", "extra.txt": "candidate\n"}),
        );

        scenario.git(&["switch", "-c", "release", &base]);
        fs::write(policy_path(scenario.repo()), target_policy().to_string()).unwrap();
        if conflict {
            fs::write(scenario.repo().join("extra.txt"), "conflict\n").unwrap();
        }
        scenario.git(&["add", "-u"]);
        scenario.git(&["commit", "-qm", "Target policy and optional conflict"]);
        let expect = scenario.git(&["rev-parse", "HEAD"]);
        scenario.git(&["switch", "prepared"]);
        Self {
            scenario,
            ids: [first, second],
            expect,
        }
    }

    fn invoke(&self, ids: &[&str], code: i32) -> Value {
        let mut args = vec!["flow", "land-package", "--batch"];
        args.extend_from_slice(ids);
        args.extend(["--onto", TARGET, "--expect", &self.expect]);
        self.scenario.invoke(&args).expect_code(code).json()
    }

    fn land(&self, code: i32) -> Value {
        self.invoke(&[&self.ids[0], &self.ids[1]], code)
    }

    fn batch_home(&self) -> PathBuf {
        let common = fs::canonicalize(self.scenario.repo().join(".git")).unwrap();
        let key = sha256_hex(json!([common.to_str().unwrap(), TARGET]).to_string());
        self.scenario
            .root()
            .join("zodchi")
            .join("branch-integrations")
            .join(key)
            .join("package-batches")
            .join(&self.expect)
    }

    fn journal(&self) -> Journal {
        Journal::open(&self.batch_home(), "batch").unwrap().0
    }

    fn replace_rows(&self, rows: &[Value]) {
        let journal = self.journal();
        let _lock = journal.lock().unwrap();
        let mut text = String::new();
        for row in rows {
            text.push_str(&row.to_string());
            text.push('\n');
        }
        journal.write_text("events.jsonl", &text).unwrap();
    }

    fn tip(&self) -> String {
        self.scenario.git(&["rev-parse", TARGET])
    }
}

fn assert_check_starts(rows: &[Value], budget: usize) {
    let mut actual = 0;
    for _ in rows.iter().filter(|row| row["kind"] == "check started") {
        actual += 1;
        assert!(
            actual <= budget,
            "operation=check started rows=2 actual={actual} budget={budget}"
        );
    }
    assert_eq!(
        actual, budget,
        "operation=check started rows=2 actual={actual} budget={budget}"
    );
}

#[test]
fn verifies_prefix_union_once_and_replays_only_the_same_batch() {
    let f = Fixture::new(false);
    let source_state = || {
        f.ids.each_ref().map(|id| {
            let (journal, manifest) = Journal::open(&f.scenario.root().join("zodchi"), id).unwrap();
            (
                manifest,
                journal.read_value("result.json").unwrap(),
                f.scenario.events(id),
            )
        })
    };
    let sources = source_state();
    let head = f.scenario.git(&["rev-parse", "HEAD"]);
    let result = f.land(0);
    assert_eq!(result["status"], "landed");
    assert_eq!(result["runIds"], json!(f.ids));
    assert_eq!(
        result["progress"],
        json!([
            {"runId": f.ids[0], "status": "landed"},
            {"runId": f.ids[1], "status": "landed"}
        ])
    );
    let commit = result["commit"].as_str().unwrap();
    assert_eq!(f.tip(), commit);
    assert_eq!(f.scenario.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(
        f.scenario
            .git(&["rev-list", "--parents", "-n", "1", commit]),
        format!("{commit} {}", f.expect)
    );
    assert_eq!(
        f.scenario.git(&["show", "-s", "--format=%B", commit]),
        format!(
            "batch-first (run {})\n\nEdited\n\nbatch-second (run {})\n\nEdited",
            f.ids[0], f.ids[1]
        )
    );
    assert_eq!(
        result["tree"],
        f.scenario
            .git(&["rev-parse", &format!("{commit}^{{tree}}")])
    );
    assert_eq!(
        f.scenario
            .git(&["diff", "--name-only", &f.expect, commit, "--"]),
        "extra.txt"
    );
    assert_eq!(
        f.scenario.git(&["show", &format!("{commit}:extra.txt")]),
        "candidate"
    );

    let rows = f.journal().snapshot().unwrap();
    assert_check_starts(&rows, 6);
    assert!(rows
        .iter()
        .any(|row| row["kind"] == "accounting" && row["action"] == "round"));
    let position = |kind: &str| rows.iter().position(|row| row["kind"] == kind).unwrap();
    let green = position("package landing green");
    let intent = position("package landing publish intent");
    let published = position("package landing published");
    assert!(green < intent && intent < published);
    let receipt = &rows[green]["receipt"];
    assert_eq!(receipt["tree"], result["tree"]);
    let evidence = receipt["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 6);
    assert!(evidence.iter().all(|row| row["exitCode"] == 0));
    assert_eq!(evidence[0]["source"], "project.levels.package");
    assert_eq!(evidence[1]["checkId"], "fixture.full");
    assert!(evidence[2..4]
        .iter()
        .any(|row| row["checkId"] == "fixture.code"));
    assert!(evidence[2..4]
        .iter()
        .any(|row| row["checkId"] == "fixture.extra"));
    assert_eq!(evidence[4]["command"], CODE_CHECK);
    assert_eq!(evidence[5]["command"], EXTRA_CHECK);

    let reflog = f.scenario.git(&["reflog", "show", "--format=%H", TARGET]);
    f.replace_rows(&rows[..published]);
    assert_eq!(
        f.invoke(&[&f.ids[1], &f.ids[0]], 2)["reason"],
        "land-package batch: scope mismatch"
    );
    assert_eq!(f.land(0), result);
    assert_eq!(f.land(0), result);
    let replayed = f.journal().snapshot().unwrap();
    assert_check_starts(&replayed, 6);
    assert_eq!(
        replayed
            .iter()
            .filter(|row| row["kind"] == "package landing published")
            .count(),
        1
    );

    let mut missing = rows;
    let ended = missing
        .iter()
        .position(|row| row["kind"] == "check ended")
        .unwrap();
    missing.remove(ended);
    f.replace_rows(&missing);
    assert_eq!(f.land(2)["reason"], "land-package batch: checks not green");
    assert_eq!(f.journal().snapshot().unwrap(), missing);
    assert_eq!(f.tip(), commit);
    assert_eq!(
        f.scenario.git(&["reflog", "show", "--format=%H", TARGET]),
        reflog
    );
    assert_eq!(source_state(), sources);
}

#[test]
fn a_later_conflict_does_not_publish_or_verify_the_prefix() {
    let f = Fixture::new(true);
    let result = f.land(2);
    assert_eq!(result["status"], "blocked");
    assert_eq!(result["reason"], "land-package batch: staging conflict");
    assert_eq!(result["runIds"], json!(f.ids));
    assert_eq!(
        result["progress"],
        json!([
            {"runId": f.ids[0], "status": "staged"},
            {"runId": f.ids[1], "status": "blocked"}
        ])
    );
    assert_eq!(f.tip(), f.expect);
    assert!(!f.batch_home().join("flows").join("batch").exists());
    assert!(f
        .scenario
        .git(&["status", "--porcelain=v1", "-uall"])
        .is_empty());
}
