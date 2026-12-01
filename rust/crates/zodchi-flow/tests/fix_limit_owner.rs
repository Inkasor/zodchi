//! Owner grants for failed checks survive resume and preserve the candidate.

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

struct FakeRun {
    root: PathBuf,
    repo: PathBuf,
}

impl FakeRun {
    fn new() -> Self {
        let root = checks::temp_dir("test", "owner-writer-fake").unwrap();
        let repo = root.join("repo");
        for dir in [
            &repo,
            &root.join("home"),
            &root.join("zodchi"),
            &root.join("codex/fake-flow"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let fixture = Self { root, repo };
        fs::write(fixture.root.join("codex/fake-auth.json"), "{}").unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        fs::write(fixture.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(fixture.repo.join("code.txt"), "base\n").unwrap();
        fixture.git(&["add", ".gitignore", "code.txt"]);
        fixture.git(&["commit", "-qm", "Fixture"]);
        fs::write(fixture.root.join("brief.md"), "Keep the writer's edits.\n").unwrap();
        fixture
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("ZODCHI_CHECK_SLOT_DIR", self.root.join("slot"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_CONFIG_GLOBAL",
            "ZODCHI_FLOW_CUT",
            "ZODCHI_DENYLIST",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
        ] {
            cmd.env_remove(key);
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

    fn flow(&self, args: &[&str], code: i32) -> String {
        self.flow_with_cut(args, code, None)
    }

    fn flow_with_cut(&self, args: &[&str], code: i32, cut: Option<&str>) -> String {
        let bins = fixture_binaries::binaries();
        let mut command = self.command(&bins.cli);
        command
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex);
        if let Some(cut) = cut {
            command.env("ZODCHI_FLOW_CUT", cut);
        }
        let out = command.output().unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}: {stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    fn answer(&self, step: &str, status: &str, text: &str) {
        let answer = json!({"status": status, "flowWrites": {"code.txt": text}, "summary": status,
            "criteria": [], "questions": [], "changedFiles": [], "checks": []});
        fs::write(
            self.root
                .join("codex/fake-flow")
                .join(format!("{}.json", step.replace(' ', "-"))),
            answer.to_string(),
        )
        .unwrap();
    }

    fn events(&self, id: &str) -> Vec<Value> {
        fs::read_to_string(self.root.join("zodchi/flows").join(id).join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn reply(&self, id: &str, text: &str, code: i32) -> String {
        let file = self.root.join("reply.txt");
        fs::write(&file, text).unwrap();
        self.flow(&["reply", id, "--file", file.to_str().unwrap()], code)
    }
}

impl Drop for FakeRun {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn start(f: &FakeRun, fixes: u32, wave: bool, budget: bool) -> Value {
    fs::write(f.repo.join("check.cjs"), "const fs=require('fs'); console.log('PRIVATE LOG MARKER'); process.exit(fs.readFileSync('code.txt','utf8').includes('green') ? 0 : 1);\n").unwrap();
    f.git(&["add", "check.cjs"]);
    f.git(&["commit", "-qm", "Fixture check"]);
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let mut args = json!({"label":"fix-limit", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "isolated":true, "wave":wave,
        "fixes":fixes, "continuations":0, "checks":["node check.cjs", "node check.cjs"], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    if budget {
        args["budget"] = json!({"calls": 10});
    }
    let file = f.root.join("args.json");
    fs::write(&file, args.to_string()).unwrap();
    f.answer("write", "done", "red\n");
    for n in 1..=3 {
        f.answer(&format!("fix 1.{n}"), "done", &format!("red {n}\n"));
    }
    if budget {
        f.answer("fix 1.1", "done", "red\n");
    }
    fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
    serde_json::from_str(&f.flow(&["code-package", "--args", file.to_str().unwrap()], 2)).unwrap()
}

fn resume(f: &FakeRun, id: &str, code: i32) -> Value {
    serde_json::from_str(&f.flow(&["code-package", "--resume", id], code)).unwrap()
}

fn turns(f: &FakeRun) -> Vec<Value> {
    fs::read_to_string(f.root.join("codex/fake-turns.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn red_checks_grants_are_replayed_once_and_ask_again() {
    let f = FakeRun::new();
    let waiting = start(&f, 1, false, false);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    let status: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
    assert_eq!(status["reason"], "check fix limit");
    let question = status["question"].as_str().unwrap();
    for part in [
        "1 fix:",
        "checks #1 exit 1",
        "checks #2 exit 1",
        "fix 1",
        "fix 5",
    ] {
        assert!(question.contains(part), "{question}");
    }
    assert!(!question.contains("PRIVATE LOG MARKER"));
    assert!(!question.contains(&f.root.to_string_lossy().to_string()));
    let form = status["answerForm"]["template"].as_str().unwrap();
    assert!(form.contains("fix <1..5>") && form.contains("direction: <one sentence>"));
    let handoff = f.flow(&["status", id, "--handoff", "--text"], 0);
    assert!(handoff.contains("fix <1..5>") && handoff.contains("direction: <one sentence>"));
    let before = f.events(id);
    for bad in ["fix 0", "fix 6", "fix x"] {
        f.reply(id, bad, 1);
        assert_eq!(f.events(id), before);
    }
    let answer = f.root.join("invalid.txt");
    fs::write(&answer, "fix 6").unwrap();
    let bins = fixture_binaries::binaries();
    let output = f
        .command(&bins.cli)
        .args(["flow", "reply", id, "--file", answer.to_str().unwrap()])
        .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
        .output()
        .unwrap();
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success() && diagnostic.contains("fix <1..5>"));
    f.reply(id, "fix 2\ndirection: Inspect the boundary.", 0);
    let ready: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
    assert_eq!(ready["status"], "ready");
    f.flow_with_cut(
        &["code-package", "--resume", id],
        75,
        Some("submit fix 1.2"),
    );
    let again = resume(&f, id, 2);
    assert_eq!(again["status"], "waiting");
    assert!(again["question"].as_str().unwrap().contains("3 fixes"));
    let history = f.events(id);
    assert_eq!(
        history
            .iter()
            .filter(|event| event["kind"] == "writer grant" && event["grantType"] == "check fixes")
            .count(),
        1
    );
    let recorded = turns(&f);
    let fix = recorded
        .iter()
        .find(|turn| turn["step"] == "fix 1.2")
        .unwrap();
    let prompt = fix["prompt"].as_str().unwrap();
    assert!(prompt.contains("Inspect the boundary.") && prompt.contains("checks #1"));
    resume(&f, id, 2);
    assert_eq!(turns(&f), recorded);
    assert_eq!(
        f.events(id)
            .iter()
            .filter(|event| event["kind"] == "writer grant" && event["grantType"] == "check fixes")
            .count(),
        1
    );
    f.reply(id, "fix 1", 0);
    f.answer("fix 1.4", "done", "red again\n");
    let third = resume(&f, id, 2);
    assert!(third["question"].as_str().unwrap().contains("4 fixes"));
    assert_eq!(
        f.events(id)
            .iter()
            .filter(|event| event["kind"] == "writer grant" && event["grantType"] == "check fixes")
            .count(),
        2
    );
    let candidate = &third["candidate"];
    let reference = candidate["ref"].as_str().unwrap();
    let tree = candidate["tree"].as_str().unwrap();
    f.flow(&["close", id, "--reason", "Owner stopped the run"], 0);
    let closed: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
    assert_eq!(closed["status"], "closed");
    let history = f.events(id);
    let closed_result = &history
        .iter()
        .find(|event| event["kind"] == "closed")
        .unwrap()["result"];
    assert_eq!(closed_result["candidate"]["ref"], reference);
    assert_eq!(closed_result["candidate"]["tree"], tree);
    let output = f
        .command("git")
        .args(["show", &format!("{reference}:code.txt")])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "red again\n");
}

#[test]
fn granted_fix_can_turn_green_and_reach_review() {
    let f = FakeRun::new();
    let waiting = start(&f, 1, false, false);
    let id = waiting["runId"].as_str().unwrap();
    f.answer("fix 1.2", "done", "green\n");
    f.reply(id, "fix 2\ndirection: Make the check pass.", 0);
    let result = resume(&f, id, 0);
    assert_eq!(result["approved"], true);
    let steps = turns(&f);
    assert!(steps.iter().any(|turn| turn["step"] == "review 1"));
    assert!(!steps.iter().any(|turn| turn["step"] == "fix 1.3"));
    resume(&f, id, 0);
    assert_eq!(turns(&f), steps);
}

#[test]
fn zero_fixes_waits_immediately_and_wave_still_stops() {
    let f = FakeRun::new();
    let waiting = start(&f, 0, false, false);
    assert_eq!(waiting["status"], "waiting");
    assert!(waiting["question"].as_str().unwrap().contains("0 fixes"));
    assert!(!turns(&f).iter().any(|turn| turn["step"] == "fix 1.1"));
    let wave = FakeRun::new();
    let stopped = start(&wave, 0, true, false);
    assert_ne!(stopped["status"], "waiting");
    assert_eq!(stopped["stoppedAt"], "checks (checks exit 1)");
    let tree = stopped["rounds"][0]["checks"]["tree"].as_str().unwrap();
    let next = stopped["next"].as_str().unwrap();
    assert!(next.contains(tree) && next.contains(&wave.repo.to_string_lossy().to_string()));
    wave.git(&["cat-file", "-e", tree]);
}

#[test]
fn pinned_budget_still_stops_on_the_same_failure_and_tree() {
    let f = FakeRun::new();
    let stopped = start(&f, 3, false, true);
    assert_ne!(stopped["status"], "waiting");
    assert!(stopped["stoppedAt"]
        .as_str()
        .unwrap()
        .contains("same failure on unchanged candidate"));
    assert!(!turns(&f).iter().any(|turn| turn["step"] == "fix 1.2"));
}
