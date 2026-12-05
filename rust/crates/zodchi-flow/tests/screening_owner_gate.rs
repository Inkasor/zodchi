//! Exercise the candidate privacy choice with a local fake writer and reviewer.

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use zodchi_core::util::sha256_hex;
use zodchi_flow_engine::{checks, git::Git};

use crate::fixture_binaries;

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
        let root = checks::temp_dir("test", "privacy-owner-gate").unwrap();
        let repo = root.join("repo");
        for dir in [
            &repo,
            &root.join("home"),
            &root.join("zodchi"),
            &root.join("codex/fake-flow"),
            &root.join("slot"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let f = Self { root, repo };
        fs::write(f.root.join("codex/fake-auth.json"), "{}").unwrap();
        let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
        fs::write(
            f.root.join("zodchi/models.json"),
            json!({"version":1,"roles":{
                "expertWriter":{"candidates":[model("fake-writer")]},
                "writer":{"candidates":[model("fake-writer")]},
                "reviewer":{"candidates":[model("fake-reviewer")]}
            }})
            .to_string(),
        )
        .unwrap();
        f.git(&["init", "-q", "-b", "main"]);
        f.git(&["config", "core.autocrlf", "false"]);
        fs::write(f.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(f.repo.join("value.mjs"), "export const value = 1;\n").unwrap();
        f.git(&["add", "."]);
        f.git(&["commit", "-qm", "Fixture base"]);
        fs::write(f.root.join("brief.md"), "Change the named file.\n").unwrap();
        f.answer(
            "review 1",
            json!({"verdict":"approved", "summary":"Approved.", "findings":[], "notVerified":[]}),
        );
        f
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_CHECK_SLOT_DIR", self.root.join("slot"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("ZODCHI_FLOW_CUT")
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY");
        command
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.command("git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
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

    fn flow_output(&self, args: &[&str]) -> Output {
        let bins = fixture_binaries::binaries();
        self.command(&bins.cli)
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
            .output()
            .unwrap()
    }

    fn flow(&self, args: &[&str], code: i32) -> Value {
        let out = self.flow_output(args);
        let text = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}: {text}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_str(&text).unwrap()
    }

    fn events(&self, id: &str) -> Vec<Value> {
        fs::read_to_string(self.root.join("zodchi/flows").join(id).join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn request(&self, id: &str, step: &str) -> Value {
        let events = self.events(id);
        let intent = events
            .iter()
            .find(|event| {
                event["kind"] == "intent"
                    && event["step"] == step
                    && event["effect"] == "gateway job"
            })
            .unwrap();
        let file = intent["request"].as_str().unwrap();
        serde_json::from_slice(
            &fs::read(self.root.join("zodchi/flows").join(id).join(file)).unwrap(),
        )
        .unwrap()
    }

    fn reply(&self, id: &str, contents: &str, code: i32) {
        let file = self.root.join("reply.txt");
        fs::write(&file, contents).unwrap();
        let out = self.flow_output(&["reply", id, "--file", file.to_str().unwrap()]);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn patch(blob: &str, content: &str) -> Value {
    json!({"status":"done", "summary":"Edited the fixture.", "unverified":[], "questions":[],
        "changes":[{"op":"modify", "path":"value.mjs", "from":null, "baseBlob":blob, "content":content, "edits":null}]})
}

fn line_digest(id: &str, candidate: &str, line: &str) -> String {
    sha256_hex(
        json!([
            "code-package privacy line v1",
            id,
            candidate,
            sha256_hex(line.as_bytes())
        ])
        .to_string(),
    )
}

fn contains_text(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(values) => values.iter().any(|value| contains_text(value, needle)),
        Value::Object(fields) => fields
            .iter()
            .any(|(key, value)| key.contains(needle) || contains_text(value, needle)),
        _ => false,
    }
}

fn start_one(f: &Fixture, line: &str) -> (Value, String) {
    let base = "export const value = 1;\n";
    let proposed = format!("{base}{line}\n");
    let git = Git::new(&f.repo);
    f.answer(
        "write",
        patch(&git.blob_of(base.as_bytes()).unwrap(), &proposed),
    );
    let args = f.root.join("args.json");
    fs::write(&args, json!({"label":"privacy-gate", "repo":f.repo, "brief":f.root.join("brief.md"),
        "mode":"expert", "isolated":true, "files":["value.mjs"], "checks":["echo fixture"], "verify":[]}).to_string()).unwrap();
    (
        f.flow(&["code-package", "--args", args.to_str().unwrap()], 2),
        proposed,
    )
}

#[test]
fn ordinary_candidate_reaches_review_and_replays_without_a_privacy_receipt() {
    let f = Fixture::new();
    let base = "export const value = 1;\n";
    let proposed = "export const value = 2;\n";
    let blob = Git::new(&f.repo).blob_of(base.as_bytes()).unwrap();
    let writer_answer = patch(&blob, proposed);
    f.answer("write", writer_answer.clone());
    let review_answer = json!({"verdict":"approved", "summary":"Reviewed.\r\nDetails remain as sent.",
        "findings":[], "notVerified":[], "gaps":[]});
    f.answer("review 1", review_answer.clone());
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"ordinary-candidate", "repo":f.repo, "brief":f.root.join("brief.md"),
            "mode":"expert", "isolated":true, "files":["value.mjs"],
            "checks":["git --version"], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let original_head = f.git(&["rev-parse", "HEAD"]);
    let completed = f.flow(&["code-package", "--args", args.to_str().unwrap()], 0);
    assert_eq!(completed["approved"], true);
    let id = completed["runId"].as_str().unwrap();
    let events = f.events(id);
    let saved = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "write" && event["attempt"] == 1)
        .unwrap();
    assert_eq!(saved["result"], writer_answer);
    assert!(saved["result"].get("writerReceipt").is_none());
    let review = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "review 1")
        .unwrap();
    assert_eq!(
        review["result"].to_string().as_bytes(),
        review_answer.to_string().as_bytes()
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "done" && event["step"] == "review 1")
            .count(),
        1
    );
    assert!(!events
        .iter()
        .any(|event| event["reason"] == "candidate privacy choice"));
    assert_eq!(f.git(&["rev-parse", "HEAD"]), original_head);
    let replayed = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(replayed["approved"], true);
    assert_eq!(f.events(id), events);
}

#[test]
fn allowed_review_echo_is_scrubbed_before_recording_and_replayed() {
    let f = Fixture::new();
    let line = format!(
        "    const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "R4s5T6u7V8w9"].concat()
    );
    let core = line.trim();
    let proposed = format!("export const value = 1;\n{line}\r\n");
    let blob = Git::new(&f.repo)
        .blob_of(b"export const value = 1;\n")
        .unwrap();
    f.answer("write", patch(&blob, &proposed));
    f.answer(
        "review 1",
        json!({"verdict":"changes_requested", "summary":format!("Quoted: {line}\r"),
        "findings":[{"id":"F1", "severity":"important", "location":"value.mjs:2",
            "problem":format!("Quoted with another indent: \t{core}\r"),
            "consequence":"Wrong result", "fix":"Correct it", "blocker":null}],
        "notVerified":[], "gaps":[]}),
    );
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"scrub-review", "repo":f.repo, "brief":f.root.join("brief.md"),
        "mode":"expert", "isolated":true, "files":["value.mjs"], "rounds":1,
        "checks":["echo fixture"], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let waiting = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    let id = waiting["runId"].as_str().unwrap();
    let question = f
        .events(id)
        .into_iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let digest = question["lines"][0]["digest"].as_str().unwrap();
    f.reply(id, &format!("allow\nline: value.mjs:2:{digest}"), 0);
    let first = f.flow(&["code-package", "--resume", id], 2);
    assert_eq!(first["stoppedAt"], "review round limit");
    assert!(f.request(id, "review 1")["prompt"]
        .as_str()
        .unwrap()
        .contains(core));
    let events = f.events(id);
    let review = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "review 1")
        .unwrap();
    assert_eq!(review["result"]["findings"][0]["id"], "F1");
    assert_eq!(review["result"]["findings"][0]["location"], "value.mjs:2");
    assert!(events
        .iter()
        .any(|event| event["kind"] == "findings ledger" && contains_text(event, "value.mjs:2")));
    let status = f.flow(&["status", id], 0);
    let handoff = f.flow(&["status", id, "--handoff"], 0);
    let handoff_text = f.flow_output(&["status", id, "--handoff", "--text"]);
    assert!(handoff_text.status.success());
    assert!(!String::from_utf8(handoff_text.stdout)
        .unwrap()
        .contains(core));
    let saved_review: Value = serde_json::from_slice(
        &fs::read(
            f.root
                .join("zodchi/flows")
                .join(id)
                .join("reviews/review-1.json"),
        )
        .unwrap(),
    )
    .unwrap();
    for value in [&first, &status, &handoff, &saved_review, &json!(events)] {
        assert!(!contains_text(value, core));
    }
    let turns = fs::read(f.root.join("codex/fake-turns.jsonl")).unwrap();
    let replay = f.flow(&["code-package", "--resume", id], 2);
    assert!(!contains_text(&replay, core));
    assert_eq!(
        fs::read(f.root.join("codex/fake-turns.jsonl")).unwrap(),
        turns
    );
    assert_eq!(
        f.events(id)
            .iter()
            .filter(|event| event["kind"] == "done" && event["step"] == "review 1")
            .count(),
        1
    );
    f.reply(id, "accept", 0);
    let result = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(result["approved"], true);
    let saved_result: Value = serde_json::from_slice(
        &fs::read(f.root.join("zodchi/flows").join(id).join("result.json")).unwrap(),
    )
    .unwrap();
    for value in [&result, &saved_result, &json!(f.events(id))] {
        assert!(!contains_text(value, core));
        assert!(contains_text(value, "value.mjs:2"));
    }
    assert_eq!(
        fs::read(f.root.join("codex/fake-turns.jsonl")).unwrap(),
        turns
    );
}

#[test]
fn allowed_block_interior_is_scrubbed_even_when_quoted_without_its_context() {
    let f = Fixture::new();
    let opening = ["-----BEGIN ", "PRIVATE", " KEY-----"].concat();
    let interior = ["ordinary words", " inside a fixture block"].concat();
    let candidate = format!("{opening}\n    {interior}");
    f.answer(
        "review 1",
        json!({"verdict":"approved", "summary":format!("Quoted: \t{interior}\r"),
        "findings":[{"id":"F1", "severity":"nit", "location":"value.mjs:3",
            "problem":format!("Quoted: {interior}"), "consequence":"", "fix":"", "blocker":null}],
        "notVerified":[], "gaps":[]}),
    );
    let (waiting, _) = start_one(&f, &candidate);
    let id = waiting["runId"].as_str().unwrap();
    let question = f
        .events(id)
        .into_iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let lines = question["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    let decisions = lines
        .iter()
        .map(|entry| {
            format!(
                "line: value.mjs:{}:{}",
                entry["line"].as_u64().unwrap(),
                entry["digest"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    f.reply(id, &format!("allow\n{decisions}"), 0);
    let result = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(result["approved"], true);
    assert!(f.request(id, "review 1")["prompt"]
        .as_str()
        .unwrap()
        .contains(&interior));
    let events = f.events(id);
    let review = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "review 1")
        .unwrap();
    assert_eq!(review["result"]["findings"][0]["location"], "value.mjs:3");
    assert!(review["result"]["findings"][0]["problem"]
        .as_str()
        .unwrap()
        .contains("[withheld line]"));
    assert!(!contains_text(&result, &interior));
    assert!(!contains_text(&json!(events), &interior));
}

#[test]
fn review_again_scrubs_before_its_gateway_result_is_recorded() {
    let f = Fixture::new();
    let line = format!(
        "  const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "H4j5K6l7M8n9"].concat()
    );
    let core = line.trim();
    f.answer(
        "review 1",
        json!({"verdict":"blocked", "summary":"Evidence is missing.",
        "findings":[], "notVerified":[],
        "gaps":[{"what":"Missing evidence", "why":"Need context", "writerCloseable":false}]}),
    );
    f.answer(
        "review 2",
        json!({"verdict":"approved", "summary":format!("Quoted: {line}\r"),
        "findings":[{"id":"F1", "severity":"nit", "location":"value.mjs:2",
            "problem":format!("Quoted: \t{core}\r"), "consequence":"", "fix":"", "blocker":null}],
        "notVerified":[], "gaps":[]}),
    );
    let (waiting, _) = start_one(&f, &line);
    let id = waiting["runId"].as_str().unwrap();
    let question = f
        .events(id)
        .into_iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let digest = question["lines"][0]["digest"].as_str().unwrap();
    f.reply(id, &format!("allow\nline: value.mjs:2:{digest}"), 0);
    let gap_wait = f.flow(&["code-package", "--resume", id], 2);
    assert_eq!(gap_wait["stoppedAt"], "review gaps");
    f.reply(id, "g1-1: review again", 0);
    let result = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(result["approved"], true);
    let events = f.events(id);
    let review = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "review 2")
        .unwrap();
    assert_eq!(review["result"]["findings"][0]["location"], "value.mjs:2");
    assert!(f.request(id, "review 2")["prompt"]
        .as_str()
        .unwrap()
        .contains(core));
    assert!(!contains_text(&result, core));
    assert!(!contains_text(&json!(events), core));
}

#[test]
fn expert_round_review_scrubs_its_allowed_candidate_line() {
    let f = Fixture::new();
    let base = "export const value = 1;\n";
    let first = "export const value = 2;\n";
    let line = format!(
        "  const {} = \"{}\";",
        ["pass", "word"].concat(),
        ["fixture", "A8b7C6d5E4f3"].concat()
    );
    let core = line.trim();
    let proposed = format!("export const value = 3;\n{line}\n");
    let git = Git::new(&f.repo);
    f.answer(
        "write",
        patch(&git.blob_of(base.as_bytes()).unwrap(), first),
    );
    f.answer("review 1", json!({"verdict":"changes_requested", "summary":"Needs a correction.",
        "findings":[{"id":"F1", "severity":"important", "location":"value.mjs:1",
            "problem":"Incorrect value", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}],
        "notVerified":[], "gaps":[]}));
    f.answer(
        "expert round",
        patch(&git.blob_of(first.as_bytes()).unwrap(), &proposed),
    );
    f.answer(
        "review 2",
        json!({"verdict":"approved", "summary":format!("Quoted: {line}"),
        "findings":[{"id":"F2", "severity":"nit", "location":"value.mjs:2",
            "problem":format!("Quoted: \t{core}\r"), "consequence":"", "fix":"", "blocker":null}],
        "notVerified":[], "gaps":[]}),
    );
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"expert-scrub", "repo":f.repo, "brief":f.root.join("brief.md"),
        "mode":"expert", "isolated":true, "files":["value.mjs"], "rounds":1,
        "checks":["echo fixture"], "verify":[], "models":{
            "expertWriter":{"candidates":[model("fake-writer")]},
            "hardWriter":{"candidates":[model("fake-expert")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}})
        .to_string(),
    )
    .unwrap();
    let first_wait = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    assert_eq!(first_wait["stoppedAt"], "review round limit");
    let id = first_wait["runId"].as_str().unwrap();
    f.reply(id, "expert\ndirection: Check the boundary.", 0);
    let privacy_wait = f.flow(&["code-package", "--resume", id], 2);
    assert_eq!(privacy_wait["status"], "waiting");
    let question = f
        .events(id)
        .into_iter()
        .rev()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let digest = question["lines"][0]["digest"].as_str().unwrap();
    f.reply(id, &format!("allow\nline: value.mjs:2:{digest}"), 0);
    let result = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(result["approved"], true);
    let events = f.events(id);
    let review = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "review 2")
        .unwrap();
    assert_eq!(review["result"]["findings"][0]["location"], "value.mjs:2");
    assert!(f.request(id, "review 2")["prompt"]
        .as_str()
        .unwrap()
        .contains(core));
    for value in [
        &result,
        &json!(events),
        &f.flow(&["status", id], 0),
        &f.flow(&["status", id, "--handoff"], 0),
    ] {
        assert!(!contains_text(value, core));
    }
}

#[test]
fn choices_are_bound_to_the_run_and_the_unchanged_candidate() {
    let line = format!(
        "const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "Q1w2E3r4T5y6"].concat()
    );
    let first = Fixture::new();
    let second = Fixture::new();
    let (waiting, proposed) = start_one(&first, &line);
    let (other_waiting, _) = start_one(&second, &line);
    let id = waiting["runId"].as_str().unwrap();
    let other_id = other_waiting["runId"].as_str().unwrap();
    let question = first
        .events(id)
        .into_iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let other_question = second
        .events(other_id)
        .into_iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let digest = question["lines"][0]["digest"].as_str().unwrap();
    assert_ne!(
        digest,
        other_question["lines"][0]["digest"].as_str().unwrap()
    );
    let count = second.events(other_id).len();
    second.reply(other_id, &format!("allow\nline: value.mjs:2:{digest}"), 1);
    second.reply(other_id, "allow\nline: value.mjs:2:bad\nextra: x", 1);
    let bad = second.root.join("reply.txt");
    fs::write(&bad, [0xff, 0xfe]).unwrap();
    assert_eq!(
        second
            .flow_output(&["reply", other_id, "--file", bad.to_str().unwrap()])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(second.events(other_id).len(), count);
    first.reply(id, &format!("allow\nline: value.mjs:2:{digest}"), 0);
    let workspace = PathBuf::from(waiting["workspace"].as_str().unwrap());
    fs::write(
        workspace.join("value.mjs"),
        "export const changed = true;\n",
    )
    .unwrap();
    let stopped = first.flow(&["code-package", "--resume", id], 2);
    assert!(stopped["stoppedAt"]
        .as_str()
        .unwrap()
        .contains("candidate changed"));
    assert!(!first
        .events(id)
        .iter()
        .any(|event| event["step"] == "review 1"));
    fs::write(workspace.join("value.mjs"), proposed).unwrap();
    let completed = first.flow(&["code-package", "--resume", id], 0);
    assert_eq!(completed["approved"], true);
    assert_eq!(
        first
            .events(id)
            .iter()
            .filter(|event| event["answerType"] == "candidate privacy choice")
            .count(),
        1
    );
}

#[test]
fn allowed_round_replays_after_a_later_fix_and_interruption() {
    let f = Fixture::new();
    let line = format!(
        "const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "Y1z2A3b4C5d6"].concat()
    );
    let base = "export const value = 1;\n";
    let proposed = format!("{base}{line}\n");
    let fixed = "export const value = 2;\n";
    f.answer(
        "write",
        json!({"status":"done", "summary":"Edited the fixture.", "questions":[],
            "criteria":[], "changedFiles":[], "checks":[], "flowWrites":{"value.mjs":proposed}}),
    );
    f.answer(
        "review 1",
        json!({"verdict":"changes_requested", "summary":"Needs a correction.",
            "findings":[{"id":"F1", "severity":"important", "location":"value.mjs:1",
                "problem":"Incorrect value", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}],
            "notVerified":[], "gaps":[]}),
    );
    f.answer(
        "close 1",
        json!({"status":"done", "summary":"Corrected the fixture.", "questions":[],
            "criteria":[], "changedFiles":[], "checks":[], "flowWrites":{"value.mjs":fixed}}),
    );
    f.answer(
        "review 2",
        json!({"verdict":"approved", "summary":"Corrected.", "findings":[], "notVerified":[], "gaps":[]}),
    );
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"privacy-replay", "repo":f.repo, "brief":f.root.join("brief.md"),
        "mode":"agent", "isolated":true, "files":["value.mjs"], "rounds":2,
        "checks":["echo fixture"], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let original_head = f.git(&["rev-parse", "HEAD"]);
    let waiting = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    let id = waiting["runId"].as_str().unwrap();
    let question = f
        .events(id)
        .into_iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let digest = question["lines"][0]["digest"].as_str().unwrap();
    f.reply(id, &format!("allow\nline: value.mjs:2:{digest}"), 0);

    let bins = fixture_binaries::binaries();
    let interrupted = f
        .command(&bins.cli)
        .args(["flow", "code-package", "--resume", id])
        .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
        .env("ZODCHI_FLOW_CUT", "checks 2")
        .output()
        .unwrap();
    assert_eq!(
        interrupted.status.code(),
        Some(75),
        "{}",
        String::from_utf8_lossy(&interrupted.stderr)
    );
    let events = f.events(id);
    assert!(events
        .iter()
        .any(|event| event["kind"] == "done" && event["step"] == "apply close 1"));
    assert!(events
        .iter()
        .any(|event| event["kind"] == "done" && event["step"] == "checks 2"));
    assert!(!events.iter().any(|event| event["step"] == "review 2"));

    let done = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(done["approved"], true);
    assert_eq!(f.git(&["rev-parse", "HEAD"]), original_head);
    let events = f.events(id);
    for step in ["review 1", "close 1", "apply close 1", "review 2"] {
        assert_eq!(
            events
                .iter()
                .filter(|event| event["kind"] == "done" && event["step"] == step)
                .count(),
            1,
            "{step}"
        );
    }
    assert_eq!(
        events
            .iter()
            .filter(|event| event["answerType"] == "candidate privacy choice")
            .count(),
        1
    );
    assert!(!contains_text(&json!(events), &line));
}

#[test]
fn base_allowance_remains_separate_from_the_candidate_choice() {
    let f = Fixture::new();
    let old_line = format!(
        "const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "M1n2B3v4C5x6"].concat()
    );
    let new_line = format!(
        "const {} = \"{}\";",
        ["pass", "word"].concat(),
        ["fixture", "N7m8L9k0J1h2"].concat()
    );
    let base = format!("export const value = 1;\n{old_line}\n");
    fs::write(f.repo.join("value.mjs"), &base).unwrap();
    f.git(&["add", "value.mjs"]);
    f.git(&["commit", "-qm", "Add base fixture"]);
    let proposed = format!("{base}{new_line}\n");
    let git = Git::new(&f.repo);
    f.answer(
        "write",
        patch(&git.blob_of(base.as_bytes()).unwrap(), &proposed),
    );
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"privacy-gate", "repo":f.repo, "brief":f.root.join("brief.md"),
        "mode":"expert", "isolated":true, "files":["value.mjs"], "checks":[], "verify":[],
        "allowInputLines":["value.mjs:2"]})
        .to_string(),
    )
    .unwrap();
    let waiting = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    let id = waiting["runId"].as_str().unwrap();
    let question = f
        .events(id)
        .into_iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let lines = question["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["line"], 3);
    assert!(!contains_text(&question, &new_line));
    assert!(!f.events(id).iter().any(|event| event["step"] == "review 1"));
}

#[test]
fn a_writer_added_key_block_still_requires_an_explicit_line_choice() {
    let f = Fixture::new();
    let line = ["-----BEGIN ", "PRIVATE", " KEY-----"].concat();
    let end = ["-----END ", "PRIVATE", " KEY-----"].concat();
    let interior = "fixture material inside the block";
    let base = "export const value = 1;\n";
    let proposed = format!("{base}{line}\n");
    let git = Git::new(&f.repo);
    let mut answer = patch(&git.blob_of(base.as_bytes()).unwrap(), &proposed);
    answer["summary"] = json!(format!("{line}\n{interior}\n{end}"));
    f.answer("write", answer);
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"privacy-gate", "repo":f.repo, "brief":f.root.join("brief.md"),
            "mode":"expert", "isolated":true, "files":["value.mjs"], "checks":[], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let result = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    let id = result["runId"].as_str().unwrap();
    assert_eq!(result["status"], "waiting");
    assert!(!result.to_string().contains(&line));
    let events = f.events(id);
    assert!(!result.to_string().contains(interior));
    assert!(!json!(events).to_string().contains(interior));
    let write = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "write")
        .unwrap();
    let receipt = &write["result"]["writerReceipt"];
    let receipt_file = f
        .root
        .join("zodchi/flows")
        .join(id)
        .join(receipt["file"].as_str().unwrap());
    let saved: Value = serde_json::from_slice(&fs::read(receipt_file).unwrap()).unwrap();
    assert_eq!(receipt["sha256"], sha256_hex(saved.to_string()));
    let question = events
        .iter()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    assert_eq!(question["lines"].as_array().unwrap().len(), 1);
    assert_eq!(question["lines"][0]["line"], 2);
    assert!(!events.iter().any(|event| event["step"] == "review 1"));
}

