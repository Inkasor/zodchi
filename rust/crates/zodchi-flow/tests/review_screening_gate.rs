//! The branch review privacy decision runs against a separate, local repository.
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use zodchi_flow_engine::checks;

use crate::fixture_binaries;

const FIRST: &str = "// fixture-private-asteroid";
const SECOND: &str = "// fixture-private-nebula";

fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

pub(crate) struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    base: String,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let root = checks::temp_dir("test", "branch-privacy").unwrap();
        for dir in ["repo", "home", "zodchi", "codex/fake-flow", "slot"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let mut fixture = Self {
            repo: root.join("repo"),
            root,
            base: String::new(),
        };
        fixture.write("codex/fake-auth.json", "{}");
        fixture.write(
            "zodchi/private-words.txt",
            "fixture-private-asteroid\nfixture-private-nebula\n",
        );
        fixture.write("zodchi/models.json", &json!({"version": 1, "roles": {
            "reviewer": {"candidates": [{"provider": "codex", "model": "fake-reviewer", "effort": "high"}]}
        }}).to_string());
        fixture.write(
            "codex/fake-flow/review.json",
            &json!({"verdict": "approved", "summary": FIRST, "findings": [], "notVerified": []})
                .to_string(),
        );
        fixture.git(&["init", "-q"]);
        fixture.git(&["config", "core.autocrlf", "false"]);
        fs::write(fixture.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(fixture.repo.join("source.txt"), "base\n").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "base"]);
        fixture.base = fixture.git(&["rev-parse", "HEAD"]).trim().to_string();
        fs::write(
            fixture.repo.join("source.txt"),
            format!("base\n{FIRST}\n{SECOND}\n"),
        )
        .unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "candidate"]);
        fixture
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("ZODCHI_CHECK_SLOT_DIR", self.root.join("slot"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("ZODCHI_FLOW_CUT")
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY");
        cmd
    }

    fn git(&self, args: &[&str]) -> String {
        let output = self.command("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    fn write(&self, file: &str, text: &str) -> PathBuf {
        let path = self.root.join(file);
        fs::write(&path, text).unwrap();
        path
    }

    fn flow(&self, args: &[&str], success: bool) -> Value {
        let bins = fixture_binaries::binaries();
        let output = self
            .command(&bins.cli)
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        for secret in [FIRST, SECOND] {
            assert!(
                !stdout.contains(secret) && !stderr.contains(secret),
                "output leaked a withheld line"
            );
        }
        assert_eq!(
            output.status.success(),
            success,
            "{args:?}: {stdout}\n{stderr}"
        );
        serde_json::from_str(&stdout).unwrap_or(Value::Null)
    }

    pub(crate) fn start(&self) -> String {
        let args = self.write(
            "args.json",
            &json!({"repo": self.repo, "base": self.base,
            "label": "privacy", "author": ["codex/fake-writer"]})
            .to_string(),
        );
        let run = self.flow(&["branch-review", "--args", args.to_str().unwrap()], false);
        assert_eq!(run["status"], "waiting", "{run}");
        run["runId"].as_str().unwrap().to_owned()
    }

    pub(crate) fn events(&self, id: &str) -> Vec<Value> {
        let text =
            fs::read_to_string(self.root.join(format!("zodchi/flows/{id}/events.jsonl"))).unwrap();
        assert!(!text.contains(FIRST) && !text.contains(SECOND));
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn offered(&self, id: &str) -> Vec<Value> {
        let status = self.flow(&["status", id], true);
        assert_eq!(status["status"], "waiting");
        assert!(status["answerForm"]["template"]
            .as_str()
            .unwrap()
            .contains("file:line:digest"));
        self.events(id).last().unwrap()["lines"]
            .as_array()
            .unwrap()
            .clone()
    }

    pub(crate) fn answer(&self, id: &str, text: &str, success: bool) {
        let file = self.write("answer.txt", text);
        self.flow(&["reply", id, "--file", file.to_str().unwrap()], success);
    }

    fn line(entry: &Value) -> String {
        format!(
            "line: {}:{}:{}",
            entry["file"].as_str().unwrap(),
            entry["line"],
            entry["digest"].as_str().unwrap()
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn branch_privacy_answers_are_bound_replayed_and_never_journal_line_text() {
    let fixture = Fixture::new();
    fixture.git(&["config", "diff.noprefix", "true"]);
    let first_run = fixture.start();
    let offered = fixture.offered(&first_run);
    assert_eq!(offered.len(), 2);
    let other_run = fixture.start();
    let other = fixture.offered(&other_run);
    assert_ne!(offered[0]["digest"], other[0]["digest"]);
    let before = fixture.events(&first_run);
    fixture.answer(&first_run, "allow\nline: source.txt:2:wrong", false);
    fixture.answer(
        &first_run,
        &format!("allow\n{}", Fixture::line(&other[0])),
        false,
    );
    fixture.answer(&first_run, "stop extra", false);
    fixture.answer(&first_run, "allow\nline: source.txt:2:wrong\0", false);
    let invalid = fixture.root.join("invalid.txt");
    fs::write(&invalid, [0xff]).unwrap();
    fixture.flow(
        &["reply", &first_run, "--file", invalid.to_str().unwrap()],
        false,
    );
    assert_eq!(fixture.events(&first_run), before);

    fixture.answer(
        &first_run,
        &format!("allow\n{}", Fixture::line(&offered[0])),
        true,
    );
    let partial = fixture.flow(&["branch-review", "--resume", &first_run], false);
    assert_eq!(partial["status"], "waiting");
    let rest = fixture.offered(&first_run);
    assert_eq!(rest, vec![offered[1].clone()]);
    assert!(!fixture.root.join("codex/fake-turns.jsonl").exists());
    fixture.answer(
        &first_run,
        &format!("allow\n{}", Fixture::line(&rest[0])),
        true,
    );
    let result = fixture.flow(&["branch-review", "--resume", &first_run], true);
    assert_eq!(result["approved"], true);
    let events = fixture.events(&first_run);
    assert!(events.iter().any(|event| event["ownerAnswer"] == "allow"
        && event["lines"][0]["digest"] == offered[0]["digest"]));
    let turns = fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap();
    assert!(turns.contains(FIRST) && turns.contains(SECOND));
    assert_eq!(
        fixture.flow(&["branch-review", "--resume", &first_run], true),
        result
    );
    assert_eq!(fixture.events(&first_run), events);
    assert_eq!(
        fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap(),
        turns
    );

    let explanation = "Reason: keep the listed lines out of this review.";
    fixture.answer(&other_run, &format!("stop\n{explanation}"), true);
    let stopped = fixture.flow(&["branch-review", "--resume", &other_run], false);
    assert_eq!(stopped["stoppedAt"], "privacy screening");
    assert_eq!(stopped["privacyLocations"].as_array().unwrap().len(), 2);
    let stopped_events = fixture.events(&other_run);
    assert!(stopped_events
        .iter()
        .any(|event| event["ownerAnswer"] == "stop" && event["explanation"] == explanation));
    assert!(!stopped_events
        .iter()
        .any(|event| event["kind"] == "finished"));
    assert_eq!(
        fixture.flow(&["branch-review", "--resume", &other_run], false),
        stopped
    );
    assert_eq!(fixture.events(&other_run), stopped_events);
    assert_eq!(
        fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap(),
        turns
    );

    let stale = fixture.start();
    let stale_lines = fixture.offered(&stale);
    let stale_before = fixture.events(&stale);
    fs::write(fixture.repo.join("other.txt"), "new head\n").unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "changed head"]);
    fixture.answer(
        &stale,
        &format!("allow\n{}", Fixture::line(&stale_lines[0])),
        false,
    );
    assert_eq!(fixture.events(&stale), stale_before);
}

#[test]
fn batched_allowance_is_rechecked_before_review() {
    let fixture = Fixture::new();
    let run = fixture.start();
    let lines = fixture.offered(&run);
    fixture.answer(
        &run,
        &format!(
            "allow\n{}\n{}",
            Fixture::line(&lines[0]),
            Fixture::line(&lines[1])
        ),
        true,
    );
    let recorded = fixture.events(&run);
    assert_eq!(
        recorded.last().unwrap()["lines"].as_array().unwrap().len(),
        2
    );
    fs::write(fixture.repo.join("later.txt"), "later\n").unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "later head"]);
    let head = fixture.git(&["rev-parse", "HEAD"]);
    fixture.flow(&["branch-review", "--resume", &run], false);
    assert_eq!(fixture.events(&run), recorded);
    assert!(!fixture.root.join("codex/fake-turns.jsonl").exists());
    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), head);
}

