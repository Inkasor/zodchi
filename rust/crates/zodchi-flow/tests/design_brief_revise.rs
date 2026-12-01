//! Design-brief review decisions and three process-boundary scenarios.

use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use zodchi_flow_design_brief::{design_review_action, DesignReviewAction as Action};
use zodchi_flow_engine::checks;

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

// `fixture_binaries` builds the fixture programs from the checkout of its parent module.
fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

const CLARIFICATIONS: &str = "review clarifications";
const FINDINGS_QUESTION: &str = "Review findings remain. How should the brief proceed?";
const BLOCKED_QUESTION: &str = "The reviewer could not judge the brief.\n\
- Which limit applies?\n- Who owns the check?\nHow should the brief proceed?";

fn draft(body: &str) -> Value {
    json!({"markdown": format!("# Limit\n\n## Review boundary\n{body}\n\n## Checks\nCheck the exported value."), "ownerDecisions": [], "unverified": []})
}

fn review(verdict: &str, severity: &str) -> Value {
    json!({"verdict": verdict, "summary": "Review complete.", "findings": [{"id": "F1", "severity": severity, "location": "limit.mjs:1", "problem": "State the expected limit explicitly."}], "notVerified": []})
}

fn blocked_review() -> Value {
    json!({"verdict": "blocked", "summary": "Cannot judge yet.", "findings": [],
        "notVerified": ["Which limit applies?", "Who owns the check?"]})
}

fn step_map(value: Value) -> Map<String, Value> {
    let Value::Object(steps) = value else {
        panic!("expected completed steps");
    };
    steps
}

fn receipt(answer: &str) -> Value {
    json!({"kind": "rerun", "step": CLARIFICATIONS, "ownerAnswer": answer})
}

fn wait(draft: &'static str, review: &'static str, question: &str) -> Action {
    Action::WaitForClarifications {
        draft,
        review,
        question: question.to_owned(),
    }
}

fn finish(
    draft: &'static str,
    review: &'static str,
    approved: bool,
    stopped_by_owner: bool,
    review_screening: Option<&str>,
) -> Action {
    Action::Finish {
        draft,
        review,
        approved,
        stopped_by_owner,
        review_screening: review_screening.map(str::to_owned),
    }
}

#[test]
fn review_revision_contract() {
    let initial_review = review("changes_requested", "important");
    let original = draft("Original candidate.");
    let fixed = draft("First revised candidate.");
    let owner_draft = draft("Owner revised candidate.");
    let answer = "revise\nanswer: Require an upper-bound check.";
    let events = [receipt(&format!("\n\n{answer}\n\n"))];

    let mut ordinary = step_map(json!({"draft": original, "review": initial_review}));
    assert_eq!(design_review_action(&Map::new(), &[]), Action::Draft);
    assert_eq!(
        design_review_action(&step_map(json!({"draft": original})), &[]),
        Action::Review
    );
    assert_eq!(design_review_action(&ordinary, &events), Action::Fix);
    ordinary.insert("fix".into(), fixed.clone());
    assert_eq!(design_review_action(&ordinary, &events), Action::ReviewFix);

    for (name, mut steps, draft_step, review_step, question) in [
        (
            "first nit",
            step_map(json!({"draft": original, "review": review("approved", "nit")})),
            "draft",
            "review",
            FINDINGS_QUESTION,
        ),
        (
            "first blocked",
            step_map(json!({"draft": original, "review": blocked_review()})),
            "draft",
            "review",
            BLOCKED_QUESTION,
        ),
        (
            "second nit",
            step_map(json!({"draft": original, "review": initial_review,
                "fix": fixed, "review fix": review("approved", "nit")})),
            "fix",
            "review fix",
            FINDINGS_QUESTION,
        ),
        (
            "second important",
            step_map(json!({"draft": original, "review": initial_review,
                "fix": fixed, "review fix": initial_review})),
            "fix",
            "review fix",
            FINDINGS_QUESTION,
        ),
        (
            "second blocked",
            step_map(json!({"draft": original, "review": initial_review,
                "fix": fixed, "review fix": blocked_review()})),
            "fix",
            "review fix",
            BLOCKED_QUESTION,
        ),
    ] {
        assert_eq!(
            design_review_action(&steps, &[]),
            wait(draft_step, review_step, question),
            "{name}"
        );
        assert_eq!(
            design_review_action(&steps, &events),
            Action::Fix2 {
                draft: draft_step,
                review: review_step,
                owner_answer: answer.to_owned(),
            },
            "{name}"
        );

        let mut unresolved = owner_draft.clone();
        unresolved["ownerDecisions"] =
            json!([{"question": "Which check?", "options": ["One", "Two"], "default": "One"}]);
        steps.insert("fix 2".into(), unresolved);
        assert_eq!(
            design_review_action(&steps, &events),
            Action::WaitForDraft("fix 2"),
            "{name}"
        );
        steps.insert("fix 2".into(), owner_draft.clone());
        assert_eq!(
            design_review_action(&steps, &events),
            Action::ReviewFix2 {
                previous_review: review_step,
            },
            "{name}"
        );

        for (final_review, approved) in [
            (review("approved", "nit"), true),
            (review("changes_requested", "important"), false),
            (blocked_review(), false),
        ] {
            let verdict = final_review["verdict"].as_str().unwrap().to_owned();
            steps.insert("review fix 2".into(), final_review.clone());
            assert_eq!(
                design_review_action(&steps, &events),
                finish("fix 2", "review fix 2", approved, false, None),
                "{name}: {verdict}"
            );
            assert_eq!(steps.get("review fix 2"), Some(&final_review));
        }
    }
}

