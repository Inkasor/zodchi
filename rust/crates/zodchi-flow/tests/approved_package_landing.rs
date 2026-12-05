use crate::harness;

use harness::{git, Scenario, Template};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};
use zodchi_flow::journal::Journal;

const TARGET: &str = "refs/heads/release";
const POLICY: &str = ".zodchi/verify.json";
const USAGE: &str =
    "Usage: zodchi flow land-package <run-id> --onto <branch-ref> --expect <full-oid> [--owner-accepted]";
const OBSERVE: &str = concat!(
    r#"test "$(cat code.txt)" = candidate"#,
    r#" && test "$(cat red.txt)" = frozen"#,
    r#" && test "$(cat target.txt)" = target-only"#,
    r#" && grep -Fq fixture.full .zodchi/verify.json"#,
);
const CUT_RUN: &str = "ZODCHI_APPROVED_PACKAGE_LANDING_CUT_RUN";
const CUT_EXPECT: &str = "ZODCHI_APPROVED_PACKAGE_LANDING_CUT_EXPECT";
const INTERRUPTED_WORKTREE: &str = concat!(
    "land-package: an earlier landing of this run was interrupted while updating ",
    "the target worktree. Restore the worktree to the expected commit and run the command again.",
);

fn policy_path(repo: &Path) -> std::path::PathBuf {
    repo.join(".zodchi").join("verify.json")
}

#[test]
fn branch_review_preserves_stop_explanation_in_journal() {
    let fixture = crate::review_screening_gate::Fixture::new();
    let id = fixture.start();
    assert!(fixture
        .events(&id)
        .iter()
        .any(|event| event["kind"] == "waiting" && event["step"] == "review privacy"));
    fixture.answer(&id, "stop\nNeed another review.", true);
    let event = fixture
        .events(&id)
        .into_iter()
        .find(|event| event["ownerAnswer"] == "stop")
        .unwrap();
    assert_eq!(event["explanation"], "Need another review.");
}

#[test]
fn status_command_keeps_redirected_and_explicit_json_equivalent() {
    let f = Fixture::new();
    let (mut journal, _) = f.journal();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    journal.append(json!({"kind":"accounting", "action":"round", "step":"verify", "attempt":1,
        "cpuMs":2500, "writeBytes":2097152,
        "largest":{"step":"verify", "commandIndex":1, "command":"cargo check", "writeBytes":2097152}})).unwrap();
    drop(_lock);
    let plain = f
        .scenario
        .invoke(&["flow", "status", &f.id])
        .expect_code(0)
        .json();
    let explicit = f
        .scenario
        .invoke(&["flow", "status", &f.id, "--json"])
        .expect_code(0)
        .json();
    assert_eq!(plain["accounting"], explicit["accounting"]);
    assert_eq!(plain["accounting"]["cpuMs"], 2500);
    assert_eq!(plain["accounting"]["writeBytes"], 2097152);
    assert_eq!(plain["accounting"]["largest"]["command"], "cargo check");
}

fn policy() -> Value {
    json!({
        "levels": {
            "version": 1,
            "package": ["true"],
            "preReview": {
                "always": [{"id": "fixture.full", "cmd": "true", "timeoutSec": 600}]
            },
            "integration": {
                "areas": [{
                    "paths": ["code.txt", "red.txt"],
                    "cargo": [],
                    "e2e": ["fixture-land"],
                    "commands": [OBSERVE]
                }],
                "fallback": {"cargo": [], "e2e": ["fixture-fallback"], "commands": ["exit 91"]}
            },
            "release": {"run": "ci"},
            "namedChecks": {
                "templates": {"e2e": "node scripts/e2e.mjs --cargo-profile check {target}"},
                "checks": {
                    "fixture.land": {
                        "template": "e2e", "target": "fixture-land",
                        "timeoutSec": 600, "uses": ["land"]
                    }
                }
            },
            "pathChecks": [{"paths": ["red.txt"], "land": ["fixture.land"]}]
        }
    })
}