#[test]
fn an_unapproved_base_line_never_enters_the_candidate_gate() {
    let f = Fixture::new();
    let line = format!(
        "const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "R1s2T3u4V5w6"].concat()
    );
    fs::write(
        f.repo.join("value.mjs"),
        format!("export const value = 1;\n{line}\n"),
    )
    .unwrap();
    f.git(&["add", "value.mjs"]);
    f.git(&["commit", "-qm", "Add base fixture"]);
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"privacy-gate", "repo":f.repo, "brief":f.root.join("brief.md"),
        "mode":"expert", "isolated":true, "files":["value.mjs"], "checks":[], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let refused = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    assert!(refused["runId"].is_null());
    assert!(refused["refused"].as_str().unwrap().contains("value.mjs:2"));
    assert!(!refused.to_string().contains(&line));
    assert!(!f.root.join("codex/fake-turns.jsonl").exists());
}

#[test]
fn agent_candidate_can_be_corrected_without_sending_the_withheld_line() {
    let f = Fixture::new();
    let line = format!(
        "const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "P3q4R5s6T7u8"].concat()
    );
    let base = "export const value = 1;\n";
    let proposed = format!("{base}{line}\n");
    f.answer(
        "write",
        json!({"status":"done", "summary":"Edited the fixture.", "questions":[],
            "criteria":[], "changedFiles":[], "checks":[], "flowWrites":{"value.mjs":proposed}}),
    );
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"privacy-agent", "repo":f.repo, "brief":f.root.join("brief.md"),
            "mode":"agent", "isolated":true, "files":["value.mjs"], "checks":[], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let original_head = f.git(&["rev-parse", "HEAD"]);
    let waiting = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    f.reply(id, "revise\nline: value.mjs:2", 0);
    let git = Git::new(&f.repo);
    f.answer(
        "privacy revise 1.0",
        patch(
            &git.blob_of(proposed.as_bytes()).unwrap(),
            "export const value = 2;\n",
        ),
    );
    let done = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(done["approved"], true);
    assert_eq!(f.git(&["rev-parse", "HEAD"]), original_head);
    let revision = f.request(id, "privacy revise 1.0");
    let prompt = revision["prompt"].as_str().unwrap();
    assert!(prompt.contains("value.mjs:2"));
    assert!(!prompt.contains(&line));
    assert!(!contains_text(&json!(f.events(id)), &line));
}

