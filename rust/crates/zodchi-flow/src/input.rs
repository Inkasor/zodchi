use crate::{
    journal::{self, Journal},
    registry, video_media, Exit,
};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::Path;
use zodchi_core::config::Config;
use zodchi_core::util::{fail, iso, GatewayError, Result};
use zodchi_flow_engine::answer_form::AnswerForm;

#[allow(unused_imports)]
pub(crate) use crate::input_common::{args_digest, args_match, model_context, scrub, Scrubber};

pub(crate) const MAX_INPUT_BYTES: usize = 32_768;
pub(crate) const MAX_TEXT_CHARS: usize = 8_000;
const MAX_MEDIA_INPUT_BYTES: usize = 8_192;

pub(crate) fn trim_reply(raw: &str) -> &str {
    raw.trim().trim_start_matches('\u{feff}').trim()
}

fn validate_form_input<'a>(raw: &'a str, form: &AnswerForm) -> Result<&'a str> {
    let text = trim_reply(raw);
    form.parse(text.as_bytes(), MAX_TEXT_CHARS, MAX_INPUT_BYTES)?;
    Ok(text)
}

pub(crate) fn read_input(file: &str, media_reply: bool) -> Result<String> {
    read_input_from(fs::File::open(file)?, media_reply)
}

fn read_input_from(mut reader: impl Read, media_reply: bool) -> Result<String> {
    let max_bytes = if media_reply {
        MAX_MEDIA_INPUT_BYTES
    } else {
        MAX_INPUT_BYTES
    };
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)?;
    // The lookahead byte may be the start of a multibyte character.
    if bytes.len() > max_bytes {
        if media_reply {
            return fail(format!(
                "Media reply JSON exceeds {MAX_MEDIA_INPUT_BYTES} bytes. Shorten the JSON and retry."
            ));
        }
        let actual = bytes.len() as u64 + std::io::copy(&mut reader, &mut std::io::sink())?;
        let excess = actual - MAX_INPUT_BYTES as u64;
        return fail(format!(
            "Text input exceeds {MAX_INPUT_BYTES} bytes: actual {actual}, over by {excess}. Shorten or summarize it and retry."
        ));
    }
    let raw = String::from_utf8(bytes).map_err(|_| {
        GatewayError("Workflow input is invalid UTF-8. Save the file as UTF-8 and retry.".into())
    })?;
    if raw.contains('\0') {
        return fail("Workflow input contains a NUL character. Remove it and retry.");
    }
    if raw.trim().is_empty() {
        return fail(
            "Workflow input is empty or whitespace-only. Provide a nonempty input file and retry.",
        );
    }
    if !media_reply {
        let actual = raw.chars().count();
        if actual > MAX_TEXT_CHARS {
            let excess = actual - MAX_TEXT_CHARS;
            return fail(format!(
                "Text input exceeds {MAX_TEXT_CHARS} characters: actual {actual}, over by {excess}. Shorten or summarize it and retry."
            ));
        }
    }
    Ok(raw)
}

pub(crate) fn private_places(config: &Config, run: &Value) -> [(String, &'static str); 2] {
    [
        (config.home.to_string_lossy().into_owned(), "<zodchi-home>"),
        (run["repo"].as_str().unwrap_or("").to_string(), "<repo>"),
    ]
}

fn sanitized(config: &Config, run: &Value, file: &str, media_reply: bool) -> Result<String> {
    let raw = read_input(file, media_reply)?;
    let places = private_places(config, run);
    if run["workflow"] == "code-package" {
        let scrubber = Scrubber::for_owner_input(config, run)?;
        return Ok(scrubber.text(raw.trim(), &places));
    }
    if media_reply {
        let mut value: Value = serde_json::from_str(raw.trim().trim_start_matches('\u{feff}'))
            .map_err(|_| {
                zodchi_core::util::GatewayError("A media reply needs a JSON decision.".into())
            })?;
        let words = video_media::owner_words(&value["ownerWords"])?;
        value["ownerWords"] = json!(scrub(config, words, &places)?);
        return Ok(value.to_string());
    }
    scrub(config, raw.trim(), &places)
}

type ReplyText = fn(&Journal, &Config, &Value, &Path) -> Result<String>;
type MediaDecision = fn(&Value, &str) -> Result<()>;

#[derive(Clone, Copy)]
pub(crate) struct ReplyPolicy {
    pub read_text: Option<ReplyText>,
    pub media_decision: Option<MediaDecision>,
    pub waiting_only_error: Option<&'static str>,
    pub decision_flags: bool,
}

impl ReplyPolicy {
    pub(crate) const TEXT: Self = Self {
        read_text: None,
        media_decision: None,
        waiting_only_error: None,
        decision_flags: false,
    };
}

#[derive(Default)]
pub(crate) struct Reply<'a> {
    pub file: Option<&'a str>,
    pub allow_files: Option<&'a str>,
    pub answered: Option<&'a str>,
    pub no_new_decisions: bool,
    pub(crate) context: Vec<&'a str>,
}

