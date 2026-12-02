use super::{
    has_repositories, ModelStep, OwnerDecisions, PlanGap, DRAFT, FACTS, FOLLOW_UP_REVIEW, NAME,
    PLAN, REQUIRED_HEADINGS, ROLES, VERSION,
};
#[cfg(test)]
use super::{
    choose_screened_task, ALLOW_TASK_WORDS, CONTINUE_SCREENED, REPHRASE_TASK,
    TASK_SCREENING_STEP,
};
use crate::design_material::{self, AnswerScreening, Origin, Source};
use engine::{
    gateway,
    input_common::places,
    journal::{Journal, ProjectLevel},
    models::Pick,
    review_contract,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
use std::fs;
use zodchi_core::{
    config::Config,
    job::compose_prompt,
    util::{sha256_hex, GatewayError, Result},
};
use zodchi_flow_engine as engine;

pub(super) fn decision_screening(step: &str, draft: &Value) -> Option<String> {
    let mut fields: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for entry in draft["rejectedLines"].as_array().into_iter().flatten() {
        if let (Some(field), Some(reason)) = (entry["field"].as_str(), entry["reason"].as_str()) {
            if field.starts_with("ownerDecisions[") {
                fields.entry(field).or_default().insert(reason);
            }
        }
    }
    (!fields.is_empty()).then(|| {
        format!(
            "Decision screening removed text from {} field(s): {}.",
            fields.len(),
            fields
                .into_iter()
                .map(|(field, reasons)| format!(
                    "{step}: {field} ({})",
                    reasons.into_iter().collect::<Vec<_>>().join(", ")
                ))
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
}

pub(super) fn model_step(
    journal: &mut Journal,
    cfg: &Config,
    material: &Value,
    pinned_run: (&Value, Option<ProjectLevel>),
    steps: &Map<String, Value>,
    owner: &OwnerDecisions,
    call: ModelStep<'_>,
) -> std::result::Result<Value, gateway::CallError> {
    let (run, level) = pinned_run;
    let step = call.name();
    let role = call.role();
    let id = run["runId"].as_str().unwrap_or("");
    let pick = Pick::from_json(&run["pair"][role]);
    let stop = |error: GatewayError| gateway::CallError::Stop {
        at: format!("infrastructure at {step}"),
        reason: error.0,
    };
    if pick.model.is_empty() {
        return Err(stop(GatewayError(
            "The workflow did not select a configured role.".into(),
        )));
    }
    let version = run["version"].as_str().unwrap_or(VERSION);
    let mut preamble = format!("Step: {step} ({NAME} v{version}, run {id})\n\n");
    let mut attachments = Vec::new();
    let mut sources = BTreeMap::new();
    let material_sources = material["sources"].as_array().expect("pinned Git sources");
    let places = places(cfg, material_sources);
    let scrubber = design_material::scrubber(cfg, material).map_err(stop)?;
    let clean =
        |text: &str| design_material::clean(&scrubber, text, &places, material["public"] == true);
    let mut schema = DRAFT;
    let mut gateway_role = ROLES[0];
    match &call {
        ModelStep::Plan { feedback } => {
            schema = PLAN;
            preamble.push_str("Choose available aliases for each supplied question, keeping its text and order, or propose three to five research questions if the list is empty. Use context-N.md for attached extracts when they provide the relevant evidence.");
            if let Some(gap) = feedback {
                preamble.push_str("\n\nRevise the plan.\n");
                preamble.push_str(&gap.message());
            }
            preamble.push_str(
                "\n\nFor each question about code, set notCode to false and select at least one pinned repository file. \
                 When a code question needs an owner extract, cite the original file alias. \
                 Set notCode to true only for questions unrelated to code. Include at least one question about code.",
            );
            attachments.push((
                "questions.json".into(),
                material["questions"].to_string().into_bytes(),
            ));
            let inventory = material["inventory"]
                .as_array()
                .expect("pinned file inventory");
            let alias_limit = 96 * 1024;
            let mut shown = String::new();
            for alias in material["extracts"]
                .as_object()
                .into_iter()
                .flat_map(Map::keys)
            {
                shown.push_str(alias);
                shown.push('\n');
            }
            let mut oversized = String::new();
            for alias in material["oversized"]
                .as_object()
                .into_iter()
                .flat_map(Map::keys)
            {
                if shown.len() + oversized.len() + alias.len() + 1 > alias_limit {
                    break;
                }
                oversized.push_str(alias);
                oversized.push('\n');
            }
            for file in inventory.iter().filter_map(Value::as_str) {
                if shown.len() + oversized.len() + file.len() + 1 > alias_limit {
                    break;
                }
                shown.push_str(file);
                shown.push('\n');
            }
            attachments.push(("available-files.txt".into(), shown.into_bytes()));
            if !oversized.is_empty() {
                preamble.push_str(" You can cite the pinned aliases in oversized-files.txt for files that need an extract.");
                attachments.push(("oversized-files.txt".into(), oversized.into_bytes()));
            }
        }
        ModelStep::Facts { question, .. } => {
            schema = FACTS;
            preamble.push_str("Answer the attached question from the supplied files. For each fact give the file alias, the displayed line number and a verbatim excerpt from that one visible line. Leave the displayed number out of the quote and preserve characters including backticks. Report withheld lines in unknowns.");
            attachments.push(("question.json".into(), question.to_string().into_bytes()));
            let (files, omitted) =
                recorded_sources(journal, cfg, material, step, question).map_err(stop)?;
            if files.is_empty() {
                let details = if omitted.is_empty() {
                    String::new()
                } else {
                    format!(" {}", omitted.join(" "))
                };
                return Err(gateway::CallError::Stop { at: format!("source input at {step}"),
                    reason: format!("{} Supply a short source extract with flow reply --file, then resume.{details}", question["question"].as_str().unwrap_or("No readable source was found.")) });
            }
            if !omitted.is_empty() {
                attachments.push((
                    "unavailable-sources.txt".into(),
                    omitted.join("\n").into_bytes(),
                ));
            }
            preamble.push_str(" A context or owner-source alias cites the supplied extract rather than the complete Git file.");
            sources = files;
            for (file, source) in &sources {
                let numbered = source
                    .text
                    .lines()
                    .enumerate()
                    .map(|(index, line)| format!("{} {line}", index + 1))
                    .collect::<Vec<_>>()
                    .join("\n");
                attachments.push((file.clone(), numbered.into_bytes()));
            }
        }
        ModelStep::Draft | ModelStep::Fix | ModelStep::Fix2 { .. } => {
            preamble.push_str(&format!(
                "Draft one implementable code package. Start the `markdown` field with a `# <title>` line. Use the exact English standalone headings `{}` and `{}` even when the brief is written in another language. Return the Markdown body. Flow supplies the file marker. Include the goal, repo files, concrete steps, and limits. Describe checks that measure behavior. Cite the verified facts and note evidence gaps. Put settled owner decisions in the brief. Only include unresolved questions in ownerDecisions, and return an empty array when none remain. For each open choice give at least two options and copy one option verbatim into default, without an explanation. Refer to people by role.",
                REQUIRED_HEADINGS[0], REQUIRED_HEADINGS[1],
            ));
            if owner.closed {
                preamble.push_str(" The owner closed the decision round. Record any open point as an assumption in the brief and return an empty ownerDecisions array.");
            }
            let pending = owner.pending_for(step);
            if !owner.answered.is_empty() || !pending.is_empty() {
                let decisions = json!({ "answered": owner.answered, "pending": pending });
                attachments.push((
                    "owner-decisions.json".into(),
                    decisions.to_string().into_bytes(),
                ));
            }
            if matches!(call, ModelStep::Fix | ModelStep::Fix2 { .. }) {
                let (draft_name, review_name) = match &call {
                    ModelStep::Fix2 { draft, review, .. } => (*draft, *review),
                    _ => ("draft", "review"),
                };
                attachments.push((
                    "draft.md".into(),
                    draft_markdown(&steps[draft_name]).into_bytes(),
                ));
                let feedback = cleaned_values(&steps[review_name], &clean);
                attachments.push(("review.json".into(), feedback.to_string().into_bytes()));
                if let ModelStep::Fix2 {
                    owner_answer: answer,
                    ..
                } = &call
                {
                    attachments.push(("owner-answer.txt".into(), answer.to_string().into_bytes()));
                    preamble.push_str(" Apply the owner's instruction in owner-answer.txt to the reviewed candidate.");
                }
            }
        }
        ModelStep::Review | ModelStep::ReviewFix | ModelStep::ReviewFix2 { .. } => {
            schema = review_contract::REVIEW_SCHEMA;
            gateway_role = ROLES[1];
            preamble.push_str("Independently review this brief against the goal and pinned evidence. Flag unsupported facts, ambiguous outcomes, broad scope, and checks that miss the intended behavior.");
            let name = if matches!(call, ModelStep::ReviewFix | ModelStep::ReviewFix2 { .. }) {
                preamble.push_str("\n\n");
                preamble.push_str(FOLLOW_UP_REVIEW.trim());
                let previous_name = match &call {
                    ModelStep::ReviewFix2 { previous_review } => *previous_review,
                    _ => "review",
                };
                let previous = cleaned_values(&steps[previous_name], &clean);
                attachments.push(("review.json".into(), previous.to_string().into_bytes()));
                if matches!(call, ModelStep::ReviewFix2 { .. }) {
                    "fix 2"
                } else {
                    "fix"
                }
            } else {
                "draft"
            };
            attachments.push(("brief.md".into(), draft_markdown(&steps[name]).into_bytes()));
        }
    }
    if schema == DRAFT || schema == review_contract::REVIEW_SCHEMA {
        let findings: Vec<Value> = steps
            .iter()
            .filter(|(name, _)| name.starts_with("facts "))
            .map(|(_, data)| {
                let mut data = data.clone();
                if !material_sources.is_empty() {
                    if let Some(fields) = data.as_object_mut() {
                        fields.shift_remove("repositoryFacts");
                    }
                }
                data
            })
            .collect();
        attachments.push((
            "facts.json".into(),
            Value::Array(findings).to_string().into_bytes(),
        ));
    }
    let using_extract = sources
        .keys()
        .any(|name| material["extracts"].get(name).is_some());
    let base = if using_extract {
        material["researchContext"]
            .as_str()
            .or_else(|| material["context"].as_str())
    } else {
        material["context"].as_str()
    }
    .unwrap_or("");
    let mut supplied: BTreeSet<&str> = base.lines().map(str::trim).collect();
    supplied.extend(
        sources
            .values()
            .flat_map(|source| source.text.lines().map(str::trim)),
    );
    supplied.extend(
        attachments
            .iter()
            .filter_map(|(_, bytes)| std::str::from_utf8(bytes).ok())
            .flat_map(|text| text.lines().map(str::trim)),
    );
    match &call {
        ModelStep::Plan { .. } => supplied.extend(
            material["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|question| question["question"].as_str())
                .flat_map(|text| text.lines().map(str::trim)),
        ),
        ModelStep::Facts { question, .. } => supplied.extend(
            question["question"]
                .as_str()
                .into_iter()
                .flat_map(|text| text.lines().map(str::trim)),
        ),
        _ => {}
    }
    if schema == DRAFT || schema == review_contract::REVIEW_SCHEMA {
        // Verified lines are serialized as JSON strings in the facts attachment.
        supplied.extend(
            steps
                .iter()
                .filter(|(name, _)| name.starts_with("facts "))
                .flat_map(|(_, data)| data["facts"].as_array().into_iter().flatten())
                .filter_map(|fact| fact["quote"].as_str()),
        );
    }
    if schema == DRAFT {
        supplied.extend(REQUIRED_HEADINGS);
    }
    let prompt = compose_prompt(&format!("{preamble}\n\n{base}"), &attachments).map_err(stop)?;
    let schema_json = serde_json::from_str(schema).expect("the shipped schema is JSON");
    gateway::ask_normalizing(
        journal,
        cfg,
        gateway::Call {
            id,
            step,
            round: 1,
            role: gateway_role,
            pick: &pick,
            schema: &schema_json,
            prompt,
            writer_workspace: None,
        },
        |answer| {
            if !answer.is_object() {
                return Err("The model answer must be an object.".into());
            }
            let mut screening = AnswerScreening {
                scrubber: &scrubber,
                places: &places,
                public: material["public"] == true,
                supplied: &supplied,
                rejected: Vec::new(),
            };
            match schema {
                PLAN => validate_plan(material, answer, &mut screening),
                FACTS => {
                    let repository_facts =
                        design_material::retain_verified_facts(answer, &sources, &screening)?;
                    screen_unknowns(answer, &mut screening)?;
                    if !material_sources.is_empty() {
                        answer["repositoryFacts"] = json!(repository_facts);
                    }
                    Ok(())
                }
                DRAFT => {
                    if let Some(fields) = answer.as_object_mut() {
                        fields.retain(|field, _| {
                            matches!(field.as_str(), "markdown" | "ownerDecisions" | "unverified")
                        });
                    }
                    normalize_draft(answer, &mut screening)?;
                    owner.reconcile(step, answer);
                    screen_draft(answer, &mut screening)?;
                    check_draft_level(level, answer["markdown"].as_str().unwrap_or("").lines())
                }
                _ => screen_review(answer, &mut screening),
            }?;
            if !screening.rejected.is_empty() {
                answer["rejectedLines"] = json!(screening.rejected);
            }
            Ok(())
        },
    )
}

fn screen_unknowns(
    answer: &mut Value,
    screening: &mut AnswerScreening<'_>,
) -> std::result::Result<(), String> {
    let facts_empty = answer["facts"].as_array().is_some_and(Vec::is_empty);
    let rejected_facts = answer["rejectedFacts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let has_rejected_facts = !rejected_facts.is_empty();
    let private_facts = rejected_facts.iter().any(|fact| {
        matches!(
            fact["reason"].as_str(),
            Some("private-word" | "credential" | "private-path")
        )
    });
    let unknowns = answer["unknowns"]
        .as_array_mut()
        .expect("validated unknowns");
    let withheld = screen_list(unknowns, "unknowns", screening);
    if facts_empty
        && (private_facts || withheld > 0)
        && !unknowns
            .iter()
            .filter_map(Value::as_str)
            .any(|text| !text.trim().is_empty())
    {
        return Err(screening_error(
            screening,
            answer["rejectedFacts"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        ));
    }
    if facts_empty && has_rejected_facts {
        unknowns.push(json!("No cited facts could be verified for this question."));
    }
    if withheld > 0 {
        unknowns.push(json!("Some unresolved points were withheld by screening."));
        answer["withheldUnknowns"] = json!(withheld);
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldScreening {
    Unchanged,
    Partial,
    Withheld,
}

fn screen_field(
    value: &mut Value,
    field: &str,
    screening: &mut AnswerScreening<'_>,
) -> FieldScreening {
    let Some(text) = value.as_str() else {
        return FieldScreening::Unchanged;
    };
    let start = screening.rejected.len();
    let visible = screening.keep_lines(field, text);
    let rejected = &screening.rejected[start..];
    if rejected.is_empty() {
        return FieldScreening::Unchanged;
    }
    let has_remaining_text = text.split_inclusive('\n').enumerate().any(|(index, line)| {
        !line.trim().is_empty()
            && !rejected
                .iter()
                .any(|entry| entry["line"].as_u64() == Some((index + 1) as u64))
    });
    *value = json!(visible);
    if has_remaining_text {
        FieldScreening::Partial
    } else {
        FieldScreening::Withheld
    }
}

fn screen_list(items: &mut Vec<Value>, field: &str, screening: &mut AnswerScreening<'_>) -> usize {
    let mut index = 0;
    let mut changed = 0;
    items.retain_mut(|item| {
        index += 1;
        let outcome = screen_field(item, &format!("{field}[{index}]"), screening);
        changed += (outcome != FieldScreening::Unchanged) as usize;
        outcome != FieldScreening::Withheld
    });
    changed
}

fn screen_draft(
    answer: &mut Value,
    screening: &mut AnswerScreening<'_>,
) -> std::result::Result<(), String> {
    let outcome = screen_field(&mut answer["markdown"], "markdown", screening);
    if outcome != FieldScreening::Unchanged {
        let visible = answer["markdown"].as_str().expect("normalized Markdown");
        if outcome == FieldScreening::Withheld
            || !visible
                .lines()
                .map(str::trim)
                .any(|line| !line.is_empty() && !REQUIRED_HEADINGS.contains(&line))
        {
            return Err(screening_error(screening, &[]));
        }
        let visible = visible.trim();
        answer["markdown"] = if visible.starts_with("# ") {
            json!(visible)
        } else {
            json!(format!("# Design brief\n\n{visible}"))
        };
    }
    screen_optional_list(answer, "unverified", screening)?;
    for (index, item) in answer["ownerDecisions"]
        .as_array_mut()
        .expect("validated decisions")
        .iter_mut()
        .enumerate()
    {
        let index = index + 1;
        let field = format!("ownerDecisions[{index}]");
        let question_withheld = screen_field(
            &mut item["question"],
            &format!("{field}.question"),
            screening,
        ) == FieldScreening::Withheld;
        screen_field(&mut item["default"], &format!("{field}.default"), screening);
        let options = item["options"].as_array_mut().expect("validated options");
        let prior_options = options.len();
        screen_list(options, &format!("{field}.options"), screening);
        let withheld = prior_options - options.len();
        if options.len() < 2 || question_withheld || item["screened"] == true {
            item["screened"] = json!(true);
            item["withheldOptions"] =
                json!(item["withheldOptions"].as_u64().unwrap_or(0) + withheld as u64);
            item["default"] = Value::Null;
            if question_withheld {
                item["question"] = json!(format!("Question {index} withheld by screening."));
            }
        }
        if !item["options"]
            .as_array()
            .expect("validated options")
            .contains(&item["default"])
        {
            item["default"] = Value::Null;
        }
    }
    Ok(())
}

fn screen_review(
    answer: &mut Value,
    screening: &mut AnswerScreening<'_>,
) -> std::result::Result<(), String> {
    review_contract::check_review(answer)?;
    answer
        .as_object_mut()
        .expect("validated review")
        .retain(|field, _| {
            matches!(
                field.as_str(),
                "verdict" | "summary" | "findings" | "notVerified"
            )
        });
    if let Some(summary) = answer.get_mut("summary") {
        if !summary.is_string() {
            return Err("The review needs a text summary.".into());
        }
        screen_field(summary, "summary", screening);
    }
    screen_optional_list(answer, "notVerified", screening)?;
    for (index, finding) in answer["findings"]
        .as_array_mut()
        .expect("validated findings")
        .iter_mut()
        .enumerate()
    {
        let fields = finding.as_object_mut().expect("validated finding");
        fields.retain(|field, _| {
            matches!(
                field.as_str(),
                "id" | "severity" | "location" | "problem" | "consequence" | "fix"
            )
        });
        for (field, value) in fields {
            if !value.is_string() {
                return Err(format!("findings[{}].{field} must be text.", index + 1));
            }
            let was_blocking =
                field == "severity" && !matches!(value.as_str(), Some("nit" | "pre-existing"));
            if screen_field(
                value,
                &format!("findings[{}].{field}", index + 1),
                screening,
            ) != FieldScreening::Unchanged
                && was_blocking
            {
                // Screening finding text must never turn a blocking review into approval.
                *value = json!("important");
            }
        }
    }
    Ok(())
}

fn screen_optional_list(
    answer: &mut Value,
    field: &str,
    screening: &mut AnswerScreening<'_>,
) -> std::result::Result<(), String> {
    if let Some(items) = answer.get_mut(field) {
        let items = items
            .as_array_mut()
            .ok_or_else(|| format!("{field} must be an array."))?;
        if let Some(index) = items.iter().position(|item| !item.is_string()) {
            return Err(format!("{field}[{}] must be text.", index + 1));
        }
        screen_list(items, field, screening);
    }
    Ok(())
}

fn screening_error(screening: &AnswerScreening<'_>, facts: &[Value]) -> String {
    let locations = facts
        .iter()
        .map(|entry| {
            format!(
                "fact {} ({})",
                entry["fact"],
                entry["reason"].as_str().unwrap_or("rejected")
            )
        })
        .chain(screening.rejected.iter().map(|entry| {
            format!(
                "{}:{} ({})",
                entry["field"].as_str().unwrap_or("answer"),
                entry["line"],
                entry["reason"].as_str().unwrap_or("rejected")
            )
        }))
        .collect::<Vec<_>>()
        .join(", ");
    format!("The answer contains material that would change during screening. No usable answer remains after withholding {locations}.")
}

fn cleaned_values(value: &Value, clean: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => {
            let trim = text.trim_end_matches(['\r', '\n']);
            let screened = clean(trim);
            if screened == trim.replace("\r\n", "\n") {
                value.clone()
            } else {
                json!(screened)
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| cleaned_values(item, clean))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, value)| (name.clone(), cleaned_values(value, clean)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn recorded_sources(
    journal: &mut Journal,
    cfg: &Config,
    material: &Value,
    step: &str,
    question: &Value,
) -> Result<(BTreeMap<String, Source>, Vec<String>)> {
    let attempt = journal.attempt(step);
    let name = format!("sources/{}-{attempt}.json", gateway::slug(step));
    if let Some(saved) = journal.last("sources", step, attempt) {
        let data = journal.read_verified(&name, &saved["digest"])?;
        let text: BTreeMap<String, String> = serde_json::from_str(&data)
            .map_err(|error| GatewayError(format!("Invalid saved sources: {error}")))?;
        let repository_sources = saved["repositorySources"].as_array();
        let files = text
            .into_iter()
            .map(|(alias, text)| {
                // Old source records contain only the supplied text. Resolve their aliases against the pinned material.
                let repository = repository_sources.map_or_else(
                    || design_material::repository_alias(material, &alias),
                    |sources| {
                        sources
                            .iter()
                            .any(|source| source.as_str() == Some(alias.as_str()))
                    },
                );
                let origin = if repository {
                    Origin::Repository
                } else {
                    Origin::Context
                };
                (alias, Source { text, origin })
            })
            .collect();
        let omitted = saved["omitted"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        return Ok((files, omitted));
    }
    let (mut files, omitted) = design_material::question_sources(cfg, material, question)?;
    if let Some(answer) = journal
        .events()
        .iter()
        .rev()
        .find(|event| event["kind"] == "rerun" && event["step"] == step)
        .and_then(|event| event["ownerAnswer"].as_str())
    {
        let scrubber = design_material::scrubber(cfg, material)?;
        let places = places(cfg, material["sources"].as_array().expect("pinned sources"));
        let answer = design_material::clean(&scrubber, answer, &places, material["public"] == true);
        if answer
            .lines()
            .any(|line| !line.trim().is_empty() && engine::input_common::withheld_lines(line) == 0)
        {
            files.insert("owner-source.md".into(), Source::context(answer));
        }
    }
    let text: BTreeMap<_, _> = files
        .iter()
        .map(|(alias, source)| (alias, &source.text))
        .collect();
    let data = serde_json::to_string(&text).expect("source map is JSON");
    journal.write_text(&name, &data)?;
    let mut event = json!({ "kind": "sources", "step": step, "attempt": attempt, "digest": sha256_hex(&data), "omitted": omitted });
    if has_repositories(material) {
        event["repositorySources"] = json!(files
            .iter()
            .filter(|(_, source)| source.origin == Origin::Repository)
            .map(|(alias, _)| alias)
            .collect::<Vec<_>>());
    }
    journal.append(event)?;
    Ok((files, omitted))
}

fn validate_plan(
    material: &Value,
    answer: &mut Value,
    screening: &mut AnswerScreening<'_>,
) -> std::result::Result<(), String> {
    let given = material["questions"].as_array().expect("pinned questions");
    let has_repos = has_repositories(material);
    let available = |alias: &str| {
        design_material::repository_alias(material, alias)
            || material["extracts"].get(alias).is_some()
    };
    let Some(planned) = answer["questions"].as_array_mut() else {
        return Err("questions must be an array.".into());
    };
    if given.is_empty() {
        if !(3..=5).contains(&planned.len()) {
            return Err("questions must contain three to five entries.".into());
        }
    } else if planned.len() != given.len() {
        return Err("questions must contain one entry per supplied question.".into());
    }
    for (index, item) in planned.iter_mut().enumerate() {
        let field = format!("questions[{}]", index + 1);
        if item["question"]
            .as_str()
            .is_none_or(|question| question.trim().is_empty())
        {
            return Err(format!("{field}.question must be nonempty text."));
        }
        let files = item["files"]
            .as_array()
            .ok_or_else(|| format!("{field}.files must be an array."))?;
        if let Some(index) = files.iter().position(|file| {
            file.as_str()
                .is_none_or(|alias| !has_repos && !available(alias))
        }) {
            return Err(format!(
                "{field}.files[{}] must be an available file alias.",
                index + 1
            ));
        }
        if item.get("notCode").is_some_and(|value| !value.is_boolean()) {
            return Err(format!("{field}.notCode must be true or false."));
        }
        if let Some(requested) = given.get(index) {
            if requested["files"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|file| !files.contains(file))
            {
                return Err(format!(
                    "{field}.files must retain the required source aliases."
                ));
            }
            if item["question"] != requested["question"] {
                let changed = screen_field(
                    &mut item["question"],
                    &format!("{field}.question"),
                    screening,
                );
                let question = item["question"]
                    .as_str()
                    .expect("screened question")
                    .trim_end();
                if changed == FieldScreening::Unchanged
                    || requested["question"].as_str().map(str::trim_end) != Some(question)
                {
                    return Err(format!(
                        "{field}.question must match the supplied question."
                    ));
                }
                item["question"] = requested["question"].clone();
            }
        } else {
            if screen_field(
                &mut item["question"],
                &format!("{field}.question"),
                screening,
            ) == FieldScreening::Withheld
            {
                item["question"] = Value::Null;
            }
        }
        if has_repos {
            // Guessed paths outside the pinned inventory cannot supply evidence.
            let mut file_index = 0;
            item["files"]
                .as_array_mut()
                .expect("has files")
                .retain(|file| {
                    file_index += 1;
                    let alias = file.as_str().expect("validated alias");
                    if available(alias) {
                        return true;
                    }
                    screening.keep_lines(&format!("{field}.files[{file_index}]"), alias);
                    false
                });
        }
        item.as_object_mut()
            .expect("validated question")
            .retain(|field, _| matches!(field.as_str(), "question" | "files" | "notCode"));
    }
    planned.retain(|item| {
        item["question"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
    });
    if planned.is_empty() {
        return Err(screening_error(screening, &[]));
    }
    answer
        .as_object_mut()
        .expect("validated plan")
        .retain(|field, _| field == "questions");
    Ok(())
}

pub(super) fn plan_gap<'a>(material: &Value, questions: &'a Value) -> Option<PlanGap<'a>> {
    let questions = questions.as_array()?;
    let all_not_code = questions.iter().all(|item| item["notCode"] == true);
    let offending: Vec<_> = questions
        .iter()
        .filter(|item| {
            all_not_code
                || (item["notCode"] != true
                    && !item["files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .any(|alias| design_material::repository_alias(material, alias)))
        })
        .filter_map(|item| item["question"].as_str())
        .collect();
    (!offending.is_empty()).then_some(PlanGap {
        reason: if all_not_code {
            "Every planned question is marked notCode."
        } else {
            "These research questions need a file from a pinned repository."
        },
        questions: offending,
    })
}

fn normalize_draft(
    answer: &mut Value,
    screening: &mut AnswerScreening<'_>,
) -> std::result::Result<(), String> {
    let Some(markdown) = answer["markdown"].as_str() else {
        return Err("markdown must be text.".into());
    };
    let text = normalize_headings(markdown.trim());
    if !text
        .lines()
        .next()
        .is_some_and(|line| line.starts_with("# "))
        || REQUIRED_HEADINGS.iter().any(|heading| {
            !text
                .lines()
                .any(|line| line.trim().eq_ignore_ascii_case(heading))
        })
    {
        return Err(format!(
            "markdown must start with a `# <title>` line and include the standalone headings `{}` and `{}`.",
            REQUIRED_HEADINGS[0], REQUIRED_HEADINGS[1],
        ));
    }
    answer["markdown"] = json!(text);
    let Some(decisions) = answer["ownerDecisions"].as_array_mut() else {
        return Err("ownerDecisions must be an array.".into());
    };
    for (index, item) in decisions.iter_mut().enumerate() {
        let field = format!("ownerDecisions[{}]", index + 1);
        let Some(options) = item["options"]
            .as_array()
            .filter(|options| options.len() >= 2)
        else {
            return Err(format!(
                "{field}.options must be an array with at least two entries."
            ));
        };
        if let Some(index) = options.iter().position(|option| !option.is_string()) {
            return Err(format!("{field}.options[{}] must be text.", index + 1));
        }
        if !item["question"].is_string() {
            return Err(format!("{field}.question must be text."));
        }
        if !options.contains(&item["default"]) {
            // The owner still chooses from the supplied options. An ambiguous suggestion is not a choice.
            if let Some(default) = item.get_mut("default") {
                screen_field(default, &format!("{field}.default"), screening);
            }
            item["default"] = Value::Null;
        }
        item.as_object_mut()
            .expect("validated decision")
            .retain(|field, _| matches!(field.as_str(), "question" | "options" | "default"));
    }
    Ok(())
}

fn normalize_headings(text: &str) -> String {
    let mut fenced = false;
    text.lines()
        .map(|line| {
            let heading = line.trim();
            if heading.starts_with("```") || heading.starts_with("~~~") {
                fenced = !fenced;
            }
            if fenced || !heading.starts_with("## ") {
                return line;
            }
            match heading.to_lowercase().as_str() {
                "## проверки" => REQUIRED_HEADINGS[1],
                "## граница ревью" | "## границы ревью" => {
                    REQUIRED_HEADINGS[0]
                }
                _ => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn draft_markdown(draft: &Value) -> String {
    draft["markdown"]
        .as_str()
        .unwrap_or("")
        .trim()
        .replace("\r\n", "\n")
}

pub(super) fn check_draft_level<'a>(
    level: Option<ProjectLevel>,
    lines: impl IntoIterator<Item = &'a str>,
) -> std::result::Result<(), String> {
    if level.is_none() {
        return Ok(());
    }
    if lines
        .into_iter()
        .any(|line| line.trim_start().starts_with("Level:"))
    {
        return Err("The design draft must not contain a Level: declaration.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_scrubber() -> engine::input_common::Scrubber {
        let config = Config {
            root: None,
            jobs_dir: None,
            home: std::env::temp_dir().join(format!(
                "zodchi-design-brief-no-denylist-{}",
                std::process::id()
            )),
            roles_dir: PathBuf::new(),
            codex_bin: PathBuf::new(),
            accounts: Vec::new(),
            max_parallel_jobs: 1,
            standalone: false,
        };
        engine::input_common::Scrubber::new(&config).unwrap()
    }

    fn sensitive_line() -> String {
        ["api", "_key", " = ", "\"fixture", "-value\""].concat()
    }

    #[test]
    fn task_question_only_offers_the_size_variant_that_fits() {
        let limit = zodchi_core::job::LIMIT_PROMPT / 2;
        for restored_fits in [true, false] {
            let home = std::env::temp_dir().join(format!(
                "zodchi-task-choice-{}-{}-{}",
                std::process::id(),
                restored_fits,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let mut journal = Journal::create(&home, "choice", &json!({})).unwrap();
            let mut material = json!({
                "taskScreening": {
                    "locations": ["goal:2 (private-word)"],
                    "screenedBytes": if restored_fits { limit + 1 } else { limit },
                    "restoredBytes": if restored_fits { limit } else { limit + 1 },
                    "restoredTooLarge": !restored_fits,
                    "wordApprovalSha256": sha256_hex("fixture"),
                    "withWords": { "context": "restored" },
                },
                "context": "screened",
            });
            if restored_fits {
                material["taskProblem"] =
                    json!("The goal and screened context need too many bytes.");
            }
            let waiting = choose_screened_task(&mut journal, &mut material, &json!({}), None)
                .unwrap()
                .unwrap();
            let decision = &waiting.result["ownerDecisions"][0];
            let options = decision["options"].as_array().unwrap();
            let (available, unavailable) = if restored_fits {
                (ALLOW_TASK_WORDS, CONTINUE_SCREENED)
            } else {
                (CONTINUE_SCREENED, ALLOW_TASK_WORDS)
            };
            assert!(options.contains(&json!(available)));
            assert!(!options.contains(&json!(unavailable)));
            assert!(options.contains(&json!(REPHRASE_TASK)));
            assert_eq!(decision["default"], REPHRASE_TASK);
            let question = decision["question"].as_str().unwrap();
            assert!(question.contains(unavailable));
            assert!(question.contains(&(limit + 1).to_string()));
            assert_eq!(
                question.contains("The word exception restores"),
                restored_fits
            );
            assert_eq!(question.contains("resume in the foreground"), restored_fits);
            journal.append(json!({ "kind": "rerun", "step": TASK_SCREENING_STEP, "ownerAnswer": available })).unwrap();
            assert!(
                choose_screened_task(&mut journal, &mut material, &json!({}), None)
                    .unwrap()
                    .is_none()
            );
            assert!(material["taskProblem"].is_null());
            assert_eq!(journal.file("task-screening.json").exists(), restored_fits);
            if restored_fits {
                assert_eq!(
                    journal.read_value("task-screening.json"),
                    Some(json!({ "allowPrivateWords": null }))
                );
            }
            drop(journal);
            fs::remove_dir_all(home).unwrap();
        }
    }

    #[test]
    fn draft_screening_distinguishes_withheld_and_partial_fields() {
        let scrubber = test_scrubber();
        let supplied = BTreeSet::new();
        let mut screening = AnswerScreening {
            scrubber: &scrubber,
            places: &[],
            public: false,
            supplied: &supplied,
            rejected: Vec::new(),
        };
        let hidden = sensitive_line();
        let partial = format!("Which scope?\n{hidden}");
        let mut draft = json!({
            "markdown": "# Brief\n\n## Review boundary\nScope.\n\n## Checks\nCheck it.",
            "ownerDecisions": [
                {"question": hidden, "options": ["One", "Two"], "default": "One"},
                {"question": "Which option?", "options": ["One", hidden], "default": "One"},
                {"question": partial, "options": ["One", "Two"], "default": "One"},
                {"question": "Which clean option?", "options": ["One", "Two"], "default": "One"},
                {"question": "Which remaining option?", "options": ["One", "Two", hidden], "default": hidden},
                {"question": "Which partial option?", "options": ["One", format!("Two\n{hidden}")], "default": "One"}
            ],
            "unverified": [hidden, format!("Keep this.\n{hidden}")]
        });
        screen_draft(&mut draft, &mut screening).unwrap();
        let decisions = draft["ownerDecisions"].as_array().unwrap();
        assert_eq!(
            decisions[0]["question"],
            "Question 1 withheld by screening."
        );
        assert_eq!(decisions[0]["screened"], true);
        assert_eq!(decisions[0]["default"], Value::Null);
        assert_eq!(decisions[1]["options"], json!(["One"]));
        assert_eq!(decisions[1]["screened"], true);
        assert_eq!(decisions[1]["withheldOptions"], 1);
        assert_eq!(decisions[2]["question"], "Which scope?\n");
        assert!(decisions[2]["screened"].is_null());
        assert!(decisions[3]["screened"].is_null());
        assert_eq!(decisions[4]["options"], json!(["One", "Two"]));
        assert_eq!(decisions[4]["default"], Value::Null);
        assert!(decisions[4]["screened"].is_null());
        assert_eq!(decisions[5]["options"], json!(["One", "Two\n"]));
        assert!(decisions[5]["screened"].is_null());
        assert_eq!(draft["unverified"], json!(["Keep this.\n"]));
        assert!(!draft.to_string().contains(&hidden));
    }

    #[test]
    fn screening_lists_and_plans_drop_only_wholly_removed_fields() {
        let scrubber = test_scrubber();
        let supplied = BTreeSet::new();
        let mut screening = AnswerScreening {
            scrubber: &scrubber,
            places: &[],
            public: false,
            supplied: &supplied,
            rejected: Vec::new(),
        };
        let hidden = sensitive_line();
        let mut review = json!({"verdict": "blocked", "summary": "Review.", "findings": [],
            "notVerified": [hidden, format!("Still open.\n{hidden}"), "Clean."]});
        screen_review(&mut review, &mut screening).unwrap();
        assert_eq!(review["notVerified"], json!(["Still open.\n", "Clean."]));
        let material = json!({"questions": [], "extracts": {}, "sources": []});
        let mut plan = json!({"questions": [
            {"question": hidden, "files": []},
            {"question": format!("Useful question?\n{hidden}"), "files": []},
            {"question": "Clean question?", "files": []}
        ]});
        validate_plan(&material, &mut plan, &mut screening).unwrap();
        assert_eq!(plan["questions"].as_array().unwrap().len(), 2);
        assert_eq!(plan["questions"][0]["question"], "Useful question?\n");

        let mut facts = json!({"facts": [], "unknowns": [hidden]});
        assert!(screen_unknowns(&mut facts, &mut screening).is_err());
        let mut facts = json!({"facts": [{"claim": "A fact."}], "unknowns": [hidden, "Open."]});
        screen_unknowns(&mut facts, &mut screening).unwrap();
        assert_eq!(facts["withheldUnknowns"], 1);
        assert_eq!(
            facts["unknowns"],
            json!([
                "Open.",
                "Some unresolved points were withheld by screening."
            ])
        );
    }

    #[test]
    fn decision_notice_counts_fields_not_reasons() {
        let draft = json!({"rejectedLines": [
            {"field": "ownerDecisions[1].question", "reason": "private-word"},
            {"field": "ownerDecisions[1].question", "reason": "credential"},
            {"field": "ownerDecisions[1].question", "reason": "credential"},
            {"field": "ownerDecisions[2].options[2]", "reason": "private-word"},
            {"field": "markdown", "reason": "credential"}
        ]});
        assert_eq!(decision_screening("draft", &draft).as_deref(), Some(
            "Decision screening removed text from 2 field(s): draft: ownerDecisions[1].question (credential, private-word); draft: ownerDecisions[2].options[2] (private-word)."
        ));
    }
}