#[test]
fn batches_allow_and_revise_in_one_run_without_disclosing_the_lines() {
    let f = Fixture::new();
    let base = "export const value = 1;\n";
    let first = format!(
        "const {} = \"{}\";",
        ["to", "ken"].concat(),
        ["fixture", "A1b2C3d4E5f6"].concat()
    );
    let second = format!(
        "const {} = \"{}\";",
        ["pass", "word"].concat(),
        ["fixture", "G7h8I9j0K1l2"].concat()
    );
    let proposed = format!("{base}{first}\n{second}\n");
    let git = Git::new(&f.repo);
    f.answer(
        "write",
        patch(&git.blob_of(base.as_bytes()).unwrap(), &proposed),
    );
    let args = f.root.join("args.json");
    fs::write(&args, json!({"label":"privacy-gate", "repo":f.repo, "brief":f.root.join("brief.md"),
        "mode":"expert", "isolated":true, "files":["value.mjs"], "checks":["echo fixture"], "verify":[]}).to_string()).unwrap();
    let original_head = f.git(&["rev-parse", "HEAD"]);
    let waiting = f.flow(&["code-package", "--args", args.to_str().unwrap()], 2);
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let status = f.flow(&["status", id], 0);
    assert_eq!(status["answerForm"]["options"], json!(["allow", "revise"]));
    let events = f.events(id);
    let question = events
        .iter()
        .rev()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    let candidate = question["candidate"].as_str().unwrap();
    let lines = question["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["digest"], line_digest(id, candidate, &first));
    assert_eq!(lines[1]["digest"], line_digest(id, candidate, &second));
    for item in [&waiting, &status, &json!(events)] {
        assert!(!contains_text(item, &first) && !contains_text(item, &second));
    }
    assert!(!f.events(id).iter().any(|event| event["step"] == "review 1"));
    let before = f.events(id).len();
    let again = f.flow(&["code-package", "--resume", id], 2);
    assert_eq!(again["status"], "waiting");
    assert_eq!(f.events(id).len(), before);
    f.reply(id, "allow\nline: value.mjs:2:wrong", 1);
    assert_eq!(f.events(id).len(), before);
    f.reply(
        id,
        &format!(
            "allow\nline: value.mjs:2:{}",
            lines[0]["digest"].as_str().unwrap()
        ),
        0,
    );
    let partial = f.flow(&["code-package", "--resume", id], 2);
    assert_eq!(partial["status"], "waiting");
    assert!(!contains_text(&partial, &first));
    assert!(!contains_text(&partial, &second));
    let marker = format!(
        "[withheld line 2 {}]",
        sha256_hex(json!([id, "value.mjs", 2, sha256_hex(first.as_bytes())]).to_string())
    );
    let revised = format!("{base}{marker}\nexport const revised = true;\n");
    f.answer(
        "privacy revise 1.0",
        patch(&git.blob_of(proposed.as_bytes()).unwrap(), &revised),
    );
    f.reply(id, "revise\nline: value.mjs:3", 0);
    let bins = fixture_binaries::binaries();
    let interrupted = f
        .command(&bins.cli)
        .args(["flow", "code-package", "--resume", id])
        .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
        .env("ZODCHI_FLOW_CUT", "apply privacy revise 1.0")
        .output()
        .unwrap();
    assert_eq!(interrupted.status.code(), Some(75));
    let next = f.flow(&["code-package", "--resume", id], 2);
    assert_eq!(next["status"], "waiting");
    let after = f.events(id);
    let question = after
        .iter()
        .rev()
        .find(|event| event["reason"] == "candidate privacy choice")
        .unwrap();
    assert_ne!(question["candidate"], candidate);
    assert_eq!(question["lines"].as_array().unwrap().len(), 1);
    let new_digest = question["lines"][0]["digest"].as_str().unwrap();
    assert_ne!(new_digest, lines[0]["digest"].as_str().unwrap());
    f.reply(
        id,
        &format!(
            "allow\nline: value.mjs:2:{}",
            lines[0]["digest"].as_str().unwrap()
        ),
        1,
    );
    f.reply(id, &format!("allow\nline: value.mjs:2:{new_digest}"), 0);
    let done = f.flow(&["code-package", "--resume", id], 0);
    assert_eq!(done["approved"], true);
    assert_eq!(f.git(&["rev-parse", "HEAD"]), original_head);
    let events = f.events(id);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "done" && event["step"] == "privacy revise 1.0")
            .count(),
        1
    );
    assert!(events
        .iter()
        .any(|event| event["kind"] == "done" && event["step"] == "privacy 1.1 checks"));
    assert!(events
        .iter()
        .any(|event| event["kind"] == "done" && event["step"] == "review 1"));
    let revision = f.request(id, "privacy revise 1.0");
    let revision_request = revision["prompt"].as_str().unwrap();
    assert!(revision_request.contains("value.mjs:3"));
    assert!(revision_request.contains(&marker));
    assert!(!revision_request.contains(&first));
    assert!(!revision_request.contains(&second));
    let review = f.request(id, "review 1");
    let review_request = review["prompt"].as_str().unwrap();
    assert!(review_request.contains(&first));
    assert!(!review_request.contains(&second));
    assert!(!contains_text(&json!(events), &first));
    assert!(!contains_text(&json!(events), &second));
}