#[test]
fn base_lines_remain_screened_and_do_not_require_a_choice() {
    let mut fixture = Fixture::new();
    fixture.git(&["config", "diff.srcPrefix", "before/"]);
    fixture.git(&["config", "diff.dstPrefix", "after/"]);
    fixture.base = fixture.git(&["rev-parse", "HEAD"]).trim().to_string();
    fs::write(
        fixture.repo.join("source.txt"),
        format!("base\n{FIRST}\n{SECOND}\nordinary addition\n"),
    )
    .unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "ordinary addition"]);
    fixture.write(
        "codex/fake-flow/review.json",
        &json!({"verdict": "approved", "summary": "Reviewed.", "findings": [], "notVerified": []})
            .to_string(),
    );
    let args = fixture.write(
        "base-args.json",
        &json!({"repo": fixture.repo, "base": fixture.base,
        "label": "base-lines", "author": ["codex/fake-writer"]})
        .to_string(),
    );
    let result = fixture.flow(&["branch-review", "--args", args.to_str().unwrap()], true);
    let id = result["runId"].as_str().unwrap();
    assert!(!fixture
        .events(id)
        .iter()
        .any(|event| event["step"] == "review privacy"));
    let turns = fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap();
    assert!(!turns.contains(FIRST) && !turns.contains(SECOND));
}