#[test]
fn review_owner_reply_contract() {
    for (name, follow_up, question) in [
        ("nit", review("approved", "nit"), FINDINGS_QUESTION),
        (
            "important",
            review("changes_requested", "important"),
            FINDINGS_QUESTION,
        ),
        ("blocked", blocked_review(), BLOCKED_QUESTION),
    ] {
        let steps = step_map(json!({
            "draft": draft("Original candidate."), "review": review("changes_requested", "important"),
            "fix": draft("First revised candidate."), "review fix": follow_up,
        }));
        for (answer, approved, stopped) in [
            ("Accept with clarifications", true, false),
            ("\n\nAccept with clarifications\n\n", true, false),
            ("accept", true, false),
            ("\n\naccept\n\n", true, false),
            ("Stop", false, true),
            ("\n\nStop\n\n", false, true),
            ("stop", false, true),
        ] {
            assert_eq!(
                design_review_action(&steps, &[receipt(answer)]),
                finish("fix", "review fix", approved, stopped, None),
                "{name}: {answer:?}"
            );
        }

        let unrelated = json!({"kind": "rerun", "step": "fix", "ownerAnswer": "accept"});
        let not_a_reply =
            json!({"kind": "waiting", "step": CLARIFICATIONS, "ownerAnswer": "accept"});
        assert_eq!(
            design_review_action(&steps, &[unrelated.clone(), not_a_reply.clone()]),
            wait("fix", "review fix", question),
            "{name}"
        );
        assert_eq!(
            design_review_action(
                &steps,
                &[receipt("accept"), receipt("stop"), unrelated, not_a_reply],
            ),
            finish("fix", "review fix", false, true, None),
            "{name}: latest matching receipt wins"
        );
    }
}

#[test]
fn blocked_question_contract_preserves_the_review() {
    let long = format!("{} END-MARKER", "a".repeat(400));
    let mut blocked = blocked_review();
    blocked["notVerified"] = json!([long]);
    let steps = step_map(json!({"draft": draft("Original candidate."), "review": blocked}));
    let expected = format!(
        "The reviewer could not judge the brief.\n- {}…\nHow should the brief proceed?",
        "a".repeat(300)
    );

    let action = design_review_action(&steps, &[]);
    assert_eq!(action, wait("draft", "review", &expected));
    let Action::WaitForClarifications { review, .. } = action else {
        unreachable!();
    };
    assert_eq!(steps.get(review).unwrap()["notVerified"][0], long);

    let action = design_review_action(&steps, &[receipt("stop")]);
    assert_eq!(action, finish("draft", "review", false, true, None));
    let Action::Finish { review, .. } = action else {
        unreachable!();
    };
    assert_eq!(steps.get(review).unwrap()["notVerified"][0], long);
}