pub(crate) struct ReplyRun<'a> {
    pub id: &'a str,
    pub config: &'a Config,
    pub run: &'a Value,
}

pub fn remark(id: &str, file: &str) -> Result<Exit> {
    let config = Config::new(None)?;
    let (journal, run) = Journal::open(&config.home, id)?;
    if journal.file("result.json").is_file() {
        return fail(format!("Run {id} has already recorded its result."));
    }
    if journal.file(journal::SHUTDOWN_REQUEST).is_file() {
        return fail(format!("Run {id} is closing."));
    }
    let text = sanitized(&config, &run, file, false)?;
    let prefix: String = iso().chars().filter(char::is_ascii_digit).collect();
    let name = format!("{prefix}-{:016x}", rand::random::<u64>());
    let mut result = json!({ "runId": id, "status": "recorded", "remarkId": name });
    if let Some(remark) = registry::for_run(&run).and_then(|entry| entry.remark) {
        if remark(&journal, &name, &text, &mut result)? {
            return Ok(Exit { result, code: 0 });
        }
    }
    journal.write_value(&format!("remarks/{name}.json"), &json!({ "text": text }))?;
    Ok(Exit { result, code: 0 })
}

pub fn reply(id: &str, args: &[String]) -> Result<Exit> {
    let mut reply = Reply::default();
    let mut args = args.iter().map(String::as_str);
    while let Some(flag) = args.next() {
        match flag {
            "--file" if reply.file.is_none() => {
                reply.file = Some(args.next().ok_or_else(|| {
                    zodchi_core::util::GatewayError("--file needs an answer file.".into())
                })?);
            }
            "--allow-files" if reply.allow_files.is_none() => {
                reply.allow_files = Some(
                    args.next()
                        .ok_or_else(|| GatewayError("--allow-files needs a scope file.".into()))?,
                );
            }
            "--context" => reply.context.push(
                args.next()
                    .ok_or_else(|| GatewayError("--context needs a repository path.".into()))?,
            ),
            "--answered" if reply.answered.is_none() => {
                reply.answered = Some(args.next().ok_or_else(|| {
                    zodchi_core::util::GatewayError(
                        "--answered needs decision numbers or all.".into(),
                    )
                })?);
            }
            "--no-new-decisions" if !reply.no_new_decisions => reply.no_new_decisions = true,
            _ => return fail(format!("Unexpected reply option {flag}.")),
        }
    }
    if reply.file.is_none() && !reply.context.is_empty() {
        return fail("Reply needs --file <answer.txt> when using --context.");
    }
    if reply.file.is_none()
        && (reply.allow_files.is_none() || reply.answered.is_some() || reply.no_new_decisions)
    {
        return fail("Reply needs --file <answer.txt>.");
    }
    record_reply(id, &reply)
}

fn record_reply(id: &str, reply: &Reply<'_>) -> Result<Exit> {
    let config = Config::new(None)?;
    let (mut journal, run) = Journal::open(&config.home, id)?;
    // The approval and answer share one journal record when supplied together.
    let _lock = journal.lock()?;
    let target = ReplyRun {
        id,
        config: &config,
        run: &run,
    };
    let entry = registry::for_run(&run);
    let mut exit = if !reply.context.is_empty() {
        if run["workflow"] != zodchi_flow_code_package::WORKFLOW {
            return fail("Reply needs --context at a review-gap wait.");
        }
        zodchi_flow_code_package::ReplyInput {
            id,
            config: &config,
            run: &run,
            file: reply.file,
            allow_files: reply.allow_files,
            answered: reply.answered,
            no_new_decisions: reply.no_new_decisions,
        }
        .handle_with_context(
            &mut journal,
            &zodchi_flow_code_package::ReplyHooks {
                check_reply_open,
                no_scope_wait,
                read_input,
                private_places,
                record_answer,
                max_chars: MAX_TEXT_CHARS,
                max_bytes: MAX_INPUT_BYTES,
            },
            &reply.context,
        )?
    } else if let Some(handle_reply) = entry.and_then(|entry| entry.handle_reply) {
        handle_reply(&mut journal, &target, reply)?
    } else {
        journal.load()?;
        check_reply_open(&journal, id)?;
        if reply.allow_files.is_some() {
            return Err(no_scope_wait(id));
        }
        let file = reply
            .file
            .expect("reply without a scope file has an answer file");
        let policy = entry.map_or(ReplyPolicy::TEXT, |entry| entry.reply_policy);
        record_standard_reply(&mut journal, &target, file, reply, policy, None)?
    };
    let result = &mut exit.result;
    result["ready"] = json!(result["status"] == "ready");
    if let Some(workflow) = run["workflow"].as_str() {
        result["resumeCommand"] = json!(format!("zodchi flow {workflow} --resume {id} --detach"));
    }
    Ok(exit)
}