#[test]
fn base_withholding_reaches_review_and_modified_line_requires_choice() {
    for modify_hidden in [false, true] {
        let f = Fixture::new();
        let name = ["to", "ken"].concat();
        let value = ["fixture", "R4s5T6u7V8w9"].concat();
        let original = format!("const {name} = \"{value}\";");
        let base = format!("{original}\nexport const value = 1;\n");
        fs::write(f.repo.join("value.mjs"), &base).unwrap();
        f.git(&["add", "value.mjs"]);
        f.git(&["commit", "-qm", "Update fixture base"]);
        let replacement = ["fixture", "Z9y8X7w6V5u4"].concat();
        let proposed = if modify_hidden {
            format!("const {name} = \"{replacement}\";\nexport const value = 1;\n")
        } else {
            format!("{original}\nexport const value = 2;\n")
        };
        let blob = Git::new(&f.repo).blob_of(base.as_bytes()).unwrap();
        f.answer("write", patch(&blob, &proposed));
        let args = f.root.join("args.json");
        fs::write(
            &args,
            json!({"label":"base-screening", "repo":f.repo,
            "brief":f.root.join("brief.md"), "mode":"expert", "isolated":true,
            "files":["value.mjs"], "allowInputLines":["value.mjs:1"],
            "checks":["echo fixture"], "verify":[]})
            .to_string(),
        )
        .unwrap();
        let result = f.flow(
            &["code-package", "--args", args.to_str().unwrap()],
            if modify_hidden { 2 } else { 0 },
        );
        let id = result["runId"].as_str().unwrap();
        let events = f.events(id);
        let count = events
            .iter()
            .filter(|event| event["kind"] == "privacy" && event["action"] == "base line withheld")
            .count();
        let status = f.flow_output(&["status", id, "--operator"]);
        // A run waiting for the owner exits non-zero by design; only the text matters here.
        let text = String::from_utf8_lossy(&status.stdout);
        assert_eq!(
            text.lines()
                .filter(|line| *line == format!("privacy: {count} base lines withheld from review"))
                .count(),
            1
        );
        assert!(events.iter().any(|event| event["kind"] == "privacy"
            && event["action"] == "base line withheld"
            && event["file"] == "value.mjs"
            && event["line"] == 1
            && event["actor"] == "program"));
        if modify_hidden {
            assert!(events
                .iter()
                .any(|event| event["reason"] == "candidate privacy choice"));
        } else {
            assert_eq!(result["approved"], true);
            assert!(!events
                .iter()
                .any(|event| event["reason"] == "candidate privacy choice"));
            let request = f.request(id, "review 1");
            assert!(contains_text(&request, "[withheld line 1 "));
            assert!(!contains_text(&request, &original));
        }
    }
}

