use super::{require_workflow, Entry, Launch};
use crate::{
    input::{self, Reply, ReplyRun},
    journal::Journal,
    Exit,
};
use serde_json::{json, Value};
use std::path::Path;
use zodchi_core::{
    config::Config,
    util::{fail, GatewayError, Result},
};
use zodchi_flow_branch_review as workflow;
use zodchi_flow_engine::{
    answer_form::{AnswerForm, Choice, Field, FieldType},
    git::Git,
    input_common::Scrubber,
    review_source,
};

const PRIVACY_STEP: &str = "review privacy";

pub(super) const ENTRY: Entry = Entry {
    dry_run: Some(|args| workflow::dry_run(args, require_workflow)),
    project_handoff: Some(workflow::project_handoff),
    answer_form: Some(answer_form),
    handle_reply: Some(handle_reply),
    ..Entry::new(workflow::NAME, "2", start, workflow::resume)
};

pub fn start(args: &Value, launch: Option<Launch>) -> Result<Exit> {
    workflow::start(args, launch, require_workflow)
}

fn answer_form(id: &str, _run: &Value, waiting: &Value) -> Option<AnswerForm> {
    if waiting["step"] != PRIVACY_STEP {
        return None;
    }
    let choice = |name: &str, description: &str, fields| Choice {
        name: name.into(),
        description: description.into(),
        argument: None,
        fields,
    };
    Some(AnswerForm {
        choices: vec![
            choice(
                "allow",
                "Include the listed lines in this review",
                vec![Field {
                    name: "line".into(),
                    description: "file:line:digest".into(),
                    kind: FieldType::Text,
                    required: true,
                    repeated: true,
                }],
            ),
            choice(
                "stop",
                "Stop this review; optional explanation lines may follow",
                vec![],
            ),
        ],
        command: ["zodchi", "flow", "reply", id, "--file", "<answer.txt>"]
            .into_iter()
            .map(String::from)
            .collect(),
        flags: vec![],
        close_command: Some(
            ["zodchi", "flow", "close", id, "--reason", "<text>"]
                .into_iter()
                .map(String::from)
                .collect(),
        ),
    })
}

fn handle_reply(journal: &mut Journal, target: &ReplyRun<'_>, reply: &Reply<'_>) -> Result<Exit> {
    journal.load()?;
    input::check_reply_open(journal, target.id)?;
    if reply.allow_files.is_some() {
        return Err(input::no_scope_wait(target.id));
    }
    if reply.answered.is_some() || reply.no_new_decisions {
        return fail("Decision flags do not apply to branch-review.");
    }
    let waiting = journal
        .last_event()
        .filter(|event| event["kind"] == "waiting" && event["step"] == PRIVACY_STEP)
        .ok_or_else(|| GatewayError("This review is not waiting for a privacy answer.".into()))?;
    let form = answer_form(target.id, target.run, waiting).expect("privacy form");
    let raw = input::read_input(reply.file.expect("answer file"), false)?;
    let (answer_text, explanation) = match raw.split_once('\n') {
        Some((header, rest)) if header.trim().eq_ignore_ascii_case("stop") => {
            (header, rest.trim_end_matches('\n'))
        }
        _ => (raw.as_str(), ""),
    };
    if raw.len() > input::MAX_INPUT_BYTES
        || raw.chars().count() > input::MAX_TEXT_CHARS
        || raw.contains('\0')
    {
        return fail("Answer exceeds the input limits or contains NUL.");
    }
    let answer = form.parse(
        answer_text.as_bytes(),
        input::MAX_TEXT_CHARS,
        input::MAX_INPUT_BYTES,
    )?;
    let repo = target.run["repo"]
        .as_str()
        .map(Path::new)
        .ok_or_else(|| GatewayError("Missing review repository.".into()))?;
    let git = Git::new(repo);
    let head = target.run["head"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing review head.".into()))?;
    let head_ref = target.run["inputs"]["args"]["head"]
        .as_str()
        .unwrap_or("HEAD");
    if git.rev(&format!("{head_ref}^{{commit}}"))? != head {
        return fail("The reviewed head changed after screening; start a new review.");
    }
    let cfg = Config::new(Some(repo))?;
    let words: Vec<String> = target.run["reviewPolicy"]["forkWords"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect();
    let scrubber = Scrubber::new(&cfg)?.allow_words(&words);
    let places = [
        (repo.to_string_lossy().into_owned(), "<repo>"),
        (cfg.home.to_string_lossy().into_owned(), "<zodchi-home>"),
    ];
    let (_, current, _) =
        review_source::branch_privacy(&git, target.run, target.id, &scrubber, &places, &[])?;
    let offered = waiting["lines"]
        .as_array()
        .ok_or_else(|| GatewayError("Missing privacy receipts.".into()))?;
    if offered.iter().any(|entry| !current.contains(entry)) {
        return fail("The privacy receipts no longer match the reviewed head.");
    }
    let mut selected = Vec::new();
    if answer.choice == "allow" {
        for value in &answer.fields["line"] {
            let line = value.as_str().unwrap_or_default();
            let entry = offered
                .iter()
                .find(|entry| {
                    format!(
                        "{}:{}:{}",
                        entry["file"].as_str().unwrap_or_default(),
                        entry["line"],
                        entry["digest"].as_str().unwrap_or_default()
                    ) == line
                })
                .ok_or_else(|| {
                    GatewayError("The line or digest was not offered in this question.".into())
                })?;
            if selected.contains(entry) {
                return fail("A line may be listed only once.");
            }
            selected.push(entry.clone());
        }
    }
    input::record_answer(
        journal,
        target.id,
        json!({"kind": "rerun", "step": PRIVACY_STEP,
        "answerType": PRIVACY_STEP, "ownerAnswer": answer.choice, "explanation": explanation, "head": head, "lines": selected}),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_form_uses_reply_limits_and_names_the_close_route() {
        let form = answer_form("run", &json!({}), &json!({"step": PRIVACY_STEP})).unwrap();
        let rendered = form.render(input::MAX_TEXT_CHARS, input::MAX_INPUT_BYTES);
        assert_eq!(rendered["maxChars"], input::MAX_TEXT_CHARS);
        assert_eq!(rendered["maxBytes"], input::MAX_INPUT_BYTES);
        let template = rendered["template"].as_str().unwrap();
        assert!(template.contains(&input::MAX_TEXT_CHARS.to_string()));
        assert!(template.contains(&input::MAX_INPUT_BYTES.to_string()));
        assert!(template.contains("line: <file:line:digest> (required, repeatable)"));
        assert!(template.contains("Close command: zodchi flow close run --reason <text>"));
        assert_eq!(rendered["flags"], json!([]));
        assert_eq!(
            rendered["command"],
            "zodchi flow reply run --file <answer.txt>"
        );
        assert!(form
            .parse(
                b"allow\nline: a:1:d\nline: b:2:e",
                input::MAX_TEXT_CHARS,
                input::MAX_INPUT_BYTES
            )
            .is_ok());
        assert!(form
            .parse(
                b"stop\nline: a:1:d",
                input::MAX_TEXT_CHARS,
                input::MAX_INPUT_BYTES
            )
            .is_err());
    }
}