pub(crate) fn no_scope_wait(id: &str) -> GatewayError {
    GatewayError(format!(
        "Run {id} is not waiting for an owner question in code-package."
    ))
}

pub(crate) fn check_reply_open(journal: &Journal, id: &str) -> Result<()> {
    if journal.file("result.json").is_file() {
        return fail(format!("Run {id} has already recorded its result."));
    }
    Ok(())
}

pub(crate) fn record_standard_reply(
    journal: &mut Journal,
    target: &ReplyRun<'_>,
    file: &str,
    reply: &Reply<'_>,
    policy: ReplyPolicy,
    approval: Option<Value>,
) -> Result<Exit> {
    record_standard_reply_inner(journal, target, file, reply, policy, approval, None)
}

pub(crate) fn record_package_reply(
    journal: &mut Journal,
    target: &ReplyRun<'_>,
    file: &str,
    reply: &Reply<'_>,
    approval: Option<Value>,
    scrubber: &Scrubber,
) -> Result<Exit> {
    record_standard_reply_inner(
        journal,
        target,
        file,
        reply,
        ReplyPolicy::TEXT,
        approval,
        Some(scrubber),
    )
}

fn record_standard_reply_inner(
    journal: &mut Journal,
    target: &ReplyRun<'_>,
    file: &str,
    reply: &Reply<'_>,
    policy: ReplyPolicy,
    approval: Option<Value>,
    package_scrubber: Option<&Scrubber>,
) -> Result<Exit> {
    let &ReplyRun { id, config, run } = target;
    let waiting = journal.last_event();
    if let Some(error) = policy.waiting_only_error {
        if !waiting.is_some_and(|event| event["kind"] == "waiting") {
            return fail(error);
        }
    }
    if let Some(step) = waiting
        .filter(|event| event["kind"] == "stop")
        .and_then(|event| event["step"].as_str())
        .map(String::from)
    {
        if reply.answered.is_some() || reply.no_new_decisions {
            return fail("A stopped run accepts a text clarification. Decision flags apply to displayed owner questions.");
        }
        let text = if let Some(scrubber) = package_scrubber {
            let raw = read_input(file, false)?;
            if scrubber.input_withholdings(&raw).any(|(_, reason)| {
                matches!(
                    reason,
                    zodchi_flow_engine::input_common::Withholding::PrivateWord
                )
            }) {
                return fail("The owner answer contains a workflow private word.");
            }
            scrubber.text(raw.trim(), &private_places(config, run))
        } else {
            sanitized(config, run, file, false)?
        };
        journal.append(
            json!({ "kind": "owner clarification", "step": step, "ownerClarification": text }),
        )?;
        return Ok(Exit {
            result: json!({ "runId": id, "status": "stopped", "reply": "recorded", "step": step }),
            code: 0,
        });
    }
    if waiting.is_some_and(|event| event["kind"] == "waiting" && event["reason"] == "budget") {
        return fail(format!(
            "Use zodchi flow budget {id} to extend the package budget."
        ));
    }
    let Some(waiting) = waiting.filter(|event| event["kind"] == "waiting") else {
        return fail(format!(
            "Run {id} must be waiting or stopped to receive a reply."
        ));
    };
    let Some(step) = waiting["writerStep"]
        .as_str()
        .or_else(|| waiting["step"].as_str())
    else {
        return fail(format!(
            "Run {id} must be waiting or stopped to receive a reply."
        ));
    };
    let form = registry::for_run(run)
        .and_then(|entry| entry.answer_form)
        .and_then(|hook| hook(id, run, waiting));
    let raw = match &form {
        Some(form) if policy.read_text.is_none() && policy.media_decision.is_none() => {
            let raw = read_input(file, false)?;
            Some(validate_form_input(&raw, form)?.to_owned())
        }
        _ => None,
    };
    let text = if let Some(scrubber) = package_scrubber {
        let raw = match &raw {
            Some(raw) => raw.clone(),
            None => read_input(file, false)?,
        };
        if scrubber.input_withholdings(&raw).any(|(_, reason)| {
            matches!(
                reason,
                zodchi_flow_engine::input_common::Withholding::PrivateWord
            )
        }) {
            return fail("The owner answer contains a workflow private word.");
        }
        scrubber.text(raw.trim(), &private_places(config, run))
    } else if let Some(read_text) = policy.read_text {
        read_text(journal, config, run, Path::new(file))?
    } else if let Some(raw) = &raw {
        scrub(config, raw, &private_places(config, run))?
    } else {
        sanitized(config, run, file, policy.media_decision.is_some())?
    };
    if (reply.answered.is_some() || reply.no_new_decisions) && !policy.decision_flags {
        return fail("--answered and --no-new-decisions apply only to design-brief.");
    }
    if let Some(validate) = policy.media_decision {
        validate(waiting, &text)?;
    }
    let parsed = form
        .map(|form| form.parse(text.as_bytes(), MAX_TEXT_CHARS, MAX_INPUT_BYTES))
        .transpose()?;
    let mut event = json!({ "kind": "rerun", "step": step, "ownerAnswer": text });
    if let Some(parsed) = parsed {
        event["parsedOwnerAnswer"] = parsed.to_json();
    }
    // A free-text answer to several displayed decisions does not explicitly mark any number answered.
    let mut answered = waiting["decisions"].is_array().then(Vec::new);
    let mut remaining = Vec::new();
    if reply.answered.is_some() || reply.no_new_decisions {
        let decisions = waiting["decisions"].as_array().ok_or_else(|| {
            zodchi_core::util::GatewayError("The run has no displayed owner decisions.".into())
        })?;
        if let Some(selection) = reply.answered {
            let indices = if selection == "all" {
                (0..decisions.len()).collect::<Vec<_>>()
            } else {
                selection
                    .split(',')
                    .map(|value| {
                        value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|number| number.checked_sub(1))
                            .filter(|index| *index < decisions.len())
                    })
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        zodchi_core::util::GatewayError(
                            "--answered must name displayed decision numbers, or all.".into(),
                        )
                    })?
            };
            let questions: Vec<&Value> = indices
                .iter()
                .map(|index| &decisions[*index]["question"])
                .collect();
            event["answeredDecisions"] = json!(questions);
            if !reply.no_new_decisions {
                remaining = (0..decisions.len())
                    .filter(|index| !indices.contains(index))
                    .map(|index| index + 1)
                    .collect();
            }
            answered = Some(
                indices
                    .into_iter()
                    .map(|index| index + 1)
                    .collect::<Vec<_>>(),
            );
        }
        if reply.no_new_decisions {
            event["noNewDecisions"] = json!(true);
        }
    }
    // Older code-package journals only kept the display string for writer questions.
    let single_question = waiting["question"].is_string()
        && (run["workflow"] != crate::code_package::WORKFLOW
            || waiting["scope"].is_array()
            || waiting["questionCount"].as_u64() == Some(1));
    let free_text = answered.is_none() && !single_question;
    let mut exit = record_answer(journal, id, event, approval)?;
    exit.result["answeredQuestions"] = json!(answered.unwrap_or_else(|| {
        if single_question {
            vec![1]
        } else {
            Vec::new()
        }
    }));
    if free_text {
        exit.result["freeTextRecorded"] = json!(true);
    }
    if !remaining.is_empty() {
        exit.result["remainingQuestions"] = json!(remaining);
    }
    Ok(exit)
}