#[test]
fn deleted_comment_with_header_prefix_is_withheld_in_diff() {
    let f = Fixture::new();
    let name = ["to", "ken"].concat();
    let value = ["fixture", "A1b2C3d4E5f6"].concat();
    let original = format!("-- {name} = {value}");
    let base = format!("{original}\nexport const value = 1;\n");
    fs::write(f.repo.join("value.mjs"), &base).unwrap();
    f.git(&["add", "value.mjs"]);
    f.git(&["commit", "-qm", "Add fixture"]);
    let blob = Git::new(&f.repo).blob_of(base.as_bytes()).unwrap();
    f.answer("write", patch(&blob, "export const value = 2;\n"));
    let args = f.root.join("args.json");
    fs::write(
        &args,
        json!({"label":"deleted-screening", "repo":f.repo,
        "brief":f.root.join("brief.md"), "mode":"expert", "isolated":true,
        "files":["value.mjs"], "allowInputLines":["value.mjs:1"],
        "checks":["echo fixture"], "verify":[]})
        .to_string(),
    )
    .unwrap();
    let result = f.flow(&["code-package", "--args", args.to_str().unwrap()], 0);
    let request = f.request(result["runId"].as_str().unwrap(), "review 1");
    assert!(contains_text(&request, "[withheld line 1 "));
    assert!(!contains_text(&request, &original));
}