fn build(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "core.autocrlf", "false"]);
    fs::create_dir(repo.join(".zodchi")).unwrap();
    fs::create_dir(repo.join("scripts")).unwrap();
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(policy_path(repo), policy().to_string()).unwrap();
    fs::write(
        repo.join("scripts").join("e2e.mjs"),
        concat!(
            "import { readFileSync } from 'node:fs';\n",
            "if (process.argv.slice(2).join(' ') !== '--cargo-profile check fixture-land'",
            " || readFileSync('red.txt', 'utf8') !== 'frozen\\n') process.exit(41);\n",
        ),
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", "Fixture"]);
}

struct Fixture {
    scenario: Scenario,
    id: String,
    expect: String,
}

impl Fixture {
    fn new() -> Self {
        Self::with_owner_acceptance(false)
    }

    fn with_owner_acceptance(owner_acceptance: bool) -> Self {
        let scenario = Scenario::copy_from(
            Template::prepared("approved-package-landing", build),
            "Change code.txt. Keep the tests and policy unchanged.",
        );
        let parent = scenario.git(&["rev-parse", "HEAD"]);
        scenario.git(&["switch", "-c", "prepared"]);
        fs::write(scenario.repo().join("red.txt"), "frozen\n").unwrap();
        let mut narrowed = policy();
        narrowed["levels"]["preReview"]["always"][0]["id"] = json!("fixture.narrow");
        narrowed["levels"]["integration"]["areas"][0]["commands"] = json!(["true"]);
        fs::write(policy_path(scenario.repo()), narrowed.to_string()).unwrap();
        scenario.git(&["add", "--", "red.txt", POLICY]);
        scenario.git(&["commit", "-qm", "Lead's red commit"]);

        scenario.git(&["switch", "-c", "release", &parent]);
        fs::write(scenario.repo().join("target.txt"), "target-only\n").unwrap();
        scenario.git(&["add", "--", "target.txt"]);
        scenario.git(&["commit", "-qm", "Independent target change"]);
        let expect = scenario.git(&["rev-parse", "HEAD"]);

        scenario.git(&["switch", "prepared"]);
        scenario.writer("write", "candidate\n");
        scenario.review(1, !owner_acceptance);
        let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
        let result = scenario
            .start(
                "code-package",
                json!({
                    "label": "approved-package-landing",
                    "repo": scenario.repo(),
                    "brief": scenario.brief(),
                    "files": ["code.txt"],
                    "mode": "agent",
                    "isolated": true,
                    "rounds": 1,
                    "models": {
                        "writer": {"candidates": [model("fake-writer")]},
                        "reviewer": {"candidates": [model("fake-reviewer")]}
                    }
                }),
            )
            .expect_code(if owner_acceptance { 2 } else { 0 })
            .json();
        let result = if owner_acceptance {
            let id = result["runId"].as_str().unwrap();
            scenario
                .reply(id, "expert\nmodle: codex example medium")
                .expect_code(1);
            assert!(!scenario
                .events(id)
                .iter()
                .any(|event| event["answerType"] == "review round limit"));
            scenario
                .reply(id, "accept\nReviewed the remaining finding.")
                .expect_code(1);
            scenario.reply(id, "accept").expect_code(0);
            let event = scenario
                .events(id)
                .into_iter()
                .find(|event| event["answerType"] == "review round limit")
                .unwrap();
            assert_eq!(event["explanation"], "");
            scenario.resume(id).expect_code(0).json()
        } else {
            result
        };
        assert_eq!(result["approved"], true);
        assert!(result["candidate"]["commit"].is_string());
        let id = result["runId"].as_str().unwrap().into();
        Self {
            scenario,
            id,
            expect,
        }
    }