#[test]
fn branch_review_sends_both_hunks_and_a_renamed_file_to_the_reviewer() {
    let fixture = Fixture::new();
    let before = (0..30)
        .map(|n| format!("review line {n}\n"))
        .collect::<String>();
    fs::write(fixture.repo.join("changes.txt"), &before).unwrap();
    fs::write(fixture.repo.join("original.txt"), "moved file\n").unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "multi-hunk base"]);
    let base = fixture.git(&["rev-parse", "HEAD"]);
    let after = before
        .replace("review line 1\n", "first reviewed change\n")
        .replace("review line 28\n", "last reviewed change\n");
    fs::write(fixture.repo.join("changes.txt"), after).unwrap();
    fixture.git(&["mv", "original.txt", "renamed.txt"]);
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "edit two distant lines and rename"]);
    let changes = fixture.git(&["diff", base.trim(), "HEAD", "--", "changes.txt"]);
    assert_eq!(
        changes
            .lines()
            .filter(|line| line.starts_with("@@ "))
            .count(),
        2
    );
    let expected_diff = fixture.git(&[
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--no-renames",
        base.trim(),
        "HEAD",
        "--",
    ]);
    fixture.write(
        "codex/fake-flow/review.json",
        &json!({
            "verdict": "approved", "summary": "Reviewed.", "findings": [], "notVerified": []
        })
        .to_string(),
    );
    let args = fixture.write(
        "multi-args.json",
        &json!({"repo": fixture.repo, "base": base.trim(),
        "label": "multi-hunk-rename", "author": ["codex/fake-writer"]})
        .to_string(),
    );
    let result = fixture.flow(&["branch-review", "--args", args.to_str().unwrap()], true);
    assert_eq!(result["approved"], true);
    let turns = fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap();
    let review = turns
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|turn| turn["step"] == "review")
        .unwrap();
    let prompt = review["prompt"].as_str().unwrap();
    assert!(
        prompt.contains(expected_diff.trim_end()),
        "the reviewer must receive the complete diff"
    );
    for expected in [
        "+first reviewed change",
        "+last reviewed change",
        "a/original.txt",
        "b/renamed.txt",
        "-moved file",
        "+moved file",
    ] {
        assert!(
            prompt.contains(expected),
            "review material should contain {expected}"
        );
    }
}