#[test]
fn direct_approval_screening_contract() {
    let clean = json!({"verdict": "approved", "summary": "Clear.",
        "findings": [], "notVerified": []});
    let screened = json!({"verdict": "approved",
        "summary": "[removed by screening: private-word]", "findings": [], "notVerified": [],
        "rejectedLines": [{"field": "summary", "line": 1, "reason": "private-word"}]});
    for (review, notice) in [
        (clean, None),
        (
            screened,
            Some("Review screening removed text from 1 field(s): review: summary (private-word)."),
        ),
    ] {
        let steps = step_map(json!({"draft": draft("Original candidate."), "review": review}));
        assert_eq!(
            design_review_action(&steps, &[]),
            finish("draft", "review", true, false, notice)
        );
    }
}

// Keep the existing local fixture for the design-brief-specific cut and byte replies.
// The shared harness's resume_with_cut targets code-package.
struct Fixture {
    root: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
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
        f.answer("review fix", review("approved", "nit"));
        f.answer("fix 2", draft("Owner revised candidate."));
        f.answer("review fix 2", review("approved", "nit"));
        f
    }

    fn command(&self, exe: impl AsRef<Path>) -> Command {
        let checkout = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap();
        let mut cmd = Command::new(exe.as_ref());
        cmd.current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout.join("roles"))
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

    fn cli(&self) -> Command {
        let bins = fixture_binaries::binaries();
        let mut cmd = self.command(&bins.cli);
        cmd.arg("flow").env("ZODCHI_CODEX_BIN", &bins.flow_codex);
        cmd
    }

    fn flow(&self, args: &[&str], cut: Option<&str>, code: i32) -> Value {
        let mut cmd = self.cli();
        cmd.args(args);
        if let Some(point) = cut {
            cmd.env("ZODCHI_FLOW_CUT", point);
        }
        let out = cmd.output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}\n{}\n{}",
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

    fn start(&self) -> Value {
        let file = self.root.join("args.json");
        fs::write(
            &file,
            json!({"label": "limit", "goal": "Document the limit.", "repos": [self.repo],
            "out": self.root.join("brief.md"),
            "questions": [{"question": "Which value is exported?", "files": ["limit.mjs"]}]})
            .to_string(),
        )
        .unwrap();
        self.flow(&["design-brief", "--args", file.to_str().unwrap()], None, 2)
    }

    fn resume(&self, id: &str, code: i32) -> Value {
        self.flow(&["design-brief", "--resume", id], None, code)
    }

    fn reply(&self, id: &str, bytes: &[u8], valid: bool) {
        let file = self.root.join("answer.txt");
        fs::write(&file, bytes).unwrap();
        let args = ["reply", id, "--file", file.to_str().unwrap()];
        if valid {
            self.flow(&args, None, 0);
        } else {
            let out = self.cli().args(args).output().unwrap();
            assert!(!out.status.success(), "invalid reply accepted: {bytes:?}");
        }
    }

    fn append(&self, id: &str, event: Value) {
        let (mut journal, _) =
            zodchi_flow_engine::journal::Journal::open(&self.root.join("zodchi"), id).unwrap();
        journal.append(event).unwrap();
    }

    fn events(&self, id: &str) -> Vec<Value> {
        rows(&self.root.join("zodchi/flows").join(id).join("events.jsonl"))
    }

    fn turns(&self) -> Vec<Value> {
        rows(&self.root.join("codex/fake-turns.jsonl"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn rows(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect()
}

fn clarification_id(waiting: &Value) -> &str {
    assert_eq!(waiting["status"], "waiting", "{waiting}");
    assert_eq!(
        waiting["ownerDecisions"][0]["options"][1],
        "Revise with the owner's answer"
    );
    waiting["runId"].as_str().unwrap()
}

fn assert_recorded_revision(f: &Fixture, id: &str, answer: &str) {
    let events = f.events(id);
    let event = events
        .iter()
        .rfind(|event| event["kind"] == "rerun")
        .unwrap();
    assert_eq!(event["step"], CLARIFICATIONS);
    assert_eq!(event["ownerAnswer"], format!("revise\nanswer: {answer}"));
    assert_eq!(event["parsedOwnerAnswer"]["choice"], "revise");
    assert_eq!(event["parsedOwnerAnswer"]["fields"]["answer"][0], answer);
}

fn turn_prompt<'a>(turns: &'a [Value], step: &str) -> &'a str {
    turns.iter().find(|turn| turn["step"] == step).unwrap()["prompt"]
        .as_str()
        .unwrap()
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
fn screened_second_review_revision_survives_a_cut() {
    let f = Fixture::new();
    let private_word = "fixturesecretword";
    fs::write(
        f.root.join("zodchi/private-words.txt"),
        format!("{private_word}\n"),
    )
    .unwrap();
    let mut blocked = blocked_review();
    blocked["summary"] = json!(format!(
        "State the expected limit explicitly.\n{private_word} hidden summary"
    ));
    blocked["notVerified"] = json!([
        "Which limit applies?",
        format!("{private_word} hidden question"),
        "Who owns the check?"
    ]);
    f.answer("review fix", blocked);

    let waiting = f.start();
    let id = clarification_id(&waiting);
    let question = waiting["question"].as_str().unwrap();
    for text in [
        "could not judge",
        "Which limit applies?",
        "Who owns the check?",
        "2 field(s)",
        "summary",
        "notVerified[2]",
        "private-word",
    ] {
        assert!(question.contains(text), "{question}");
    }
    assert_eq!(waiting["facts"], 1);
    assert_eq!(
        waiting["review"]["notVerified"],
        blocked_review()["notVerified"]
    );
    assert!(!waiting.to_string().contains(private_word));

    let status = f.flow(&["status", id], None, 0);
    let form = &status["answerForm"];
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
    for (constant, key) in [
        ("MAX_TEXT_CHARS", "maxChars"),
        ("MAX_INPUT_BYTES", "maxBytes"),
    ] {
        let line = include_str!("../src/input.rs")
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

    let over_chars = format!(
        "revise\nanswer: {}",
        "x".repeat(form["maxChars"].as_u64().unwrap() as usize)
    );
    let over_bytes = format!(
        "revise\nanswer: {}",
        "💠".repeat(form["maxBytes"].as_u64().unwrap() as usize / 4 + 1)
    );
    for bad in [
        &b"revise"[..],
        &b"revise\nanswer: "[..],
        &b"revise\nanswer: yes\nextra: no"[..],
        &b"revise\nanswer: yes\nanswer: no"[..],
        &b"revise\0\nanswer: yes"[..],
        &b"revise\nanswer: \xff"[..],
        over_chars.as_bytes(),
        over_bytes.as_bytes(),
    ] {
        let before = f.events(id);
        f.reply(id, bad, false);
        assert_eq!(f.events(id), before);
    }

    let answer = "The limit is ten and the owner is operations. Require an upper-bound check.";
    f.reply(
        id,
        format!("\u{feff}revise\nanswer: {answer}\n\n").as_bytes(),
        true,
    );
    assert_recorded_revision(&f, id, answer);
    f.flow(
        &["design-brief", "--resume", id],
        Some("complete fix 2"),
        75,
    );
    let result = f.resume(id, 0);
    assert_eq!(result["runId"], id);
    assert_eq!(result["approved"], true);
    assert_eq!(result["review"]["verdict"], "approved");
    let notice = result["reviewScreening"].as_str().unwrap();
    for text in ["2 field(s)", "summary", "notVerified[2]"] {
        assert!(notice.contains(text), "{notice}");
    }
    assert!(!result.to_string().contains(private_word));

    let turns = f.turns();
    let events = f.events(id);
    for step in ["fix 2", "review fix 2"] {
        assert_eq!(turns.iter().filter(|turn| turn["step"] == step).count(), 1);
        assert_eq!(
            events
                .iter()
                .filter(|event| event["kind"] == "done" && event["step"] == step)
                .count(),
            1
        );
    }
    let fix = turn_prompt(&turns, "fix 2");
    assert_eq!(
        attachment(fix, "draft.md"),
        draft("First revised candidate.")["markdown"]
            .as_str()
            .unwrap()
    );
    assert!(attachment(fix, "review.json").contains("expected limit"));
    assert!(attachment(fix, "owner-answer.txt").contains(answer));
    assert!(!fix.contains(private_word));
    assert_eq!(
        attachment(turn_prompt(&turns, "review fix 2"), "brief.md"),
        draft("Owner revised candidate.")["markdown"]
            .as_str()
            .unwrap()
    );
    assert_eq!(f.resume(id, 0)["runId"], id);
    assert_eq!(f.turns(), turns);
}

#[test]
fn first_blocked_review_revises_original_and_finishes_blocked() {
    let f = Fixture::new();
    let long = format!("{} END-MARKER", "a".repeat(400));
    let mut blocked = blocked_review();
    blocked["notVerified"]
        .as_array_mut()
        .unwrap()
        .push(json!(long));
    f.answer("review", blocked.clone());
    f.answer("review fix 2", blocked);

    let waiting = f.start();
    let id = clarification_id(&waiting);
    let question = waiting["question"].as_str().unwrap();
    assert!(question.contains("Who owns the check?"));
    assert!(question.contains('…'));
    assert!(!question.contains("END-MARKER"));
    assert_eq!(waiting["review"]["notVerified"][2], long);

    f.reply(id, b"\n\nrevise\nanswer: Operations owns it.", true);
    assert_recorded_revision(&f, id, "Operations owns it.");
    let result = f.resume(id, 2);
    assert_eq!(result["runId"], id);
    assert_eq!(result["approved"], false);
    assert_eq!(result["verdict"], "changes_requested");
    assert_eq!(result["review"]["verdict"], "blocked");
    assert_eq!(result["review"]["notVerified"][2], long);
    assert_ne!(result["status"], "waiting");

    let turns = f.turns();
    assert!(!turns
        .iter()
        .any(|turn| turn["step"] == "fix" || turn["step"] == "fix 3"));
    for step in ["fix 2", "review fix 2"] {
        assert_eq!(turns.iter().filter(|turn| turn["step"] == step).count(), 1);
    }
    assert_eq!(
        attachment(turn_prompt(&turns, "fix 2"), "draft.md"),
        draft("Original candidate.")["markdown"].as_str().unwrap()
    );
}

#[test]
fn screened_decisions_are_journaled_and_legacy_acceptance_replays() {
    let f = Fixture::new();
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
    f.answer("review", review("approved", "nit"));

    let waiting = f.start();
    assert_eq!(waiting["status"], "waiting");
    let decisions = &waiting["ownerDecisions"];
    assert_eq!(
        decisions[0]["question"],
        "Question 1 withheld by screening."
    );
    assert_eq!(decisions[0]["screened"], true);
    assert_eq!(decisions[1]["options"], json!(["One"]));
    assert_eq!(decisions[1]["screened"], true);
    assert_eq!(decisions[1]["withheldOptions"], 1);
    assert_eq!(decisions[2]["question"], "Which scope?\n");
    assert!(decisions[2]["screened"].is_null());
    assert!(decisions[3]["screened"].is_null());
    let next = "Rephrase each screened owner decision in your reply.";
    assert_eq!(waiting["next"], next);
    let question = waiting["question"].as_str().unwrap();
    let notice = waiting["decisionScreening"].as_str().unwrap();
    assert!(question.contains(next) && question.contains(notice));
    for text in [
        "3 field(s)",
        "ownerDecisions[1].question (credential, private-word)",
        "ownerDecisions[2].options[2]",
        "ownerDecisions[3].question",
    ] {
        assert!(notice.contains(text), "{notice}");
    }
    assert!(!question.contains("[removed by screening:"));
    let id = waiting["runId"].as_str().unwrap();
    let events = f.events(id);
    let event = events
        .iter()
        .rfind(|event| event["kind"] == "waiting")
        .unwrap();
    assert_eq!(event["question"], waiting["question"]);
    let hidden_value = ["fixture", "-value"].concat();
    for serialized in [waiting.to_string(), serde_json::to_string(&events).unwrap()] {
        assert!(!serialized.contains(&private_word));
        assert!(!serialized.contains(&hidden_value));
    }
    let repeated = f.resume(id, 2);
    assert_eq!(repeated["question"], waiting["question"]);
    assert_eq!(repeated["decisionScreening"], waiting["decisionScreening"]);

    // Fixture setup: close the draft's choices to reach the review gate in this same run.
    f.append(
        id,
        json!({"kind": "rerun", "step": "draft",
        "ownerAnswer": "Record open choices as assumptions.", "noNewDecisions": true}),
    );
    let waiting = f.resume(id, 2);
    assert_eq!(clarification_id(&waiting), id);
    let before = f.turns();

    // Replay a legacy receipt, deliberately without parsedOwnerAnswer.
    f.append(id, receipt("Accept with clarifications"));
    let result = f.resume(id, 0);
    assert_eq!(result["runId"], id);
    assert_eq!(result["approved"], true);
    assert_eq!(f.turns(), before);
}