    fn land(&self, code: i32) -> Value {
        self.scenario
            .invoke(&[
                "flow",
                "land-package",
                &self.id,
                "--onto",
                TARGET,
                "--expect",
                &self.expect,
            ])
            .expect_code(code)
            .json()
    }

    fn land_owner_accepted(&self, code: i32) -> Value {
        self.scenario
            .invoke(&[
                "flow",
                "land-package",
                &self.id,
                "--onto",
                TARGET,
                "--expect",
                &self.expect,
                "--owner-accepted",
            ])
            .expect_code(code)
            .json()
    }

    fn cut_at_publish_intent(&self) {
        let root = self.scenario.root();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "approved_package_landing::checked_out_target_replays_from_a_clean_expected_worktree",
                "--nocapture",
            ])
            .current_dir(self.scenario.repo())
            .env_clear()
            .env(CUT_RUN, &self.id)
            .env(CUT_EXPECT, &self.expect)
            .env("ZODCHI_FLOW_CUT", "package landing publish intent")
            .env("ZODCHI_HOME", root.join("zodchi"))
            .env("ZODCHI_CHECK_SLOT_DIR", root.join("slot"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", root.join("missing-gitconfig"))
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost");
        for key in [
            "PATH",
            "SystemRoot",
            "WINDIR",
            "COMSPEC",
            "PATHEXT",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
        ] {
            if let Some(value) = std::env::var_os(key) {
                child.env(key, value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
        ] {
            child.env(key, root.join("home"));
        }
        for key in ["TMPDIR", "TEMP", "TMP"] {
            child.env(key, root.join("tmp"));
        }
        let output = child.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(zodchi_flow_engine::boundary::CUT_EXIT),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn tip(&self) -> String {
        self.scenario.git(&["rev-parse", TARGET])
    }

    fn status(&self) -> String {
        self.scenario.git(&["status", "--porcelain=v1", "-uall"])
    }

    fn starts(&self) -> usize {
        self.scenario
            .events(&self.id)
            .iter()
            .filter(|row| {
                row["kind"] == "check started"
                    && row["step"]
                        .as_str()
                        .is_some_and(|step| step.starts_with("land-package-check-"))
            })
            .count()
    }

    fn refuse(&self, reason: &str) {
        let tip = self.tip();
        let status = self.status();
        let result = self.land(2);
        assert_eq!(result["status"], "blocked", "{result}");
        assert_eq!(result["reason"], reason, "{result}");
        assert_eq!(self.tip(), tip);
        assert_eq!(self.status(), status);
    }

    fn journal(&self) -> (Journal, Value) {
        Journal::open(&self.scenario.root().join("zodchi"), &self.id).unwrap()
    }

    fn write_journal(&self, name: &str, value: &Value) {
        let (journal, _) = self.journal();
        let _lock = journal.lock().unwrap();
        journal.write_value(name, value).unwrap();
    }

    fn replace_events(&self, events: &[Value]) {
        let (journal, _) = self.journal();
        let _lock = journal.lock().unwrap();
        let text = events.iter().fold(String::new(), |mut text, event| {
            text.push_str(&event.to_string());
            text.push('\n');
            text
        });
        journal.write_text("events.jsonl", &text).unwrap();
    }

    fn assert_landed(&self, result: &Value) {
        let commit = result["commit"].as_str().unwrap();
        assert_eq!(result["status"], "landed");
        assert_eq!(result["message"], "land-package: published");
        assert_eq!(result["runId"], self.id);
        assert_eq!(result["branch"], TARGET);
        assert_eq!(result["base"], self.expect);
        assert_eq!(self.tip(), commit);
        assert_eq!(
            self.scenario.git(&["rev-parse", &format!("{commit}^")]),
            self.expect
        );
        let tree = self
            .scenario
            .git(&["rev-parse", &format!("{commit}^{{tree}}")]);
        assert_eq!(result["tree"], tree);
        for (name, contents) in [
            ("red.txt", "frozen"),
            ("code.txt", "candidate"),
            ("target.txt", "target-only"),
        ] {
            assert_eq!(
                self.scenario.git(&["show", &format!("{commit}:{name}")]),
                contents
            );
        }
        assert_eq!(
            self.scenario.git(&["ls-tree", commit, "--", POLICY]),
            self.scenario.git(&["ls-tree", &self.expect, "--", POLICY])
        );

        let rows = self.scenario.events(&self.id);
        let find = |kind: &str| {
            rows.iter()
                .position(|row| row["kind"] == kind)
                .unwrap_or_else(|| panic!("missing {kind}"))
        };
        let green = find("package landing green");
        let intent = find("package landing publish intent");
        let published = find("package landing published");
        assert!(green < intent && intent < published);
        let receipt = &rows[green]["receipt"];
        assert_eq!(receipt["tree"], tree);
        assert_eq!(receipt["ok"], true);
        let evidence = receipt["evidence"].as_array().unwrap();
        for entry in evidence {
            assert_eq!(entry["exitCode"], 0);
        }
        assert!(evidence.iter().any(|entry| entry["command"] == OBSERVE));
        assert!(evidence
            .iter()
            .any(|entry| entry["checkId"] == "fixture.full"));
        assert!(evidence
            .iter()
            .any(|entry| entry["checkId"] == "fixture.land" && entry["timeoutSec"] == 600));
        let slot = rows
            .iter()
            .position(|row| {
                row["kind"] == "check slot acquired" && row["step"] == rows[green]["step"]
            })
            .unwrap();
        let start = rows
            .iter()
            .position(|row| row["kind"] == "check started" && row["step"] == rows[green]["step"])
            .unwrap();
        assert!(slot < start && start < green);
    }
}

#[test]
fn unchecked_target_gets_the_exact_checked_tree_and_reconciles_a_lost_reply() {
    let f = Fixture::new();
    let head = f.scenario.git(&["rev-parse", "HEAD"]);
    let result = f.land(0);
    f.assert_landed(&result);
    assert_eq!(f.scenario.git(&["rev-parse", "HEAD"]), head);
    assert!(f.status().is_empty());
    assert!(!f.scenario.repo().join("target.txt").exists());

    // Reproduce a cut after the ref moved and before the result row was saved.
    let rows = f.scenario.events(&f.id);
    let published = rows
        .iter()
        .position(|row| row["kind"] == "package landing published")
        .unwrap();
    let starts = f.starts();
    let reflog = f.scenario.git(&["reflog", "show", "--format=%H", TARGET]);
    f.replace_events(&rows[..published]);
    assert_eq!(f.land(0), result);
    assert_eq!(f.land(0), result);
    assert_eq!(f.starts(), starts);
    assert_eq!(
        f.scenario.git(&["reflog", "show", "--format=%H", TARGET]),
        reflog
    );
}

#[test]
fn checked_out_target_refuses_each_kind_of_dirt_then_fast_forwards_in_its_worktree() {
    let f = Fixture::new();
    f.scenario.git(&["switch", "release"]);
    let path = f.scenario.repo().join("code.txt");
    let untracked = f.scenario.repo().join("untracked.txt");
    fs::write(&untracked, "keep\n").unwrap();
    f.refuse("land-package: unsafe target worktree");
    assert_eq!(fs::read_to_string(&untracked).unwrap(), "keep\n");
    fs::remove_file(&untracked).unwrap();

    fs::write(&path, "unstaged\n").unwrap();
    f.refuse("land-package: unsafe target worktree");
    assert_eq!(fs::read_to_string(&path).unwrap(), "unstaged\n");
    f.scenario.git(&["add", "--", "code.txt"]);
    f.refuse("land-package: unsafe target worktree");
    assert_eq!(f.scenario.git(&["show", ":code.txt"]), "unstaged");
    assert_eq!(f.starts(), 0);

    f.scenario
        .git(&["restore", "--staged", "--worktree", "--", "code.txt"]);
    let result = f.land(0);
    f.assert_landed(&result);
    assert_eq!(f.scenario.git(&["symbolic-ref", "HEAD"]), TARGET);
    assert_eq!(f.scenario.git(&["rev-parse", "HEAD"]), f.tip());
    assert_eq!(f.scenario.git(&["show", ":code.txt"]), "candidate");
    assert_eq!(fs::read_to_string(path).unwrap(), "candidate\n");
    assert!(f.status().is_empty());

    // At the staged ref, a lost reply is reconciled even after a new local edit.
    let rows = f.scenario.events(&f.id);
    let published = rows
        .iter()
        .position(|row| row["kind"] == "package landing published")
        .unwrap();
    let starts = f.starts();
    let reflog = f.scenario.git(&["reflog", "show", "--format=%H", TARGET]);
    f.replace_events(&rows[..published]);
    fs::write(&untracked, "new local work\n").unwrap();
    assert_eq!(f.land(0), result);
    assert_eq!(f.land(0), result);
    assert_eq!(f.starts(), starts);
    assert_eq!(fs::read_to_string(untracked).unwrap(), "new local work\n");
    assert_eq!(
        f.scenario.git(&["reflog", "show", "--format=%H", TARGET]),
        reflog
    );
}

#[test]
fn checked_out_target_replays_from_a_clean_expected_worktree() {
    if let Ok(id) = std::env::var(CUT_RUN) {
        let expect = std::env::var(CUT_EXPECT).unwrap();
        let args = [
            "land-package",
            id.as_str(),
            "--onto",
            TARGET,
            "--expect",
            expect.as_str(),
        ]
        .map(String::from);
        let result = zodchi_flow::cli(&args).unwrap();
        panic!("expected a cut after the publish intent: {}", result.result);
    }

    let f = Fixture::new();
    f.scenario.git(&["switch", "release"]);
    f.cut_at_publish_intent();
    let rows = f.scenario.events(&f.id);
    let intent = rows
        .iter()
        .find(|row| row["kind"] == "package landing publish intent")
        .unwrap();
    assert!(rows
        .iter()
        .all(|row| row["kind"] != "package landing published"));
    let starts = f.starts();
    assert!(starts > 0);
    assert_eq!(f.tip(), f.expect);
    assert_eq!(f.scenario.git(&["show", ":code.txt"]), "base");
    assert_eq!(
        fs::read_to_string(f.scenario.repo().join("code.txt")).unwrap(),
        "base\n"
    );
    assert!(!f.scenario.repo().join("red.txt").exists());
    assert!(f.status().is_empty());

    let result = f.land(0);
    f.assert_landed(&result);
    assert_eq!(result["commit"], intent["commit"]);
    assert_eq!(f.scenario.git(&["symbolic-ref", "HEAD"]), TARGET);
    assert_eq!(f.scenario.git(&["rev-parse", "HEAD"]), f.tip());
    for (path, contents) in [("code.txt", "candidate\n"), ("red.txt", "frozen\n")] {
        assert_eq!(
            f.scenario.git(&["show", &format!(":{path}")]),
            contents.trim_end()
        );
        assert_eq!(
            fs::read_to_string(f.scenario.repo().join(path)).unwrap(),
            contents
        );
    }
    assert!(f.status().is_empty());
    assert_eq!(f.starts(), starts);
    assert_eq!(
        f.scenario
            .events(&f.id)
            .iter()
            .filter(|row| row["kind"] == "package landing publish intent")
            .count(),
        1
    );
}

#[test]
fn checked_out_target_refuses_a_partial_checkout_without_changing_it() {
    let f = Fixture::new();
    f.scenario.git(&["switch", "release"]);
    f.cut_at_publish_intent();
    let rows = f.scenario.events(&f.id);
    assert!(rows
        .iter()
        .any(|row| row["kind"] == "package landing publish intent"));
    assert!(rows
        .iter()
        .all(|row| row["kind"] != "package landing published"));
    let starts = f.starts();
    assert!(starts > 0);
    let repo = f.scenario.repo();

    // Model files written by an interrupted checkout while the ref and index
    // are still old. Even exact staged contents do not authorize a retry.
    fs::write(repo.join("code.txt"), "candidate\n").unwrap();
    fs::write(repo.join("red.txt"), "frozen\n").unwrap();
    assert_eq!(f.tip(), f.expect);
    assert_eq!(f.scenario.git(&["show", ":code.txt"]), "base");
    assert!(f.scenario.git(&["ls-files", "--", "red.txt"]).is_empty());
    let index_path = repo.join(".git").join("index");
    let index = fs::read(&index_path).unwrap();
    let reflog = f.scenario.git(&["reflog", "show", "--format=%H", TARGET]);

    let result = f.land(2);
    assert_eq!(result["status"], "blocked", "{result}");
    assert_eq!(result["reason"], INTERRUPTED_WORKTREE, "{result}");
    assert_eq!(
        result["detail"],
        json!({"paths": ["code.txt", "red.txt"], "remaining": 0})
    );
    assert_eq!(fs::read(&index_path).unwrap(), index);
    assert_eq!(f.tip(), f.expect);
    assert_eq!(
        fs::read_to_string(repo.join("code.txt")).unwrap(),
        "candidate\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("red.txt")).unwrap(),
        "frozen\n"
    );
    assert_eq!(f.scenario.events(&f.id), rows);

    // Extra local work is also preserved. The diagnostic is bounded.
    let extra: Vec<_> = (0..21).map(|i| format!("unrelated-{i:02}.txt")).collect();
    for path in &extra {
        fs::write(repo.join(path), "keep me\n").unwrap();
    }
    let shown: Vec<_> = ["code.txt", "red.txt"]
        .into_iter()
        .chain(extra.iter().take(18).map(String::as_str))
        .collect();
    let result = f.land(2);
    assert_eq!(result["status"], "blocked", "{result}");
    assert_eq!(result["reason"], INTERRUPTED_WORKTREE, "{result}");
    assert_eq!(result["detail"], json!({"paths": shown, "remaining": 3}));
    assert_eq!(fs::read(&index_path).unwrap(), index);
    assert_eq!(f.tip(), f.expect);
    assert_eq!(f.scenario.git(&["symbolic-ref", "HEAD"]), TARGET);
    assert_eq!(f.scenario.git(&["show", ":code.txt"]), "base");
    assert!(f.scenario.git(&["ls-files", "--", "red.txt"]).is_empty());
    assert_eq!(
        fs::read_to_string(repo.join("code.txt")).unwrap(),
        "candidate\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("red.txt")).unwrap(),
        "frozen\n"
    );
    for path in &extra {
        assert_eq!(fs::read_to_string(repo.join(path)).unwrap(), "keep me\n");
    }
    assert_eq!(
        f.scenario.git(&["reflog", "show", "--format=%H", TARGET]),
        reflog
    );
    assert_eq!(f.starts(), starts);
    assert_eq!(f.scenario.events(&f.id), rows);
}

#[test]
fn equivalent_red_change_is_not_reapplied_and_does_not_select_its_named_check() {
    let mut f = Fixture::new();
    f.scenario.git(&["switch", "release"]);
    fs::write(f.scenario.repo().join("red.txt"), "frozen\n").unwrap();
    f.scenario.git(&["add", "--", "red.txt"]);
    f.scenario.git(&["commit", "-qm", "Already carried tests"]);
    f.expect = f.tip();
    f.scenario.git(&["switch", "prepared"]);

    let result = f.land(0);
    assert_eq!(result["commit"], f.tip());
    assert!(f
        .scenario
        .git(&["diff", "--name-only", &f.expect, TARGET, "--"])
        .lines()
        .eq(["code.txt"]));
    let rows = f.scenario.events(&f.id);
    let green = rows
        .iter()
        .find(|row| row["kind"] == "package landing green")
        .unwrap();
    assert!(green["receipt"]["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["checkId"] != "fixture.land"));
}

#[test]
fn unfinished_unapproved_missing_base_and_drifted_run_policy_stop_before_checks() {
    let f = Fixture::new();
    let rows = f.scenario.events(&f.id);
    let before_finished = rows
        .iter()
        .position(|row| row["kind"] == "finished")
        .unwrap();
    f.replace_events(&rows[..before_finished]);
    f.refuse("land-package: source has no approved finished event");
    f.replace_events(&rows);

    let (journal, run) = f.journal();
    let approved = journal.read_value("result.json").unwrap();
    let mut unapproved = approved.clone();
    unapproved["approved"] = json!(false);
    unapproved["ownerDecision"] = json!("accept");
    f.write_journal("result.json", &unapproved);
    f.refuse("land-package: source result is not approved");
    f.write_journal("result.json", &approved);

    let mut future = run.clone();
    // An unknown field, not a declaration of slice 7's schema.
    future["testsFirstReceipt"] = json!({"future": true});
    f.write_journal("run.json", &future);
    f.refuse("land-package: unsupported source manifest");

    let mut missing = run.clone();
    missing.as_object_mut().unwrap().remove("base");
    f.write_journal("run.json", &missing);
    f.refuse("land-package: missing provenance");

    let mut drifted = run;
    drifted["verificationPolicy"]["blob"] = json!("different");
    f.write_journal("run.json", &drifted);
    f.refuse("land-package: policy drift");
    assert_eq!(f.starts(), 0);
}

#[test]
fn owner_accepted_requires_explicit_flag() {
    let f = Fixture::with_owner_acceptance(true);
    f.refuse("land-package: owner accepted the run with 1 open findings; use --owner-accepted to land it");
    f.assert_landed(&f.land_owner_accepted(0));
}

#[test]
fn published_commit_uses_repository_identity_and_package_summary() {
    let f = Fixture::new();
    f.scenario.git(&["config", "user.name", "Landing Author"]);
    let email = ["landing", "example.test"].join("@");
    f.scenario.git(&["config", "user.email", &email]);
    let (journal, _) = f.journal();
    let result = journal.read_value("result.json").unwrap();
    let landed = f.land(0);
    let commit = landed["commit"].as_str().unwrap();
    assert_eq!(
        f.scenario
            .git(&["show", "-s", "--format=%an <%ae>", commit]),
        format!("Landing Author <{}>", email)
    );
    assert_eq!(
        f.scenario
            .git(&["show", "-s", "--format=%cn <%ce>", commit]),
        format!("Landing Author <{}>", email)
    );
    assert!(
        f.scenario
            .git(&["show", "-s", "--format=%at", commit])
            .parse::<u64>()
            .unwrap()
            > 0
    );
    assert_eq!(
        f.scenario.git(&["show", "-s", "--format=%s", commit]),
        format!("approved-package-landing (run {})", f.id)
    );
    let body = f.scenario.git(&["show", "-s", "--format=%b", commit]);
    let summary = result["write"]["summary"].as_str().unwrap().trim();
    assert_eq!(
        body.trim(),
        summary.chars().take(4000).collect::<String>().trim()
    );
}

#[test]
fn stale_target_conflict_and_policy_without_levels_stop_before_checks() {
    let mut f = Fixture::new();
    f.scenario.git(&["switch", "release"]);
    let path = f.scenario.repo().join("code.txt");
    fs::write(&path, "conflicting target text\n").unwrap();
    f.scenario.git(&["add", "--", "code.txt"]);
    f.scenario.git(&["commit", "-qm", "Conflict"]);
    f.refuse("land-package: target changed");
    f.expect = f.tip();
    f.refuse("land-package: staging conflict");
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "conflicting target text\n"
    );

    fs::write(
        policy_path(f.scenario.repo()),
        json!({"checks": ["true"]}).to_string(),
    )
    .unwrap();
    f.scenario.git(&["add", "--", POLICY]);
    f.scenario.git(&["commit", "-qm", "Plain policy"]);
    f.expect = f.tip();
    f.refuse("land-package: target policy requires levels");
    assert_eq!(f.starts(), 0);
}

#[test]
fn failed_checks_cannot_publish_or_be_restarted_by_repeating_the_command() {
    let mut f = Fixture::new();
    f.scenario.git(&["switch", "release"]);
    let mut red = policy();
    red["levels"]["integration"]["areas"][0]["commands"] = json!(["exit 42"]);
    fs::write(policy_path(f.scenario.repo()), red.to_string()).unwrap();
    f.scenario.git(&["add", "--", POLICY]);
    f.scenario
        .git(&["commit", "-qm", "Require a check that fails"]);
    f.expect = f.tip();

    f.refuse("land-package: checks not green");
    let starts = f.starts();
    assert!(starts > 0);
    f.refuse("land-package: checks not green");
    assert_eq!(f.starts(), starts);
    assert!(f.scenario.events(&f.id).iter().all(|row| {
        row["kind"] != "package landing green" && row["kind"] != "package landing publish intent"
    }));
    assert!(!f.scenario.repo().join("red.txt").exists());
    assert_eq!(f.scenario.git(&["show", ":code.txt"]), "base");
}

#[test]
fn land_package_is_a_control_command_with_its_own_help_and_strict_arguments() {
    let args = |words: &[&str]| words.iter().copied().map(String::from).collect::<Vec<_>>();
    for help in ["-h", "--help"] {
        let input = args(&["land-package", help]);
        assert!(zodchi_flow::requests_help(&input));
        let (exit, text) = zodchi_flow::terminal_cli(&input).unwrap();
        assert_eq!(exit.code, 0);
        assert!(text.is_none());
        assert_eq!(exit.result["usage"], USAGE);
    }
    assert!(!zodchi_flow::starts_run(&args(&[
        "land-package",
        "--args",
        "fixture.json",
    ])));
    let usage = zodchi_flow::usage();
    let command = usage["subcommands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "land-package")
        .unwrap();
    for flag in [
        json!({"name": "--onto", "valueKind": "branch-ref"}),
        json!({"name": "--expect", "valueKind": "full-oid"}),
        json!({"name": "--owner-accepted", "valueKind": "boolean"}),
    ] {
        assert!(command["flags"].as_array().unwrap().contains(&flag));
    }

    let full = "1".repeat(40);
    for words in [
        vec!["land-package"],
        vec!["land-package", "fixture", "--onto", TARGET],
        vec![
            "land-package",
            "fixture",
            "--onto",
            TARGET,
            "--expect",
            "1234",
        ],
        vec![
            "land-package",
            "fixture",
            "--onto",
            "refs/tags/release",
            "--expect",
            full.as_str(),
        ],
        vec![
            "land-package",
            "fixture",
            "--onto",
            TARGET,
            "--expect",
            full.as_str(),
            "--onto",
            TARGET,
        ],
    ] {
        let exit = zodchi_flow::cli(&args(&words)).unwrap();
        assert_eq!(exit.code, 2);
        assert_eq!(exit.result["status"], "blocked");
        assert_eq!(exit.result["reason"], USAGE);
    }

    let old = zodchi_flow::cli(&args(&["land", "--help"])).unwrap();
    assert_eq!(
        old.result["usage"],
        concat!(
            "Usage: zodchi flow land <ref> [--expect <commit>]\n",
            "       zodchi flow land <queue-ref> --onto refs/heads/<branch> --tip <commit>",
        )
    );
}
