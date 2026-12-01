//! Owner decisions at the review round limit with a local fake model.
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
        let root = checks::temp_dir("test", "round-limit-owner").unwrap();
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
        fs::write(f.root.join("brief.md"), "Fix the named file.\n").unwrap();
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
        if code == 1 {
            serde_json::from_str(&stdout).unwrap_or(Value::Null)
        } else {
            serde_json::from_str(&stdout).unwrap()
        }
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
    fn writer(&self, step: &str, text: &str) {
        self.answer(step, json!({"status":"done", "flowWrites":{"code.txt":text}, "summary":"Edited", "criteria":[], "questions":[], "changedFiles":[], "checks":[]}));
    }
    fn patch(&self, step: &str, before: &str, after: &str) {
        let mut child = self
            .command("git")
            .args(["hash-object", "--no-filters", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(before.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let blob = String::from_utf8(output.stdout).unwrap();
        self.answer(step, json!({"status":"done", "summary":"Edited", "unverified":[], "questions":[],
            "changes":[{"op":"modify", "path":"code.txt", "from":null, "baseBlob":blob.trim(), "content":after, "edits":null}]}));
    }
    fn review(&self, n: u32, approved: bool) {
        let finding = json!({"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null});
        self.answer(&format!("review {n}"), json!({"verdict":if approved {"approved"} else {"changes_requested"}, "summary":"Reviewed", "findings":if approved {vec![]} else {vec![finding]}, "notVerified":[], "gaps":[]}));
    }
    fn start(&self, isolated: bool, approved: bool) -> Value {
        self.start_with_wave(isolated, approved, false)
    }
    fn start_with_wave(&self, isolated: bool, approved: bool, wave: bool) -> Value {
        let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
        let args = json!({"label":"round-limit", "repo":self.repo, "brief":self.root.join("brief.md"),
            "files":["code.txt"], "mode":"agent", "isolated":isolated, "wave":wave, "rounds":1, "continuations":0,
            "checks":["git --version"], "verify":[], "models":{
                "writer":{"candidates":[model("fake-writer")]}, "hardWriter":{"candidates":[model("fake-expert")]},
                "reviewer":{"candidates":[model("fake-reviewer")]}}});
        let file = self.root.join("args.json");
        fs::write(&file, args.to_string()).unwrap();
        self.writer("write", "first\n");
        self.review(1, approved);
        self.flow(
            &["code-package", "--args", file.to_str().unwrap()],
            if approved { 0 } else { 2 },
        )
    }
    fn reply(&self, id: &str, text: &str, code: i32) {
        let file = self.root.join("reply.txt");
        fs::write(&file, text).unwrap();
        self.flow(&["reply", id, "--file", file.to_str().unwrap()], code);
    }
    fn resume(&self, id: &str, code: i32) -> Value {
        self.flow(&["code-package", "--resume", id], code)
    }
    fn rows(&self, path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }
    fn events(&self, id: &str) -> Vec<Value> {
        self.rows(&self.root.join("zodchi/flows").join(id).join("events.jsonl"))
    }
    fn turns(&self) -> Vec<Value> {
        self.rows(&self.root.join("codex/fake-turns.jsonl"))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn expert_round_is_journaled_and_approves_once() {
    let f = Fixture::new();
    let waiting = f.start(true, false);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review round limit");
    let status = f.flow(&["status", id], 0);
    assert_eq!(status["reason"], "review round limit");
    for text in ["F1", "history", "hardWriter", "fake-expert"] {
        assert!(
            status["question"].as_str().unwrap().contains(text),
            "{status}"
        );
    }
    let form = status["answerForm"]["template"].as_str().unwrap();
    assert!(
        form.contains("model: <provider model effort>")
            && form.contains("direction: <one sentence>")
    );
    let bins = fixture_binaries::binaries();
    let handoff = f
        .command(&bins.cli)
        .args(["flow", "status", id, "--handoff", "--text"])
        .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
        .output()
        .unwrap();
    assert!(handoff.status.success());
    let handoff = String::from_utf8(handoff.stdout).unwrap();
    assert!(
        handoff.contains("model: <provider model effort>")
            && handoff.contains("direction: <one sentence>")
    );
    let before = f.events(id);
    let invalid = f.root.join("invalid-model.txt");
    fs::write(&invalid, "expert\nmodel: codex fake-reviewer medium").unwrap();
    let refused = f
        .command(&bins.cli)
        .args(["flow", "reply", id, "--file", invalid.to_str().unwrap()])
        .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let error = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        error.contains("same model as the reviewer")
            && error.contains("model: <provider model effort>")
    );
    assert_eq!(f.events(id), before);
    f.writer("expert round", "fixed\n");
    f.review(2, true);
    f.reply(
        id,
        "expert\nmodel: codex chosen-expert high\ndirection: Check the boundary.",
        0,
    );
    let cut = f
        .command(&bins.cli)
        .args(["flow", "code-package", "--resume", id])
        .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
        .env("ZODCHI_FLOW_CUT", "submit expert round")
        .output()
        .unwrap();
    assert_eq!(
        cut.status.code(),
        Some(75),
        "{}",
        String::from_utf8_lossy(&cut.stderr)
    );
    let result = f.resume(id, 0);
    assert_eq!(result["approved"], true);
    assert_eq!(result["expertRound"]["model"]["model"], "chosen-expert");
    assert_eq!(result["rounds"][1]["checks"]["ok"], true);
    let events = f.events(id);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "rerun" && e["answerType"] == "review round limit")
            .count(),
        1
    );
    let intent = events
        .iter()
        .find(|e| e["kind"] == "intent" && e["step"] == "expert round")
        .unwrap();
    assert_eq!(intent["model"], "chosen-expert");
    let request: Value = serde_json::from_slice(
        &fs::read(
            f.root
                .join("zodchi/flows")
                .join(id)
                .join(intent["request"].as_str().unwrap()),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(request["resume"].is_null());
    let turns = f.turns();
    assert!(turns.iter().any(|t| t["step"] == "review 2"));
    let prompt = turns.iter().find(|t| t["step"] == "expert round").unwrap()["prompt"]
        .as_str()
        .unwrap();
    for text in [
        "F1",
        "history",
        "Check the boundary.",
        "change.diff",
        "first",
    ] {
        assert!(prompt.contains(text), "{prompt}");
    }
    f.resume(id, 0);
    assert_eq!(f.turns(), turns);
}

#[test]
fn expert_mode_uses_the_expert_model_for_its_patch_step() {
    let f = Fixture::new();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"round-expert-mode", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"expert", "isolated":true, "rounds":1, "checks":[], "verify":[],
        "models":{"expertWriter":{"candidates":[model("fake-writer")]},
            "hardWriter":{"candidates":[model("fake-expert")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let file = f.root.join("args-expert.json");
    fs::write(&file, args.to_string()).unwrap();
    f.patch("write", "base\n", "first\n");
    f.review(1, false);
    let waiting = f.flow(&["code-package", "--args", file.to_str().unwrap()], 2);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["stoppedAt"], "review round limit");
    f.patch("expert round", "first\n", "fixed\n");
    f.review(2, true);
    f.reply(id, "expert\ndirection: Check the boundary.", 0);
    let result = f.resume(id, 0);
    assert_eq!(result["approved"], true);
    assert_eq!(result["expertRound"]["model"]["model"], "fake-expert");
    let turns = f.turns();
    let prompt = turns
        .iter()
        .find(|turn| turn["step"] == "expert round")
        .unwrap()["prompt"]
        .as_str()
        .unwrap();
    for text in ["F1", "history", "Check the boundary.", "change.diff"] {
        assert!(prompt.contains(text), "{prompt}");
    }
}

#[test]
fn failed_expert_round_waits_again_then_owner_can_accept() {
    let f = Fixture::new();
    let start = f.start(true, false);
    let id = start["runId"].as_str().unwrap();
    f.writer("expert round", "still incorrect\n");
    f.review(2, false);
    f.reply(id, "expert", 0);
    let waiting = f.resume(id, 2);
    assert_eq!(waiting["status"], "waiting");
    let status = f.flow(&["status", id], 0);
    assert_eq!(status["reason"], "review round limit");
    assert_eq!(status["answerForm"]["options"], json!(["accept"]));
    assert!(status["question"]
        .as_str()
        .unwrap()
        .contains("expert round was used"));
    let turns = f.turns();
    f.resume(id, 2);
    assert_eq!(f.turns(), turns);
    f.reply(id, "expert", 1);
    f.reply(id, "accept", 0);
    let result = f.resume(id, 0);
    assert_eq!(result["approved"], true);
    assert_eq!(result["ownerDecision"], "accept");
    assert!(!result["acceptedFindings"].as_array().unwrap().is_empty());
    assert_eq!(f.turns(), turns);
}

#[test]
fn blocked_expert_review_returns_to_owner_with_verification_details() {
    for with_finding in [false, true] {
        let f = Fixture::new();
        let start = f.start(true, false);
        let id = start["runId"].as_str().unwrap();
        f.writer("expert round", "still uncertain\n");
        let findings = if with_finding {
            vec![
                json!({"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}),
            ]
        } else {
            vec![]
        };
        f.answer("review 2", json!({"verdict":"blocked", "summary":"Cannot judge the boundary", "findings":findings, "notVerified":["Missing boundary evidence"], "gaps":[]}));
        f.reply(id, "expert", 0);
        let mut waiting = f.resume(id, 2);
        if !with_finding {
            assert_eq!(waiting["status"], "waiting");
            f.reply(id, "g2-0: accept", 0);
            waiting = f.resume(id, 2);
        }
        assert_eq!(waiting["status"], "waiting");
        assert_eq!(waiting["stoppedAt"], "review round limit");
        let status = f.flow(&["status", id], 0);
        assert_eq!(status["reason"], "review round limit");
        assert_eq!(status["answerForm"]["options"], json!(["accept"]));
        let question = status["question"].as_str().unwrap();
        for text in [
            "blocked",
            "Cannot judge the boundary",
            "Missing boundary evidence",
            "close",
        ] {
            assert!(question.contains(text), "{question}");
        }
        let turns = f.turns();
        f.resume(id, 2);
        assert_eq!(f.turns(), turns);
        f.reply(id, "expert", 1);
        if with_finding {
            let closed = f.flow(&["close", id, "--reason", "Owner stopped"], 0);
            assert_eq!(
                closed["stoppedAt"],
                "stop rule: 1 review rounds without approval"
            );
        } else {
            f.reply(id, "accept", 0);
            let result = f.resume(id, 0);
            assert_eq!(result["approved"], true);
            assert_eq!(result["ownerDecision"], "accept");
        }
        assert_eq!(f.turns(), turns);
    }
}

#[test]
fn ordinary_blocked_review_still_stops() {
    let f = Fixture::new();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"ordinary-blocked", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "isolated":true, "rounds":1, "checks":[], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let file = f.root.join("blocked-args.json");
    fs::write(&file, args.to_string()).unwrap();
    f.writer("write", "first\n");
    f.answer("review 1", json!({"verdict":"blocked", "summary":"Cannot judge", "findings":[{"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}], "notVerified":["Missing evidence"], "gaps":[]}));
    let result = f.flow(&["code-package", "--args", file.to_str().unwrap()], 2);
    assert_eq!(result["stoppedAt"], "review verdict blocked");
    assert_ne!(result["status"], "waiting");
}

#[test]
fn refused_preview_reports_only_a_parsed_mode() {
    let f = Fixture::new();
    let file = f.root.join("refused-args.json");
    let mut args = json!({"label":"refused-preview", "repo":f.repo,
        "brief":f.root.join("missing-brief.md"), "files":["code.txt"], "mode":"agent"});
    fs::write(&file, args.to_string()).unwrap();
    for extra in [Some("--dry-run"), None] {
        let mut command = vec!["code-package", "--args", file.to_str().unwrap()];
        command.extend(extra);
        let refused = f.flow(&command, 2);
        assert_eq!(refused["mode"], "agent");
        assert!(refused["refused"]
            .as_str()
            .unwrap()
            .contains("Cannot read the brief"));
    }
    args["mode"] = json!("unknown");
    fs::write(&file, args.to_string()).unwrap();
    let refused = f.flow(
        &[
            "code-package",
            "--args",
            file.to_str().unwrap(),
            "--dry-run",
        ],
        2,
    );
    assert!(refused.get("mode").is_none());
    assert!(refused["refused"].as_str().unwrap().contains("args.mode"));
}

#[test]
fn acceptance_is_isolated_and_ordinary_approval_is_unchanged() {
    let f = Fixture::new();
    let waiting = f.start(true, false);
    let id = waiting["runId"].as_str().unwrap();
    f.reply(id, "accept", 0);
    let result = f.resume(id, 0);
    assert_eq!(result["ownerDecision"], "accept");
    assert_eq!(result["approved"], true);
    assert!(!result["acceptedFindings"].as_array().unwrap().is_empty());
    let normal = Fixture::new();
    let result = normal.start(true, true);
    assert_eq!(result["approved"], true);
    assert!(result.get("expertRound").is_none());
    let direct = Fixture::new();
    let waiting = direct.start(false, false);
    let id = waiting["runId"].as_str().unwrap();
    direct.reply(id, "accept", 1);
    let closed = direct.flow(&["close", id, "--reason", "Owner stopped"], 0);
    assert_eq!(
        closed["stoppedAt"],
        "stop rule: 1 review rounds without approval"
    );
}

#[test]
fn wave_package_also_waits_at_the_round_limit() {
    let f = Fixture::new();
    let waiting = f.start_with_wave(true, false, true);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    let status = f.flow(&["status", id], 0);
    assert_eq!(status["reason"], "review round limit");
    assert!(status["question"].as_str().unwrap().contains("fake-expert"));
}