pub(crate) fn record_answer(
    journal: &mut Journal,
    id: &str,
    mut event: Value,
    approval: Option<Value>,
) -> Result<Exit> {
    let mut result = json!({ "runId": id, "status": "ready", "step": event["step"] });
    if let Some(approval) = approval {
        result["allowFiles"] = approval["files"].clone();
        event["scopeApproval"] = approval;
    }
    journal.append(event)?;
    Ok(Exit { result, code: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zodchi_flow_engine::answer_form::{Choice, Field, FieldType};

    #[test]
    fn structured_input_uses_the_same_trimmed_text_for_validation_and_storage() {
        let form = AnswerForm {
            choices: vec![Choice {
                name: "revise".into(),
                description: "Revise".into(),
                argument: None,
                fields: vec![Field {
                    name: "answer".into(),
                    description: "Instruction".into(),
                    kind: FieldType::Text,
                    required: true,
                    repeated: false,
                }],
            }],
            command: vec![],
            flags: vec![],
            close_command: None,
        };
        let expected = "revise\nanswer: Use ten.";
        for raw in [
            "revise\nanswer: Use ten.\n\n",
            "\n\nrevise\nanswer: Use ten.",
            "\u{feff}revise\nanswer: Use ten.\n",
            "\n\u{feff}\nrevise\nanswer: Use ten.\n\n",
        ] {
            let raw = read_input_from(raw.as_bytes(), false).unwrap();
            let stored = validate_form_input(&raw, &form).unwrap();
            assert_eq!(stored, expected);
            let parsed = form
                .parse(stored.as_bytes(), MAX_TEXT_CHARS, MAX_INPUT_BYTES)
                .unwrap();
            assert_eq!(parsed.choice, "revise");
            assert_eq!(parsed.fields["answer"][0], "Use ten.");
        }
        let oversized = format!("{}{}", " ".repeat(MAX_TEXT_CHARS), expected);
        assert!(read_input_from(oversized.as_bytes(), false).is_err());
    }

    #[test]
    fn reports_byte_limit_when_lookahead_splits_a_character() {
        let input = format!("{}\u{1f642}", "a".repeat(MAX_INPUT_BYTES));
        assert_eq!(
            read_input_from(input.as_bytes(), false).unwrap_err().0,
            "Text input exceeds 32768 bytes: actual 32772, over by 4. Shorten or summarize it and retry."
        );
        let input = format!("{}\u{1f642}", "a".repeat(MAX_MEDIA_INPUT_BYTES));
        assert_eq!(
            read_input_from(input.as_bytes(), true).unwrap_err().0,
            "Media reply JSON exceeds 8192 bytes. Shorten the JSON and retry."
        );
    }

    #[test]
    fn text_character_limit_accepts_8000_and_reports_excess() {
        let mut input = "a".repeat(8_000);
        assert_eq!(read_input_from(input.as_bytes(), false).unwrap(), input);
        input.push('a');
        assert_eq!(
            read_input_from(input.as_bytes(), false).unwrap_err().0,
            "Text input exceeds 8000 characters: actual 8001, over by 1. Shorten or summarize it and retry."
        );
    }

    #[test]
    fn reports_invalid_utf8_in_files_within_the_byte_limit() {
        for input in [&b"fixture\xff"[..], &b"fixture\xf0\x9f"[..]] {
            assert_eq!(
                read_input_from(input, false).unwrap_err().0,
                "Workflow input is invalid UTF-8. Save the file as UTF-8 and retry."
            );
        }
    }

    #[test]
    fn distinguishes_nul_from_empty_or_blank_input() {
        assert_eq!(
            read_input_from(&b"fixture\0text"[..], false).unwrap_err().0,
            "Workflow input contains a NUL character. Remove it and retry."
        );
        for input in ["", " \r\n\t\u{2003}"] {
            assert_eq!(
                read_input_from(input.as_bytes(), false).unwrap_err().0,
                "Workflow input is empty or whitespace-only. Provide a nonempty input file and retry."
            );
        }
    }

    #[test]
    fn text_limit_counts_multibyte_characters_and_surrounding_whitespace() {
        let mut input = "\u{1f642}".repeat(MAX_TEXT_CHARS);
        assert_eq!(read_input_from(input.as_bytes(), false).unwrap(), input);
        input.push('\n');
        assert_eq!(
            read_input_from(input.as_bytes(), false).unwrap_err().0,
            "Text input exceeds 8000 characters: actual 8001, over by 1. Shorten or summarize it and retry."
        );
    }

    #[test]
    fn media_json_can_use_the_full_byte_limit() {
        let mut input = json!({ "decision": "reject", "ownerWords": "Fixture" }).to_string();
        input.push_str(&" ".repeat(MAX_MEDIA_INPUT_BYTES - input.len()));
        assert_eq!(read_input_from(input.as_bytes(), true).unwrap(), input);
        input.push(' ');
        assert_eq!(
            read_input_from(input.as_bytes(), true).unwrap_err().0,
            "Media reply JSON exceeds 8192 bytes. Shorten the JSON and retry."
        );
    }
}
