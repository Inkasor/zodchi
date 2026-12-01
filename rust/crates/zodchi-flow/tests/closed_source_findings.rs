//! A correction inherits the review of a run closed at an owner question.

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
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
        let root = checks::temp_dir("test", "closed-source-findings").unwrap();
        let repo = root.join("repo");
        for path in [
            &repo,
            &root.join("home"),
            &root.join("zodchi"),
            &root.join("slot"),
            &root.join("codex/fake-flow"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        let f = Self { root, repo };
        fs::write(f.root.join("codex/fake-auth.json"), "{}").unwrap();
        f.git(&["init", "-q", "-b", "main"]);
        fs::write(f.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(f.repo.join("code.txt"), "base\n").unwrap();
        f.git(&["add", ".gitignore", "code.txt"]);
        f.git(&["commit", "-qm", "Fixture"]);
        fs::write(f.root.join("brief.md"), "Correct the named file.\n").unwrap();
        f
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_CHECK_SLOT_DIR", self.root.join("slot"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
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
            cmd.env_remove(name);
        }
        cmd
    }

    fn git(&self, args: &[&str]) {
        let out = self.command("git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn flow(&self, args: &[&str], code: i32) -> Value {
        let bins = fixture_binaries::binaries();
        let out = self
            .command(&bins.cli)
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}: {stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(&stdout).unwrap()
    }

    fn answer(&self, step: &str, value: Value) {
        fs::write(
            self.root
                .join("codex/fake-flow")
                .join(format!("{}.json", step.replace(' ', "-"))),
            value.to_string(),
        )
        .unwrap();
    }

    fn writer(&self, text: &str) {
        self.answer(
            "write",
            json!({"status":"done", "flowWrites":{"code.txt":text},
            "summary":"Edited", "criteria":[], "questions":[], "changedFiles":[], "checks":[]}),
        );
    }

    fn args(&self, name: &str, writer: &str, source: Option<&str>) -> PathBuf {
        let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
        let mut args = json!({"label":name, "repo":self.repo, "brief":self.root.join("brief.md"),
            "files":["code.txt"], "mode":"agent", "isolated":true, "rounds":1, "continuations":0,
            "checks":["git --version"], "verify":[], "models":{
                "writer":{"candidates":[model(writer)]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
        if let Some(id) = source {
            args["sourceRun"] = json!(id);
        }
        let file = self.root.join(format!("{name}.json"));
        fs::write(&file, args.to_string()).unwrap();
        file
    }

    fn turns(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("codex/fake-turns.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn previous_package(prompt: &str) -> Value {
    let body = prompt
        .split_once("<attachment path=\"previous-package.json\">\n")
        .unwrap()
        .1
        .split_once("\n</attachment>")
        .unwrap()
        .0;
    serde_json::from_str(body).unwrap()
}

#[test]
fn closed_waiting_run_supplies_its_findings_to_both_successor_roles() {
    let f = Fixture::new();
    let sensitive = ["pass", "word", " = ", "\"", "orbit", "-", "6538", "\""].concat();
    f.writer("first\n");
    f.answer("review 1", json!({"verdict":"changes_requested", "summary":"Reviewed",
        "findings":[{"id":"F1", "severity":"important", "location":"code.txt:1",
            "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null},
            {"id":"F2", "severity":"important", "location":"code.txt:1", "problem":sensitive,
             "consequence":"Wrong result", "fix":"Correct it", "blocker":null}],
        "notVerified":[], "gaps":[]}));
    let args = f.args("original", "fake-writer", None);
    let waiting = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review round limit");
    let id = waiting["runId"].as_str().unwrap();
    let commit = waiting["candidate"]["commit"].as_str().unwrap();
    let closed = f.flow(
        &["close", id, "--reason", "Owner stopped this candidate"],
        0,
    );
    assert_eq!(closed["verdict"], "closed");
    assert!(closed["openFindings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v.as_str().unwrap().contains("F1 important")));
    let before = f.turns().len();

    f.writer("corrected\n");
    f.answer("review 1", json!({"verdict":"approved", "summary":"Reviewed", "findings":[], "notVerified":[], "gaps":[]}));
    let args = f.args("correction", "fake-corrector", Some(id));
    let corrected = f.flow(&["code-package", "--args", args.to_str().unwrap()], 0);
    assert_eq!(corrected["sourceRun"], id);
    assert_eq!(corrected["seed"], commit);
    let turns = f.turns();
    let successor = &turns[before..];
    for step in ["write", "review 1"] {
        let turn = successor.iter().find(|turn| turn["step"] == step).unwrap();
        let context = previous_package(turn["prompt"].as_str().unwrap());
        assert!(!context.to_string().contains(&sensitive));
        assert_eq!(context["sourceRun"], id);
        assert_eq!(context["reviewedCommit"], commit);
        assert_eq!(context["round"], 1);
        assert_eq!(context["reviewVerdict"], "changes_requested");
        assert!(context["openFindings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str().unwrap().contains("F1 important")));
    }
}
