//! Same-run owner revisions with an isolated repository and local fake model.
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
    fn new(final_severity: &str) -> Self {
        let root = checks::temp_dir("test", "brief-revise").unwrap();
        let repo = root.join("repo");
        for dir in [
            &repo,
            &root.join("codex/fake-flow"),
            &root.join("home"),
            &root.join("zodchi"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let f = Self { root, repo };
        fs::write(f.root.join("codex/fake-auth.json"), "{}").unwrap();
        f.git(&["init", "-q"]);
        fs::write(f.repo.join("limit.mjs"), "export const limit = 10;\n").unwrap();
        f.git(&["add", "limit.mjs"]);
        f.git(&["commit", "-qm", "Fixture source"]);
        f.answer("facts 1", json!({"facts": [{"claim": "The limit is ten.", "file": "repo1/limit.mjs", "line": 1, "quote": "export const limit = 10;"}], "unknowns": []}));
        f.answer("draft", draft("Original candidate."));
        f.answer("review", review("changes_requested", "important"));
        f.answer("fix", draft("First revised candidate."));
        f.answer(
            "review fix",
            review(
                if final_severity == "nit" {
                    "approved"
                } else {
                    "changes_requested"
                },
                final_severity,
            ),
        );
        f.answer("fix 2", draft("Owner revised candidate."));
        f.answer("review fix 2", review("approved", "nit"));
        f
    }
    fn command(&self, exe: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(exe.as_ref());
        cmd.current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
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
    fn flow(&self, args: &[&str], cut: Option<&str>, code: i32) -> Value {
        let bins = fixture_binaries::binaries();
        let mut command = self.command(&bins.cli);
        command
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex);
        if let Some(point) = cut {
            command.env("ZODCHI_FLOW_CUT", point);
        }
        let out = command.output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{:?}\n{}\n{}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if code == 75 {
            Value::Null
        } else {
            serde_json::from_slice(&out.stdout).unwrap()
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
    fn start(&self) -> String {
        let file = self.root.join("args.json");
        fs::write(&file, json!({"label":"limit", "goal":"Document the limit.", "repos":[self.repo], "out":self.root.join("brief.md"), "questions":[{"question":"Which value is exported?", "files":["limit.mjs"]}]}).to_string()).unwrap();
        let result = self.flow(&["design-brief", "--args", file.to_str().unwrap()], None, 2);
        assert_eq!(result["status"], "waiting", "{result}");
        assert_eq!(
            result["ownerDecisions"][0]["options"][1],
            "Revise with the owner's answer"
        );
        result["runId"].as_str().unwrap().to_owned()
    }
    fn reply(&self, id: &str, bytes: &[u8], code: i32) {
        let file = self.root.join("answer.txt");
        fs::write(&file, bytes).unwrap();
        if code == 0 {
            self.flow(&["reply", id, "--file", file.to_str().unwrap()], None, code);
        } else {
            let bins = fixture_binaries::binaries();
            let out = self
                .command(&bins.cli)
                .args(["flow", "reply", id, "--file", file.to_str().unwrap()])
                .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
                .output()
                .unwrap();
            assert!(!out.status.success());
        }
    }
    fn events(&self, id: &str) -> Vec<Value> {
        fs::read_to_string(self.root.join("zodchi/flows").join(id).join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }
    fn turns(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("codex/fake-turns.jsonl"))
            .unwrap()
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn draft(body: &str) -> Value {
    json!({"markdown": format!("# Limit\n\n## Review boundary\n{body}\n\n## Checks\nCheck the exported value."), "ownerDecisions": [], "unverified": []})
}
fn review(verdict: &str, severity: &str) -> Value {
    json!({"verdict": verdict, "summary": "Review complete.", "findings": [{"id":"F1", "severity":severity, "location":"limit.mjs:1", "problem":"State the expected limit explicitly."}], "notVerified":[]})
}
fn attachment<'a>(prompt: &'a str, name: &str) -> &'a str {
    prompt
        .split(&format!("<attachment path=\"{name}\">\n"))
        .nth(1)
        .unwrap()
        .split("\n</attachment>")
        .next()
        .unwrap()
}

#[test]
fn revise_replays_one_extra_pair_for_nits_and_important_findings() {
    for severity in ["nit", "important"] {
        let f = Fixture::new(severity);
        let id = f.start();
        let form = f.flow(&["status", &id], None, 0)["answerForm"].clone();
        let template = form["template"].as_str().unwrap();
        for part in [
            "accept",
            "revise",
            "answer:",
            "stop",
            "--answered",
            "--no-new-decisions",
            "Close command",
        ] {
            assert!(template.contains(part), "{template}");
        }
        let source = include_str!("../src/input.rs");
        for (constant, key) in [
            ("MAX_TEXT_CHARS", "maxChars"),
            ("MAX_INPUT_BYTES", "maxBytes"),
        ] {
            let line = source
                .lines()
                .find(|line| line.contains(&format!("const {constant}:")))
                .unwrap();
            let limit: u64 = line
                .split('=')
                .nth(1)
                .unwrap()
                .trim()
                .trim_end_matches(';')
                .replace('_', "")
                .parse()
                .unwrap();
            assert_eq!(form[key], limit);
            assert!(template.contains(&limit.to_string()));
        }
        for bad in [
            &b"revise"[..],
            &b"revise\nanswer: "[..],
            &b"revise\nanswer: yes\nextra: no"[..],
            &b"revise\nanswer: yes\nanswer: no"[..],
            &b"revise\0\nanswer: yes"[..],
            &b"revise\nanswer: \xff"[..],
        ] {
            let before = f.events(&id);
            f.reply(&id, bad, 2);
            assert_eq!(f.events(&id), before);
        }
        for bad in [
            format!(
                "revise\nanswer: {}",
                "x".repeat(form["maxChars"].as_u64().unwrap() as usize)
            ),
            format!(
                "revise\nanswer: {}",
                "💠".repeat(form["maxBytes"].as_u64().unwrap() as usize / 4 + 1)
            ),
        ] {
            let before = f.events(&id);
            f.reply(&id, bad.as_bytes(), 2);
            assert_eq!(f.events(&id), before);
        }
        f.reply(&id, b"revise\nanswer: Require an upper-bound check.", 0);
        f.flow(
            &["design-brief", "--resume", &id],
            Some("complete fix 2"),
            75,
        );
        let result = f.flow(&["design-brief", "--resume", &id], None, 0);
        assert_eq!(result["runId"], id);
        assert_eq!(result["approved"], true);
        let turns = f.turns();
        for step in ["fix 2", "review fix 2"] {
            assert_eq!(turns.iter().filter(|turn| turn["step"] == step).count(), 1);
            assert_eq!(
                f.events(&id)
                    .iter()
                    .filter(|event| event["kind"] == "done" && event["step"] == step)
                    .count(),
                1
            );
        }
        let prompt = |step: &str| {
            turns.iter().find(|turn| turn["step"] == step).unwrap()["prompt"]
                .as_str()
                .unwrap()
        };
        assert_eq!(
            attachment(prompt("fix 2"), "draft.md"),
            draft("First revised candidate.")["markdown"]
                .as_str()
                .unwrap()
        );
        assert!(attachment(prompt("fix 2"), "review.json").contains("expected limit"));
        assert!(attachment(prompt("fix 2"), "owner-answer.txt")
            .contains("Require an upper-bound check."));
        assert_eq!(
            attachment(prompt("review fix 2"), "brief.md"),
            draft("Owner revised candidate.")["markdown"]
                .as_str()
                .unwrap()
        );
        assert_eq!(
            f.flow(&["design-brief", "--resume", &id], None, 0)["runId"],
            id
        );
        assert_eq!(f.turns(), turns);
    }
}

#[test]
fn existing_accept_and_stop_finish_without_extra_pair() {
    for (answer, code, approved) in [
        ("Accept with clarifications", 0, true),
        ("Stop", 2, false),
        ("\n\nAccept with clarifications\n\n", 0, true),
        ("\n\naccept\n\n", 0, true),
        ("\n\nStop\n\n", 2, false),
    ] {
        let f = Fixture::new("nit");
        let id = f.start();
        f.reply(&id, answer.as_bytes(), 0);
        let result = f.flow(&["design-brief", "--resume", &id], None, code);
        assert_eq!(result["approved"], approved);
        assert!(!f.turns().iter().any(|turn| turn["step"] == "fix 2"));
    }
}

#[test]
fn structured_revision_accepts_outer_blank_lines_and_bom() {
    for answer in [
        "revise\nanswer: Use ten.\n\n",
        "\n\nrevise\nanswer: Use ten.",
        "\u{feff}revise\nanswer: Use ten.\n",
    ] {
        let f = Fixture::new("nit");
        let id = f.start();
        f.reply(&id, answer.as_bytes(), 0);
        let events = f.events(&id);
        let event = events
            .iter()
            .rev()
            .find(|event| event["kind"] == "rerun")
            .unwrap();
        assert_eq!(event["ownerAnswer"], "revise\nanswer: Use ten.");
        assert_eq!(event["parsedOwnerAnswer"]["choice"], "revise");
        assert_eq!(
            event["parsedOwnerAnswer"]["fields"]["answer"][0],
            "Use ten."
        );
    }
}

#[test]
fn important_findings_after_the_extra_review_do_not_offer_another_pair() {
    let f = Fixture::new("important");
    f.answer("review fix 2", review("changes_requested", "important"));
    let id = f.start();
    f.reply(&id, b"revise\nanswer: Clarify the check.", 0);
    let result = f.flow(&["design-brief", "--resume", &id], None, 2);
    assert_eq!(result["runId"], id);
    assert_eq!(result["verdict"], "changes_requested");
    assert_ne!(result["status"], "waiting");
    assert_eq!(
        f.turns()
            .iter()
            .filter(|turn| turn["step"] == "fix 2")
            .count(),
        1
    );
    assert_eq!(
        f.turns()
            .iter()
            .filter(|turn| turn["step"] == "review fix 2")
            .count(),
        1
    );
    assert!(!f.turns().iter().any(|turn| turn["step"] == "fix 3"));
}

#[test]
fn legacy_recorded_acceptance_replays_without_new_calls() {
    let f = Fixture::new("nit");
    let id = f.start();
    let before = f.turns();
    let (mut journal, _) =
        zodchi_flow_engine::journal::Journal::open(&f.root.join("zodchi"), &id).unwrap();
    journal.append(json!({"kind": "rerun", "step": "review clarifications", "ownerAnswer": "Accept with clarifications"})).unwrap();
    let result = f.flow(&["design-brief", "--resume", &id], None, 0);
    assert_eq!(result["approved"], true);
    assert_eq!(f.turns(), before);
}

#[test]
fn revision_of_first_review_uses_the_original_candidate() {
    let f = Fixture::new("nit");
    f.answer("review", review("approved", "nit"));
    let id = f.start();
    f.reply(&id, b"revise\nanswer: Clarify the expected value.", 0);
    let result = f.flow(&["design-brief", "--resume", &id], None, 0);
    assert_eq!(result["runId"], id);
    let turns = f.turns();
    assert!(!turns.iter().any(|turn| turn["step"] == "fix"));
    let prompt = turns.iter().find(|turn| turn["step"] == "fix 2").unwrap()["prompt"]
        .as_str()
        .unwrap();
    assert_eq!(
        attachment(prompt, "draft.md"),
        draft("Original candidate.")["markdown"].as_str().unwrap()
    );
}

fn blocked_review() -> Value {
    json!({"verdict":"blocked", "summary":"Cannot judge yet.", "findings":[],
        "notVerified":["Which limit applies?", "Who owns the check?"]})
}

#[test]
fn blocked_second_review_can_be_revised_with_the_owner_answer() {
    let f = Fixture::new("important");
    f.answer("review fix", blocked_review());
    let id = f.start();
    let waiting = f.flow(&["design-brief", "--resume", &id], None, 2);
    let question = waiting["question"].as_str().unwrap();
    assert!(
        question.contains("could not judge")
            && question.contains("Which limit applies?")
            && question.contains("Who owns the check?")
    );
    assert_eq!(waiting["facts"], 1);
    assert_eq!(
        waiting["review"]["notVerified"],
        blocked_review()["notVerified"]
    );
    f.reply(
        &id,
        b"revise\nanswer: The limit is ten and the owner is operations.",
        0,
    );
    let result = f.flow(&["design-brief", "--resume", &id], None, 0);
    assert_eq!(result["approved"], true);
    assert_eq!(result["review"]["verdict"], "approved");
    let turns = f.turns();
    let prompt = turns.iter().find(|turn| turn["step"] == "fix 2").unwrap()["prompt"]
        .as_str()
        .unwrap();
    assert!(attachment(prompt, "owner-answer.txt")
        .contains("The limit is ten and the owner is operations."));
    assert_eq!(
        turns
            .iter()
            .filter(|turn| turn["step"] == "fix 2" || turn["step"] == "review fix 2")
            .count(),
        2
    );
}

#[test]
fn blocked_review_accept_and_stop_match_existing_choices() {
    for (answer, code, approved) in [("accept", 0, true), ("stop", 2, false)] {
        let f = Fixture::new("important");
        f.answer("review fix", blocked_review());
        let id = f.start();
        f.reply(&id, answer.as_bytes(), 0);
        let result = f.flow(&["design-brief", "--resume", &id], None, code);
        assert_eq!(result["approved"], approved);
        assert!(!f.turns().iter().any(|turn| turn["step"] == "fix 2"));
    }
}

#[test]
fn first_blocked_review_asks_and_a_second_block_after_revision_finishes() {
    let f = Fixture::new("important");
    f.answer("review", blocked_review());
    f.answer("review fix 2", blocked_review());
    let id = f.start();
    let waiting = f.flow(&["design-brief", "--resume", &id], None, 2);
    assert!(waiting["question"]
        .as_str()
        .unwrap()
        .contains("Who owns the check?"));
    f.reply(&id, b"revise\nanswer: Operations owns it.", 0);
    let result = f.flow(&["design-brief", "--resume", &id], None, 2);
    assert_eq!(result["approved"], false);
    assert_eq!(result["review"]["verdict"], "blocked");
    assert_ne!(result["status"], "waiting");
    assert!(!f
        .turns()
        .iter()
        .any(|turn| turn["step"] == "fix" || turn["step"] == "fix 3"));
}

#[test]
fn blocked_question_shortens_entries_without_changing_the_review() {
    let f = Fixture::new("important");
    let long = format!("{} END-MARKER", "a".repeat(400));
    let mut review = blocked_review();
    review["notVerified"] = json!([long]);
    f.answer("review", review);
    let id = f.start();
    let waiting = f.flow(&["design-brief", "--resume", &id], None, 2);
    assert!(!waiting["question"].as_str().unwrap().contains("END-MARKER"));
    assert!(waiting["question"].as_str().unwrap().contains('…'));
    assert_eq!(waiting["review"]["notVerified"][0], long);
    f.reply(&id, b"stop", 0);
    let result = f.flow(&["design-brief", "--resume", &id], None, 2);
    assert_eq!(result["review"]["notVerified"][0], long);
}

#[test]
fn screened_review_is_reported_without_removed_text() {
    let f = Fixture::new("important");
    fs::write(
        f.root.join("zodchi/private-words.txt"),
        "fixturesecretword\n",
    )
    .unwrap();
    let mut review = blocked_review();
    review["summary"] = json!("fixturesecretword hidden summary");
    review["notVerified"] = json!(["Which limit applies?", "fixturesecretword hidden question"]);
    f.answer("review fix", review);
    let id = f.start();
    let waiting = f.flow(&["design-brief", "--resume", &id], None, 2);
    let question = waiting["question"].as_str().unwrap();
    assert!(
        question.contains("2 field(s)")
            && question.contains("summary")
            && question.contains("notVerified[2]")
            && question.contains("private-word")
    );
    assert!(!waiting.to_string().contains("fixturesecretword"));
    f.reply(&id, b"revise\nanswer: The limit is ten.", 0);
    let result = f.flow(&["design-brief", "--resume", &id], None, 0);
    let notice = result["reviewScreening"].as_str().unwrap();
    assert!(
        notice.contains("2 field(s)")
            && notice.contains("summary")
            && notice.contains("notVerified[2]")
    );
    assert!(!result.to_string().contains("fixturesecretword"));
    let turns = f.turns();
    let fix = turns.iter().find(|turn| turn["step"] == "fix 2").unwrap();
    assert!(!fix["prompt"]
        .as_str()
        .unwrap()
        .contains("fixturesecretword"));
}

#[test]
fn screened_owner_decisions_report_fields_and_request_rephrasing() {
    let f = Fixture::new("nit");
    let private_word = ["fixture", "hidden", "marker"].concat();
    fs::write(
        f.root.join("zodchi/private-words.txt"),
        format!("{private_word}\n"),
    )
    .unwrap();
    let hidden = ["api", "_key", " = ", "\"fixture", "-value\""].concat();
    let mut candidate = draft("Original candidate.");
    candidate["ownerDecisions"] = json!([
        {"question": format!("{private_word}\n{hidden}"), "options": ["One", "Two"], "default": "One"},
        {"question": "Which option?", "options": ["One", hidden], "default": "One"},
        {"question": format!("Which scope?\n{private_word}"), "options": ["One", "Two"], "default": "One"},
        {"question": "Which clean option?", "options": ["One", "Two"], "default": "One"}
    ]);
    f.answer("draft", candidate);
    let file = f.root.join("args.json");
    fs::write(&file, json!({"label":"limit", "goal":"Document the limit.", "repos":[f.repo], "out":f.root.join("brief.md"), "questions":[{"question":"Which value is exported?", "files":["limit.mjs"]}]}).to_string()).unwrap();
    let waiting = f.flow(&["design-brief", "--args", file.to_str().unwrap()], None, 2);
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(
        waiting["ownerDecisions"][0]["question"],
        "Question 1 withheld by screening."
    );
    assert_eq!(waiting["ownerDecisions"][0]["screened"], true);
    assert_eq!(waiting["ownerDecisions"][1]["options"], json!(["One"]));
    assert_eq!(waiting["ownerDecisions"][1]["screened"], true);
    assert_eq!(waiting["ownerDecisions"][1]["withheldOptions"], 1);
    assert_eq!(waiting["ownerDecisions"][2]["question"], "Which scope?\n");
    assert!(waiting["ownerDecisions"][2]["screened"].is_null());
    assert!(waiting["ownerDecisions"][3]["screened"].is_null());
    let next = "Rephrase each screened owner decision in your reply.";
    assert_eq!(waiting["next"], next);
    let question = waiting["question"].as_str().unwrap();
    let notice = waiting["decisionScreening"].as_str().unwrap();
    assert!(question.contains(next) && question.contains(notice));
    assert!(
        notice.contains("3 field(s)")
            && notice.contains("ownerDecisions[1].question (credential, private-word)")
    );
    assert!(
        notice.contains("ownerDecisions[2].options[2]")
            && notice.contains("ownerDecisions[3].question")
    );
    assert!(!question.contains("[removed by screening:"));
    let id = waiting["runId"].as_str().unwrap();
    let events = f.events(id);
    let event = events
        .iter()
        .rev()
        .find(|event| event["kind"] == "waiting")
        .unwrap();
    assert_eq!(event["question"], waiting["question"]);
    let hidden_value = ["fixture", "-value"].concat();
    for serialized in [waiting.to_string(), serde_json::to_string(&events).unwrap()] {
        assert!(!serialized.contains(&private_word));
        assert!(!serialized.contains(&hidden_value));
    }
    let repeated = f.flow(&["design-brief", "--resume", id], None, 2);
    assert_eq!(repeated["question"], waiting["question"]);
    assert_eq!(repeated["decisionScreening"], waiting["decisionScreening"]);
}

#[test]
fn approved_review_reports_screening_and_clean_approval_is_unchanged() {
    for screened in [false, true] {
        let f = Fixture::new("nit");
        fs::write(
            f.root.join("zodchi/private-words.txt"),
            "fixturesecretword\n",
        )
        .unwrap();
        f.answer("review", json!({"verdict":"approved", "summary": if screened { "fixturesecretword hidden" } else { "Clear." }, "findings":[], "notVerified":[]}));
        let file = f.root.join("args.json");
        fs::write(&file, json!({"label":"limit", "goal":"Document the limit.", "repos":[f.repo], "out":f.root.join("brief.md"), "questions":[{"question":"Which value is exported?", "files":["limit.mjs"]}]}).to_string()).unwrap();
        let result = f.flow(&["design-brief", "--args", file.to_str().unwrap()], None, 0);
        assert_eq!(result["approved"], true);
        assert_ne!(result["status"], "waiting");
        if screened {
            assert!(result["reviewScreening"]
                .as_str()
                .unwrap()
                .contains("summary"));
            assert!(!result.to_string().contains("fixturesecretword"));
        } else {
            assert!(result["reviewScreening"].is_null());
        }
    }
}