#[test]
fn branch_review_reaches_review_after_link_becomes_file() {
    let mut fixture = Fixture::new();
    fixture.git(&["config", "diff.noprefix", "true"]);
    fs::write(fixture.repo.join("blob-input"), "link destination").unwrap();
    let link = fixture.git(&["hash-object", "-w", "blob-input"]);
    fs::remove_file(fixture.repo.join("blob-input")).unwrap();
    fixture.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "120000",
        link.trim(),
        "converted.txt",
    ]);
    fixture.git(&["commit", "-qm", "link base"]);
    fixture.base = fixture.git(&["rev-parse", "HEAD"]).trim().to_owned();
    fs::write(
        fixture.repo.join("converted.txt"),
        "ordinary candidate line\n",
    )
    .unwrap();
    let file = fixture.git(&["hash-object", "-w", "converted.txt"]);
    fixture.git(&[
        "update-index",
        "--cacheinfo",
        "100644",
        file.trim(),
        "converted.txt",
    ]);
    fixture.git(&["commit", "-qm", "regular candidate"]);
    fixture.write(
        "codex/fake-flow/review.json",
        &json!({"verdict": "approved", "summary": "Reviewed.", "findings": [], "notVerified": []})
            .to_string(),
    );
    let args = fixture.write(
        "type-args.json",
        &json!({"repo": fixture.repo, "base": fixture.base,
        "label": "type-change", "author": ["codex/fake-writer"]})
        .to_string(),
    );
    let result = fixture.flow(&["branch-review", "--args", args.to_str().unwrap()], true);
    assert_eq!(result["approved"], true);
    let id = result["runId"].as_str().unwrap();
    assert!(!fixture
        .events(id)
        .iter()
        .any(|event| event["step"] == "review privacy"));
    assert!(
        fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl"))
            .unwrap()
            .contains("ordinary candidate line")
    );
}

#[test]
fn allowed_credential_quotes_are_screened_from_review_output() {
    let value = ["fixture", "-orbit-4826"].concat();
    let plural_value = ["fixture", "-neptune-7351"].concat();
    let line = ["    let ", "token", " = \"", &value, "\";"].concat();
    let plural_line = ["    let ", "tokens", " = \"", &plural_value, "\";"].concat();
    let fixture = Fixture::new();
    fs::write(
        fixture.repo.join("source.rs"),
        format!("{line}\n{plural_line}\n"),
    )
    .unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "add credential fixture"]);
    fixture.write("codex/fake-flow/review.json", &json!({
        "verdict": "approved",
        "summary": format!("Quoted: {}\nQuoted: {}\nUnrelated observation.", line.trim(), plural_line.trim()),
        "findings": [],
        "notVerified": [format!("Excerpt: {} = \"{}\"", "token", value), format!("Excerpt: {} = \"{}\"", "tokens", plural_value)]
    }).to_string());

    let run = fixture.start();
    let offered = fixture.offered(&run);
    assert_eq!(offered.len(), 4);
    assert_eq!(
        offered
            .iter()
            .filter(|entry| entry["file"] == "source.rs" && entry["reason"] == "credential")
            .count(),
        2
    );
    let answer = format!(
        "allow\n{}",
        offered
            .iter()
            .map(Fixture::line)
            .collect::<Vec<_>>()
            .join("\n")
    );
    fixture.answer(&run, &answer, true);
    let result = fixture.flow(&["branch-review", "--resume", &run], true);
    assert_eq!(result["approved"], true);
    assert!(result["review"]["summary"]
        .as_str()
        .unwrap()
        .contains("Unrelated observation."));
    let status = fixture.flow(&["status", &run], true).to_string();
    let events = fs::read_to_string(
        fixture
            .root
            .join(format!("zodchi/flows/{run}/events.jsonl")),
    )
    .unwrap();
    let saved =
        fs::read_to_string(fixture.root.join(format!("zodchi/flows/{run}/result.json"))).unwrap();
    for value in [&value, &plural_value] {
        assert!(!result.to_string().contains(value.as_str()));
        assert!(
            !status.contains(value.as_str())
                && !events.contains(value.as_str())
                && !saved.contains(value.as_str())
        );
    }
    let turns = fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap();
    assert!(
        turns.contains(value.as_str()) && turns.contains(plural_value.as_str()),
        "the reviewer must receive the allowed lines"
    );
}

