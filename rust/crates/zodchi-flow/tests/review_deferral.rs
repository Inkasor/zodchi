//! Later review findings are classified against the latest fix in a separate repository.
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use zodchi_flow_engine::checks;

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("test", "review-deferral").unwrap();
        for dir in ["repo", "home", "zodchi", "codex/fake-flow", "slot"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let fixture = Self {
            repo: root.join("repo"),
            root,
        };
        fs::write(fixture.root.join("codex/fake-auth.json"), "{}").unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture.git(&["config", "core.autocrlf", "false"]);
        fs::write(fixture.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(
            fixture.repo.join("code.txt"),
            version("original", "original"),
        )
        .unwrap();
        fs::write(fixture.repo.join("other.txt"), "untouched\n").unwrap();
        fs::write(fixture.root.join("brief.md"), "Update the fixture text.\n").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "Fixture base"]);
        fixture
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("ZODCHI_CHECK_SLOT_DIR", self.root.join("slot"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost");
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CONFIG_GLOBAL",
            "ZODCHI_FLOW_CUT",
            "ZODCHI_DENYLIST",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn git(&self, args: &[&str]) {
        let output = self.command("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn hash(&self, content: &str) -> String {
        let mut child = self
            .command("git")
            .args(["hash-object", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(content.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn answer(&self, step: &str, answer: Value) {
        fs::write(
            self.root
                .join("codex/fake-flow")
                .join(format!("{}.json", step.replace(' ', "-"))),
            answer.to_string(),
        )
        .unwrap();
    }

    fn patch(&self, step: &str, before: &str, after: &str) {
        self.answer(step, json!({"status":"done", "summary":"Update fixture", "questions":[], "unverified":[],
            "changes":[{"op":"modify", "path":"code.txt", "from":null, "baseBlob":self.hash(before), "content":after, "edits":null}]}));
    }

    fn flow(&self, args: &[&str], code: i32, text: bool) -> String {
        let bins = fixture_binaries::binaries();
        let mut command = self.command(&bins.cli);
        command
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex);
        if text {
            command.env("ZODCHI_AGENT", "0");
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
    }

    fn start(&self) -> Value {
        let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
        let args = json!({"label":"deferral", "repo":self.repo, "brief":self.root.join("brief.md"),
            "files":["code.txt"], "rounds":4, "checks":[], "verify":[],
            "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
        let path = self.root.join("args.json");
        fs::write(&path, args.to_string()).unwrap();
        serde_json::from_str(&self.flow(
            &["code-package", "--args", path.to_str().unwrap()],
            0,
            false,
        ))
        .unwrap()
    }

    fn steps(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("codex/fake-turns.jsonl"))
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["step"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn version(first: &str, second: &str) -> String {
    (1..=40)
        .map(|n| match n {
            10 => format!("first {first}\n"),
            20 => format!("second {second}\n"),
            _ => format!("line {n}\n"),
        })
        .collect()
}

fn finding(id: &str, location: &str, problem: &str) -> Value {
    json!({"id":id, "severity":"important", "location":location, "problem":problem,
        "consequence":"The behavior is incorrect.", "fix":"Correct the behavior."})
}

fn review(verdict: &str, findings: Vec<Value>) -> Value {
    json!({"verdict":verdict, "summary":"Reviewed the fixture.", "findings":findings, "notVerified":[]})
}

fn prepare_two_rounds(fixture: &Fixture, second_finding: Value) {
    let original = version("original", "original");
    let written = version("written", "original");
    let fixed = version("written", "fixed");
    fixture.patch("write", &original, &written);
    fixture.answer(
        "review 1",
        review(
            "changes_requested",
            vec![finding("F1", "code.txt:10", "The first line needs a fix.")],
        ),
    );
    fixture.patch("close 1", &written, &fixed);
    fixture.answer(
        "review 2",
        review("changes_requested", vec![second_finding]),
    );
    fixture.patch("close 2", &fixed, &version("written", "fixed again"));
    fixture.answer("review 3", review("approved", vec![]));
}

#[test]
fn finding_next_to_latest_fix_starts_another_round() {
    let fixture = Fixture::new();
    prepare_two_rounds(
        &fixture,
        finding("F2", "code.txt:21", "The fix affects this line."),
    );
    let result = fixture.start();
    assert_eq!(result["approved"], true, "{result}");
    assert_eq!(
        fixture.steps(),
        ["write", "review 1", "close 1", "review 2", "close 2", "review 3"]
    );
    assert_eq!(result["rounds"][1]["verdict"], "changes_requested");
    assert!(result.get("deferredFindings").is_none());
}

#[test]
fn finding_without_a_line_in_changed_file_starts_another_round() {
    let fixture = Fixture::new();
    prepare_two_rounds(
        &fixture,
        finding("F2", "code.txt", "The changed file needs attention."),
    );
    let result = fixture.start();
    assert_eq!(result["rounds"][1]["verdict"], "changes_requested");
    assert!(fixture.steps().iter().any(|step| step == "review 3"));
}

#[test]
fn approved_result_and_status_name_open_deferred_findings() {
    let fixture = Fixture::new();
    prepare_two_rounds(
        &fixture,
        finding("F2", "other.txt:1", "The old behavior needs attention."),
    );
    let result = fixture.start();
    assert_eq!(result["approved"], true);
    assert_eq!(result["openFindings"], json!([]));
    assert_eq!(
        result["deferredFindings"],
        json!([{"id":"F2", "severity":"important", "firstRound":2,
        "finding":"F2 important other.txt:1: The old behavior needs attention."}])
    );
    let next = result["next"].as_str().unwrap();
    assert!(
        next.contains("not fixed")
            && next.contains("new package")
            && next.contains("owner's acceptance")
    );
    assert_eq!(
        fixture.steps(),
        ["write", "review 1", "close 1", "review 2"]
    );
    let id = result["runId"].as_str().unwrap();
    let short_json: Value =
        serde_json::from_str(&fixture.flow(&["status", id, "--short", "--json"], 0, false))
            .unwrap();
    assert_eq!(short_json["run"]["finish"]["deferredFindings"], 1);
    for args in [
        vec!["status", id, "--short"],
        vec!["status", id, "--handoff", "--text"],
    ] {
        let status = fixture.flow(&args, 0, true);
        assert!(status.contains("approved · 1 deferred"), "{status}");
    }
    let handoff = fixture.flow(&["status", id, "--handoff", "--text"], 0, true);
    assert!(
        handoff.contains("finding: F2 important other.txt:1 · deferred"),
        "{handoff}"
    );
}

#[test]
fn approval_without_deferred_findings_keeps_the_existing_result_and_status() {
    let fixture = Fixture::new();
    fixture.patch(
        "write",
        &version("original", "original"),
        &version("written", "original"),
    );
    fixture.answer("review 1", review("approved", vec![]));
    let result = fixture.start();
    assert_eq!(result["approved"], true);
    assert_eq!(result["openFindings"], json!([]));
    assert!(result.get("deferredFindings").is_none());
    assert!(result.get("next").is_none());
    let id = result["runId"].as_str().unwrap();
    let status = fixture.flow(&["status", id, "--short"], 0, true);
    assert!(
        status.contains("approved") && !status.contains("deferred"),
        "{status}"
    );
}

#[test]
fn deferred_finding_text_is_screened() {
    let fixture = Fixture::new();
    let private_word = ["fixture", "concealed", "meteor"].join("-");
    fs::write(
        fixture.root.join("zodchi/private-words.txt"),
        format!("{private_word}\n"),
    )
    .unwrap();
    let problem = format!("Visible observation.\n{private_word}\nAnother observation.");
    prepare_two_rounds(&fixture, finding("F2", "other.txt:1", &problem));
    let result = fixture.start();
    let text = result["deferredFindings"][0]["finding"].as_str().unwrap();
    assert!(text.contains("Visible observation.") && text.contains("Another observation."));
    assert!(
        !text.contains(&private_word),
        "deferred finding disclosed screened text"
    );
}
