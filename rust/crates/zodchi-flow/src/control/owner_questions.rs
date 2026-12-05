use super::*;

pub(super) fn add_workflow_form(id: &str, run: &Value, event: &Value, result: &mut Value) {
    if let Some(form) = registry::for_run(run)
        .and_then(|entry| entry.answer_form)
        .and_then(|hook| hook(id, run, event))
    {
        result["answerForm"] = form.render(input::MAX_TEXT_CHARS, input::MAX_INPUT_BYTES);
    }
}

pub(super) fn add_form_limits(result: &mut Value) {
    let policy = result["workflow"]
        .as_str()
        .and_then(registry::get)
        .map(|entry| entry.reply_policy);
    let id = result["runId"].as_str().unwrap_or_default().to_string();
    let decision_flags =
        policy.is_some_and(|policy| policy.decision_flags) && result["ownerDecisions"].is_array();
    let Some(form) = result.get_mut("answerForm").filter(|form| form.is_object()) else {
        return;
    };
    if form.get("closeCommand").is_none_or(Value::is_null) {
        form["closeCommand"] = json!(["zodchi", "flow", "close", id, "--reason", "<text>"]);
    }
    if decision_flags
        && form
            .get("flags")
            .is_none_or(|flags| flags.as_array().is_some_and(Vec::is_empty))
    {
        form["flags"] = json!(["--answered <numbers|all>", "--no-new-decisions"]);
    }
    if !policy.is_some_and(|policy| policy.media_decision.is_some() || policy.read_text.is_some())
        && ["command", "textCommand"].iter().any(|key| {
            form[*key]
                .as_str()
                .is_some_and(|command| command.contains("--file"))
        })
    {
        form["maxChars"] = json!(input::MAX_TEXT_CHARS);
        form["maxBytes"] = json!(input::MAX_INPUT_BYTES);
    }
}

pub(super) fn add_free_text_form(id: &str, result: &mut Value) {
    if result["status"] == "waiting"
        && result["question"].is_string()
        && result["reason"] != "budget"
        && result.get("answerForm").is_none()
    {
        result["answerForm"] = json!({
            "kind": "free-text",
            "command": format!("zodchi flow reply {id} --file <answer.txt>"),
        });
    }
}

pub(super) fn command_args(command: &Value) -> Value {
    // Status answer forms generate fixed commands with a run ID and a file placeholder.
    json!(command
        .as_str()
        .map(|form| form.split_whitespace().collect::<Vec<_>>()))
}

pub(super) fn questions(
    id: &str,
    workflow: &str,
    run: &Value,
    records: &[Value],
    event: &Value,
) -> Value {
    let mut reported = json!({ "runId": id, "workflow": workflow, "status": "waiting" });
    if let Some(details) = registry::status_hooks().details {
        details(run, records, &mut reported);
    }
    reported["question"] = event["question"].clone();
    if let Some(reason) = event.get("reason") {
        reported["reason"] = reason.clone();
    }
    if event["decisions"].is_array() {
        reported["ownerDecisions"] = event["decisions"].clone();
    }
    add_workflow_form(id, run, event, &mut reported);
    add_free_text_form(id, &mut reported);
    add_form_limits(&mut reported);
    let form = reported["answerForm"].as_object().map(|form| {
        let mut form = form.clone();
        if let Some(args) = form.get("commandArgs").cloned() {
            form.insert("command".into(), args);
        }
        for key in ["command", "textCommand"] {
            if let Some(command) = form.get_mut(key) {
                if command.is_string() {
                    *command = command_args(command);
                }
            }
        }
        form
    });
    let resume = json!(["zodchi", "flow", workflow, "--resume", id, "--detach"]);
    let question = &reported["question"];
    let decisions: Vec<_> = event["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|decision| {
            decision
                .get("question")
                .filter(|question| question.is_string())
        })
        .cloned()
        .collect();
    let separate = decisions.len() > 1
        && question.as_str().is_some_and(|question| {
            decisions
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
                == question
        });
    let questions = match question {
        Value::Array(items) => items.as_slice(),
        Value::Null => &[],
        _ if separate => &decisions,
        question => std::slice::from_ref(question),
    };
    json!(questions
        .iter()
        .map(|question| {
            let mut detail = json!({ "question": question, "resumeCommand": resume });
            if let Some(form) = &form {
                detail["answerForm"] = json!(form);
            }
            detail
        })
        .collect::<Vec<_>>())
}

pub(super) fn block(text: &mut String, label: &str, value: &str) {
    let _ = write!(text, "\n  {label}:");
    for line in value.split('\n') {
        let _ = write!(text, "\n    {line}");
    }
}

pub(super) fn render_questions(text: &mut String, row: &Value) {
    for detail in row["questions"].as_array().into_iter().flatten() {
        let question = &detail["question"];
        let formatted;
        let question = if let Some(question) = question.as_str() {
            question
        } else {
            formatted = question.to_string();
            &formatted
        };
        block(text, "question", question);
        let form = &detail["answerForm"];
        for (key, label) in [
            ("template", "answer template"),
            ("textTemplate", "text answer template"),
        ] {
            if let Some(template) = form[key].as_str() {
                block(text, label, template);
            }
        }
        if let (Some(chars), Some(bytes)) = (form["maxChars"].as_u64(), form["maxBytes"].as_u64()) {
            let _ = write!(text, "\n  answer file limit: {chars} Unicode characters and {bytes} bytes, including whitespace and line endings");
        }
        if let Some(options) = form["options"].as_array() {
            let options = options.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            if !options.is_empty() {
                let _ = write!(text, "\n  options: {}", options.join(", "));
            }
        }
        if let Some(flags) = form["flags"].as_array() {
            let flags = flags.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            if !flags.is_empty() {
                let _ = write!(
                    text,
                    "\n  command flags (not file contents): {}",
                    flags.join(", ")
                );
            }
        }
        if let Some(instruction) = form["instruction"].as_str() {
            block(text, "instruction", instruction);
        }
        for (command, label) in [
            (&form["command"], "reply"),
            (&form["textCommand"], "text reply"),
            (&form["closeCommand"], "close"),
            (&detail["resumeCommand"], "resume"),
        ] {
            if let Some(args) = command.as_array() {
                let command = args
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = write!(text, "\n  {label}: {command}");
            }
        }
    }
}