#[test]
fn branch_review_keeps_readable_findings_after_allowances() {
    let mut fixture = Fixture::new();
    fixture.git(&["config", "diff.suppressBlankEmpty", "true"]);
    fs::write(fixture.repo.join("source.txt"), "base\n\nold\n").unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "blank context base"]);
    fixture.base = fixture.git(&["rev-parse", "HEAD"]).trim().to_owned();
    fs::write(
        fixture.repo.join("source.txt"),
        format!("base\n\n{FIRST}\n{SECOND}\n"),
    )
    .unwrap();
    fixture.git(&["add", "."]);
    fixture.git(&["commit", "-qm", "blank context candidate"]);
    let problem = "The `token` expiry check in `auth.rs` runs after the credentials are accepted.";
    let consequence = "The token's check uses == instead of <=.";
    let fix = "Check token expiry before accepting credentials.";
    let labelled_problem = "Two cases: return the token only after the check.";
    let labelled_consequence = "if the token is expired, refuse the request.";
    let labelled_fix = "Fix: if the token is expired, refuse the request.";
    let not_verified = "Not checked: let the credentials cache expire first.";
    fixture.write("codex/fake-flow/review.json", &json!({
        "verdict": "changes_requested", "summary": "Review completed.",
        "findings": [{"id": "F1", "severity": "important", "location": "source.txt:1",
            "problem": problem, "consequence": consequence, "fix": fix},
            {"id": "F2", "severity": "important", "location": "source.txt:1",
                "problem": labelled_problem, "consequence": labelled_consequence, "fix": labelled_fix}],
        "notVerified": [not_verified]
    }).to_string());
    let run = fixture.start();
    let offered = fixture.offered(&run);
    let answer = format!(
        "allow\n{}",
        offered
            .iter()
            .map(Fixture::line)
            .collect::<Vec<_>>()
            .join("\n")
    );
    fixture.answer(&run, &answer, true);
    let result = fixture.flow(&["branch-review", "--resume", &run], false);
    assert_eq!(result["verdict"], "changes_requested");
    let finding = &result["review"]["findings"][0];
    assert_eq!(finding["problem"], problem);
    assert_eq!(finding["consequence"], consequence);
    assert_eq!(finding["fix"], fix);
    let labelled = &result["review"]["findings"][1];
    assert_eq!(labelled["problem"], labelled_problem);
    assert_eq!(labelled["consequence"], labelled_consequence);
    assert_eq!(labelled["fix"], labelled_fix);
    assert_eq!(result["review"]["notVerified"][0], not_verified);
    let turns = fs::read_to_string(fixture.root.join("codex/fake-turns.jsonl")).unwrap();
    assert!(turns.contains(FIRST) && turns.contains(SECOND));
}
