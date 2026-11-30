use super::{require_workflow, Entry, ReplyPolicy, StatusHooks, NO_STATUS};
use crate::{
    input::{self, Reply, ReplyRun},
    journal::Journal,
    Exit,
};
use serde_json::{json, Value};
use zodchi_core::util::{fail, Result};
use zodchi_flow_design_brief as workflow;
use zodchi_flow_engine::answer_form::{AnswerForm, Choice, Field, FieldType};

pub(super) const ENTRY: Entry = Entry {
    reply_policy: ReplyPolicy {
        decision_flags: true,
        ..ReplyPolicy::TEXT
    },
    answer_form: Some(answer_form),
    handle_reply: Some(handle_reply),
    status: StatusHooks {
        details: Some(status_details),
        ..NO_STATUS
    },
    ..Entry::new(
        workflow::NAME,
        "2",
        |args, launch| workflow::start(args, launch, require_workflow),
        workflow::resume,
    )
};

fn status_details(run: &Value, events: &[Value], result: &mut Value) {
    let Some(waiting) = crate::journal::last_state_event(events)
        .filter(|event| event["kind"] == "waiting" && event["step"] != "review clarifications")
    else {
        return;
    };
    let id = run["runId"].as_str().unwrap_or_default();
    let step = waiting["step"].as_str().unwrap_or_default();
    let options: Vec<&str> = waiting["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|decision| decision["options"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    let instruction = if step == "repository evidence" || step == "task screening" {
        format!(
            "Answer file: choose one displayed option exactly: {}.",
            options.join(" | ")
        )
    } else if step.starts_with("facts ") {
        "Answer file: provide the source extract as free text.".to_string()
    } else {
        format!("Answer file: provide free text addressing the displayed decisions. An exact single-question option also marks it answered. Displayed options: {}.", options.join(" | "))
    };
    let flags = if waiting["decisions"].is_array() {
        vec!["--answered <numbers|all>", "--no-new-decisions"]
    } else {
        Vec::new()
    };
    result["answerForm"] = json!({
        "kind": "free-text", "command": format!("zodchi flow reply {id} --file <answer.txt>"),
        "template": format!("{instruction}\nAnswer file: at most {} Unicode characters and {} bytes, including whitespace and line endings.\nCommand flags (not file contents): {}\nClose command: zodchi flow close {id} --reason <text>", input::MAX_TEXT_CHARS, input::MAX_INPUT_BYTES, flags.join(", ")),
        "flags": flags, "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"],
        "maxChars": input::MAX_TEXT_CHARS, "maxBytes": input::MAX_INPUT_BYTES,
    });
}

fn answer_form(id: &str, _run: &Value, waiting: &Value) -> Option<AnswerForm> {
    if waiting["step"] != "review clarifications" {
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
                "accept",
                "Accept as it is (also accepts the existing form: Accept with clarifications)",
                vec![],
            ),
            choice(
                "revise",
                "Revise with the owner's answer",
                vec![Field {
                    name: "answer".into(),
                    description: "one sentence of owner instruction".into(),
                    kind: FieldType::Text,
                    required: true,
                    repeated: false,
                }],
            ),
            choice("stop", "Stop", vec![]),
        ],
        command: ["zodchi", "flow", "reply", id, "--file", "<answer.txt>"]
            .into_iter()
            .map(String::from)
            .collect(),
        flags: vec![
            "--answered <numbers|all>".into(),
            "--no-new-decisions".into(),
        ],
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
    let file = reply.file.expect("reply has an answer file");
    let waiting = journal.last_event();
    if !waiting
        .is_some_and(|event| event["kind"] == "waiting" && event["step"] == "review clarifications")
    {
        return input::record_standard_reply(
            journal,
            target,
            file,
            reply,
            ENTRY.reply_policy,
            None,
        );
    }
    let form = answer_form(target.id, target.run, waiting.unwrap()).expect("review form");
    let raw = input::read_input(file, false)?;
    let trimmed = input::trim_reply(&raw);
    let normalized = if trimmed == "Accept with clarifications" {
        "accept"
    } else {
        trimmed
    };
    form.parse(
        normalized.as_bytes(),
        input::MAX_TEXT_CHARS,
        input::MAX_INPUT_BYTES,
    )?;
    let text = input::scrub(
        target.config,
        normalized,
        &input::private_places(target.config, target.run),
    )?;
    let parsed = form.parse(
        text.as_bytes(),
        input::MAX_TEXT_CHARS,
        input::MAX_INPUT_BYTES,
    )?;
    let text = if parsed.choice == "revise" {
        format!(
            "revise\nanswer: {}",
            parsed.fields["answer"][0].as_str().unwrap()
        )
    } else {
        parsed.choice.clone()
    };
    if let Some(value) = reply.answered {
        if value != "all"
            && !value
                .split(',')
                .all(|number| number.trim().parse::<usize>().ok() == Some(1))
        {
            return fail("--answered must name displayed decision numbers, or all.");
        }
    }
    let mut event = json!({ "kind": "rerun", "step": "review clarifications", "ownerAnswer": text, "parsedOwnerAnswer": parsed.to_json() });
    if reply.answered.is_some() {
        event["answeredDecisions"] = json!([waiting.unwrap()["decisions"][0]["question"]]);
    }
    if reply.no_new_decisions {
        event["noNewDecisions"] = json!(true);
    }
    let mut exit = input::record_answer(journal, target.id, event, None)?;
    exit.result["answeredQuestions"] = json!([1]);
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_question_forms_show_commands_and_validator_limits() {
        for (step, option) in [
            ("task screening", "Continue without those lines"),
            ("repository evidence", "Continue anyway"),
            ("draft", "First option"),
            ("fix", "First option"),
            ("fix 2", "First option"),
            ("facts 1", ""),
        ] {
            let decisions = if step.starts_with("facts ") {
                Value::Null
            } else {
                json!([{ "question": "Choose?", "options": [option, "Stop"] }])
            };
            let events = vec![json!({"kind": "waiting", "step": step, "decisions": decisions})];
            let mut result = json!({});
            status_details(&json!({"runId":"test-run"}), &events, &mut result);
            let form = &result["answerForm"];
            let template = form["template"].as_str().unwrap();
            assert_eq!(form["maxChars"], input::MAX_TEXT_CHARS);
            assert_eq!(form["maxBytes"], input::MAX_INPUT_BYTES);
            assert!(template.contains(&input::MAX_TEXT_CHARS.to_string()));
            assert!(template.contains(&input::MAX_INPUT_BYTES.to_string()));
            assert!(template.contains("Close command:"));
            assert!(form["command"]
                .as_str()
                .unwrap()
                .contains("--file <answer.txt>"));
            if !option.is_empty() {
                assert!(template.contains(option));
                assert!(template.contains("--answered <numbers|all>"));
                assert!(template.contains("--no-new-decisions"));
            } else {
                assert!(template.contains("source extract"));
            }
        }
    }
}
