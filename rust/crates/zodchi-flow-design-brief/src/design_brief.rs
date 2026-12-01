//! The design-brief effects: pinned sources, validated model output and publication of the approved Markdown.

use crate::design_material::{self, AnswerScreening, Origin, Source};
use engine::{
    boundary::Launch,
    catalog::ProjectGate,
    executor, gateway,
    input_common::{args_digest, args_match, places, TASK_SCREENING_STEP},
    journal::{self, Journal},
    models::{self, Pick},
    publish::publish,
    review_contract, Exit,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use zodchi_core::{
    config::Config,
    job::compose_prompt,
    role::{load_role, Overrides},
    util::{fail, iso, sha256_hex, GatewayError, Result},
};
use zodchi_flow_engine as engine;

pub const NAME: &str = "design-brief";
const VERSION: &str = "2";
const VERSION_ONE_DIGEST: &str = "a65a6ed024f68fe54d475a3879dd3de0a4d741de444ed1af1506dd7235347547";
const PLAN: &str = include_str!("../flows/design-brief/v1/plan.json");
const FACTS: &str = include_str!("../flows/design-brief/v1/facts.json");
const DRAFT: &str = include_str!("../flows/design-brief/v1/draft.json");
const FOLLOW_UP_REVIEW: &str = include_str!("../flows/design-brief/v1/review.md");
const REQUIRED_HEADINGS: [&str; 2] = ["## Review boundary", "## Checks"];
const ROLES: [&str; 2] = ["flow-brief", "architecture-review"];
const EVIDENCE_STEP: &str = "repository evidence";
const CONTINUE_ANYWAY: &str = "Continue anyway";
const ADD_SOURCES: &str = "Add sources";
const STOP: &str = "Stop";
const CONTINUE_SCREENED: &str = "Continue without those lines";
const REPHRASE_TASK: &str = "Stop to rephrase";
const ALLOW_TASK_WORDS: &str = "Allow these words for this run";
const REVIEW_DECISION_STEP: &str = "review clarifications";
const ACCEPT_CLARIFICATIONS: &str = "Accept with clarifications";
const REVISE_CLARIFICATIONS: &str = "revise";

pub fn start(raw: &Value, launch: Option<Launch>, require_workflow: ProjectGate) -> Result<Exit> {
    match prepare(raw, require_workflow) {
        Ok((id, journal)) => {
            if let Some(launch) = launch {
                launch(&journal, &id)
            } else {
                resume(&id, None, None)
            }
        }
        Err(error) => Ok(Exit {
            code: 2,
            result: json!({ "workflow": NAME, "approved": false, "refused": error.0 }),
        }),
    }
}

fn prepare(raw: &Value, require_workflow: ProjectGate) -> Result<(String, Journal)> {
    let fields = raw
        .as_object()
        .ok_or_else(|| GatewayError("design-brief needs a JSON object.".into()))?;
    if let Some(key) = fields.keys().find(|key| {
        ![
            "label",
            "goal",
            "repos",
            "out",
            "tmp",
            "questions",
            "context",
            "template",
            "publicRepo",
            "allowPrivateWords",
            "gatewayRepo",
            "models",
        ]
        .contains(&key.as_str())
    }) {
        return fail(format!("Unknown design-brief argument {key}."));
    }
    let label = raw["label"]
        .as_str()
        .filter(|label| zodchi_core::util::is_key(label) && label.len() <= 64)
        .ok_or_else(|| GatewayError("design-brief needs a short args.label.".into()))?;
    if raw
        .get("publicRepo")
        .is_some_and(|value| !value.is_boolean())
    {
        return fail("args.publicRepo is true or false.");
    }
    let out = design_material::absolute(&raw["out"], "args.out")?;
    let prior = output(&out)?;
    let mark = format!("<!-- design-brief: {label} -->");
    if prior
        .as_ref()
        .is_some_and(|text| text.lines().next() != Some(mark.as_str()))
    {
        return fail("The requested output already belongs to another file.");
    }
    let (material, rewrote_paths) = design_material::capture(raw, &Config::new(None)?)?;
    let selected = &material["sources"][0];
    let target = design_material::absolute(&selected["root"], "target repository")?;
    require_workflow(
        &engine::git::Git::new(&target),
        selected["head"].as_str().expect("captured source commit"),
        NAME,
    )?;
    let root = design_material::absolute(
        raw.get("gatewayRepo")
            .unwrap_or(&material["sources"][0]["root"]),
        "gatewayRepo",
    )?;
    let git = engine::git::Git::new(&root);
    if fs::canonicalize(git.run(&["rev-parse", "--show-toplevel"])?.trim())?
        != fs::canonicalize(&root)?
    {
        return fail("The gateway repository must be the root of a Git checkout.");
    }
    let cfg = Config::context(&root)?;
    if raw.get("models").is_some_and(|models| !models.is_object()) {
        return fail("args.models is an object of role settings.");
    }
    let needs_task_choice = !material["taskScreening"].is_null();
    let material = material.to_string();
    let material_digest = sha256_hex(&material);
    let pair = if needs_task_choice {
        // Model selection can make a Claude preflight call, so wait for the task choice.
        Value::Null
    } else {
        select_models(&cfg, &root, &raw["models"])?
    };
    let inputs = if needs_task_choice || rewrote_paths {
        json!({ "argsSha256": args_digest(raw), "models": raw["models"], "materialSha256": material_digest })
    } else {
        json!({ "args": raw, "materialSha256": material_digest })
    };
    let id = journal::new_run_id();
    let run = json!({
        "runId": id, "workflow": NAME, "version": VERSION, "release": env!("CARGO_PKG_VERSION"), "createdAt": iso(),
        "repo": root, "jobScope": "context", "label": label, "out": out, "marker": mark, "previousOutput": prior.as_deref().map(sha256_hex),
        "pair": pair, "inputs": inputs,
    });
    let journal = Journal::create(&cfg.home, &id, &run)?;
    journal.write_text("material.json", &material)?;
    Ok((id, journal))
}

fn select_models(cfg: &Config, root: &Path, overrides: &Value) -> Result<Value> {
    let empty = Map::new();
    let overrides = overrides.as_object().unwrap_or(&empty);
    let table = models::table(cfg, root, overrides).map_err(GatewayError)?;
    let server = executor::flow_server(cfg);
    let codex = if let Some(url) = server {
        executor::server::Server::new(cfg.clone(), url)
            .preflight(&ROLES)
            .map_err(|error| error.0)
    } else {
        for name in ROLES {
            load_role(cfg, name, &Overrides::default())?;
        }
        models::local_codex_usable(cfg)
    };
    let mut claude = models::ClaudeGate::of(&table);
    let mut pair = Map::new();
    let mut skipped = Vec::new();
    for role in ["writer", "researcher", "architect"] {
        let candidate_role = if role == "architect" && !overrides.contains_key("architect") {
            "reviewer"
        } else {
            role
        };
        let candidates = models::candidates(&table, candidate_role).map_err(GatewayError)?;
        let pick = candidates
            .into_iter()
            .find_map(|mut pick| {
                let same_as_writer = role == "architect"
                    && pair.get("writer").is_some_and(|writer: &Value| {
                        writer["provider"] == pick.provider && writer["model"] == pick.model
                    });
                let available = if same_as_writer {
                    Err("the same model as the writer".into())
                } else {
                    match pick.provider.as_str() {
                        "codex" if !pick.model.is_empty() => codex.clone().map(|_| String::new()),
                        "claude" => claude.usable(&pick),
                        _ => Err("needs a Codex or Claude candidate with a model".into()),
                    }
                };
                match available {
                    Ok(account) => {
                        pick.account = account;
                        Some(pick)
                    }
                    Err(reason) => {
                        skipped.push(format!("{role} {}/{}: {reason}", pick.provider, pick.model));
                        None
                    }
                }
            })
            .ok_or_else(|| {
                GatewayError(format!(
                    "No available {role} for design-brief. {}",
                    skipped.join("; ")
                ))
            })?;
        pair.insert(role.into(), pick.to_json());
    }
    pair.insert("skipped".into(), json!(skipped));
    Ok(Value::Object(pair))
}

pub fn resume(id: &str, given: Option<&Value>, rerun: Option<&str>) -> Result<Exit> {
    let (mut journal, mut run) = Journal::open(&Config::new(None)?.home, id)?;
    let version = run["version"].as_str().unwrap_or("");
    if run["workflow"] != NAME
        || !matches!(version, "1" | VERSION)
        || given.is_some_and(|value| !args_match(&run["inputs"], value))
    {
        return fail(format!(
            "Run {id} does not match this design-brief command."
        ));
    }
    let _lock = journal.lock()?;
    journal.load()?;
    if let Some(result) = journal.read_value("result.json") {
        if rerun.is_some() {
            return fail("This brief has finished.");
        }
        return finish(&mut journal, result);
    }
    if let Some(step) = rerun {
        if !journal
            .last_event()
            .is_some_and(|event| event["kind"] == "stop" && event["step"] == step)
        {
            return fail("Retry must name the stopped step.");
        }
        journal.append(json!({ "kind": "rerun", "step": step }))?;
    }
    if version == "1" {
        journal.verify_legacy_workflow(&run, VERSION_ONE_DIGEST)?;
    }
    let material = journal.read_verified("material.json", &run["inputs"]["materialSha256"])?;
    let mut material: Value = serde_json::from_str(&material)
        .map_err(|e| GatewayError(format!("Cannot read pinned design inputs: {e}")))?;
    let mut context = json!({ "workflow": NAME, "runId": id, "journal": journal.dir, "label": run["label"], "models": run["pair"] });
    if let Some(outcome) = choose_screened_task(&mut journal, &mut material, &context, given)? {
        return Ok(outcome);
    }
    let repo = design_material::absolute(&run["repo"], "recorded gateway repository")?;
    let cfg = if run["jobScope"] == "context" {
        Config::context(&repo)?
    } else {
        // Earlier brief journals still address the jobs they submitted in the checkout.
        Config::new(Some(&repo))?
    };
    if run["pair"].is_null() && !material["taskScreening"].is_null() {
        let pair = match select_models(&cfg, &repo, &run["inputs"]["models"]) {
            Ok(pair) => pair,
            Err(error) => return refuse(&mut journal, context, &error.0),
        };
        context["models"] = pair.clone();
        run["pair"] = pair;
        journal.write_value("run.json", &run)?;
    }
    let mut steps = journal.completed_steps();
    let owner = OwnerDecisions::from_journal(&journal);
    let evidence_reply = EvidenceReply::from_journal(&journal);
    // Earlier versions could start research on a plan that the new check would replace.
    // Keep the original question order for any requests that were already recorded.
    let mut research_started = journal.events().iter().any(|event| {
        event["step"]
            .as_str()
            .is_some_and(|step| step.starts_with("facts "))
    });
    // A saved draft request or an earlier draft attempt must still be resumable.
    let mut draft_started = journal
        .events()
        .iter()
        .any(|event| event["step"] == "draft");
    for name in ["draft", "fix", "fix 2"] {
        if let Some(draft) = steps.get_mut(name) {
            owner.reconcile(name, draft);
        }
    }

    loop {
        let call = match next_step(
            &material,
            &steps,
            research_started,
            draft_started,
            evidence_reply,
            owner_reply(&journal, REVIEW_DECISION_STEP)
                .is_some_and(|answer| answer.lines().next() == Some(REVISE_CLARIFICATIONS)),
        )? {
            Next::Call(call) => call,
            Next::Wait(step) => {
                let draft = &steps[step];
                let path = journal.write_text(&format!("{step}.md"), &brief(&run, draft))?;
                let mut context = context;
                if let Some(screening) = decision_screening(step, draft) {
                    context["decisionScreening"] = json!(screening);
                }
                return wait_for_owner(
                    &mut journal,
                    step,
                    &draft["ownerDecisions"],
                    Some(&path),
                    context,
                );
            }
            Next::NoRepositoryFacts(counts) => {
                let mut result = context;
                counts.report(&mut result, true);
                return match evidence_reply {
                    Some(EvidenceReply::AddSources) => refuse(&mut journal, result,
                        "Start a new design-brief run with additional repository sources or file hints. This run's sources are pinned."),
                    Some(EvidenceReply::Stop) => refuse(&mut journal, result, "The owner stopped before drafting."),
                    _ => wait_for_owner(&mut journal, EVIDENCE_STEP, &json!([{
                        "question": "No repository facts were verified. How should the brief proceed?",
                        "options": [CONTINUE_ANYWAY, ADD_SOURCES, STOP],
                        "default": ADD_SOURCES,
                    }]), None, result),
                };
            }
            Next::RefusePlan(gap) => {
                let mut result = context;
                FactCounts::default().report(&mut result, true);
                result["offendingQuestions"] = json!(gap.questions);
                return refuse(&mut journal, result, &gap.message());
            }
            Next::ReviewClarifications(mut outcome) => {
                match owner_reply(&journal, REVIEW_DECISION_STEP) {
                    Some(ACCEPT_CLARIFICATIONS | "accept") => outcome.approved = true,
                    Some(STOP | "stop") => {
                        outcome.approved = false;
                        context["stoppedAt"] = json!("owner stopped at review clarifications");
                    }
                    _ => {
                        let path = journal
                            .write_text("candidate.md", &brief(&run, &steps[outcome.draft]))?;
                        context["review"] = steps[outcome.review].clone();
                        FactCounts::from_steps(&material, &steps)
                            .report(&mut context, has_repositories(&material));
                        let question = review_question(&steps[outcome.review], &steps);
                        return wait_for_owner(
                            &mut journal,
                            REVIEW_DECISION_STEP,
                            &json!([{
                                "question": question,
                                "options": [ACCEPT_CLARIFICATIONS, "Revise with the owner's answer", STOP],
                                "default": STOP,
                            }]),
                            Some(&path),
                            context,
                        );
                    }
                }
                return save_result(&mut journal, &run, &material, &steps, context, outcome);
            }
            Next::Finish(outcome) => {
                return save_result(&mut journal, &run, &material, &steps, context, outcome)
            }
        };
        let step = call.name().to_string();
        match model_step(&mut journal, &cfg, &material, &run, &steps, &owner, call) {
            Ok(data) => {
                research_started |= step.starts_with("facts ");
                draft_started |= step == "draft";
                if step == "fix 2" {
                    engine::boundary::cut("complete fix 2");
                }
                steps.insert(step, data);
            }
            Err(error) => {
                let (at, reason) = match error {
                    gateway::CallError::Stop { at, reason } => (at, reason),
                    gateway::CallError::Context { .. } => (
                        format!("context too large at {step}"),
                        "The pinned attachments exceed the gateway limit.".into(),
                    ),
                };
                if at == format!("source input at {step}") {
                    if !journal
                        .last_event()
                        .is_some_and(|event| event["kind"] == "waiting" && event["step"] == step)
                    {
                        journal.append(
                            json!({ "kind": "waiting", "step": step, "question": reason }),
                        )?;
                    }
                    let mut result = context;
                    result["status"] = json!("waiting");
                    result["question"] = json!(reason);
                    return Ok(Exit { code: 2, result });
                }
                let reason = if at == format!("invalid answer at {step}") {
                    let command = format!("zodchi flow {NAME} --resume {id}");
                    let step_arg = if step.contains(' ') {
                        format!("\"{step}\"")
                    } else {
                        step.clone()
                    };
                    format!("{reason} Use `{command}` to revalidate the saved answer. For a new model attempt, run `{command} --rerun {step_arg}`.")
                } else {
                    reason
                };
                journal.append(
                    json!({ "kind": "stop", "step": step, "stoppedAt": at, "what": reason }),
                )?;
                let mut result = context;
                result["approved"] = json!(false);
                result["stoppedAt"] = json!(at);
                result["infra"] = json!(reason);
                return Ok(Exit { code: 2, result });
            }
        }
    }
}

fn choose_screened_task(
    journal: &mut Journal,
    material: &mut Value,
    result: &Value,
    given: Option<&Value>,
) -> Result<Option<Exit>> {
    let screening = &material["taskScreening"];
    let Some(locations) = screening["locations"].as_array() else {
        return Ok(None);
    };
    let needs_original = screening["wordApprovalSha256"].is_string();
    let can_allow = needs_original || screening["withWords"].is_object();
    let (options, _) = task_screening_options(material, can_allow);
    if !options.contains(&CONTINUE_SCREENED)
        && !options.contains(&ALLOW_TASK_WORDS)
        && owner_reply(journal, TASK_SCREENING_STEP).is_none()
    {
        if let Some(problem) = material["taskProblem"].as_str() {
            return refuse(journal, result.clone(), problem).map(Some);
        }
    }
    let wait = |journal: &mut Journal, approved: bool| {
        let locations: Vec<_> = locations.iter().filter_map(Value::as_str).collect();
        let mut question = format!(
            "Screening withheld the task lines listed below.\n- {}\nHow should the brief proceed?",
            locations.join("\n- ")
        );
        let (options, size_note) = task_screening_options(material, can_allow);
        question.push_str(&size_note);
        if options.contains(&ALLOW_TASK_WORDS) {
            question
                .push_str(" The word exception restores only lines withheld for private words.");
        }
        let mut result = result.clone();
        if needs_original && options.contains(&ALLOW_TASK_WORDS) {
            let next = "To restore the approved lines, resume in the foreground with --args and the original input documents.";
            question.push(' ');
            question.push_str(next);
            if approved {
                result["next"] = json!(next);
            }
        }
        wait_for_owner(
            journal,
            TASK_SCREENING_STEP,
            &json!([{
                "question": question, "options": options, "default": REPHRASE_TASK,
            }]),
            None,
            result,
        )
        .map(Some)
    };
    match owner_reply(journal, TASK_SCREENING_STEP) {
        Some(CONTINUE_SCREENED) => {}
        Some(REPHRASE_TASK) => return refuse(journal, result.clone(),
            "The owner stopped to rephrase the task. Start a new design-brief run with the revised input.").map(Some),
        Some(ALLOW_TASK_WORDS) if can_allow => {
            let Some(selected) = approved_task_words(journal, material, given)? else {
                return wait(journal, true);
            };
            let fields = material.as_object_mut().expect("pinned material");
            fields.shift_remove("taskProblem");
            fields.extend(selected);
        }
        _ => return wait(journal, false),
    }
    if let Some(problem) = material["taskProblem"].as_str() {
        return refuse(journal, result.clone(), problem).map(Some);
    }
    Ok(None)
}

fn task_screening_options(material: &Value, can_allow: bool) -> (Vec<&'static str>, String) {
    let screening = &material["taskScreening"];
    let screened_too_large = material["taskProblem"]
        .as_str()
        .is_some_and(|problem| problem.starts_with("The goal and screened context need "));
    let restored_too_large = screening["restoredTooLarge"] == true
        || screening["withWords"]["taskProblem"]
            .as_str()
            .is_some_and(|problem| problem.starts_with("The goal and screened context need "));
    let mut options = Vec::new();
    let mut note = String::new();
    if screened_too_large {
        if let Some(bytes) = screening["screenedBytes"].as_u64().or_else(|| {
            material["context"]
                .as_str()
                .map(|context| context.len() as u64)
        }) {
            note.push_str(&format!(
                " {CONTINUE_SCREENED} is unavailable: {bytes} UTF-8 bytes exceed the limit of {}.",
                zodchi_core::job::LIMIT_PROMPT / 2
            ));
        } else {
            // An incomplete older record cannot identify the size in its question.
            options.push(CONTINUE_SCREENED);
        }
    } else {
        options.push(CONTINUE_SCREENED);
    }
    options.push(REPHRASE_TASK);
    if can_allow {
        if restored_too_large {
            if let Some(bytes) = screening["restoredBytes"].as_u64().or_else(|| {
                screening["withWords"]["context"]
                    .as_str()
                    .map(|context| context.len() as u64)
            }) {
                note.push_str(&format!(" {ALLOW_TASK_WORDS} is unavailable: {bytes} UTF-8 bytes exceed the limit of {}.", zodchi_core::job::LIMIT_PROMPT / 2));
            }
        } else {
            options.push(ALLOW_TASK_WORDS);
        }
    }
    (options, note)
}

fn approved_task_words(
    journal: &Journal,
    material: &Value,
    given: Option<&Value>,
) -> Result<Option<Map<String, Value>>> {
    let screening = &material["taskScreening"];
    let file = "task-screening.json";
    if let Some(legacy) = screening["withWords"].as_object() {
        let receipt = json!({ "allowPrivateWords": screening["words"] });
        if journal.read_value(file).as_ref() != Some(&receipt) {
            journal.write_value(file, &receipt)?;
        }
        return Ok(Some(legacy.clone()));
    }
    let digest = &screening["wordApprovalSha256"];
    let mut snapshot: Value = if journal.file(file).is_file() {
        serde_json::from_str(&journal.read_verified(file, digest)?)
            .map_err(|_| GatewayError("Cannot read the approved task snapshot.".into()))?
    } else {
        let Some(raw) = given else { return Ok(None) };
        let cfg = Config::new(None)?;
        let Ok(Some(snapshot)) = design_material::task_word_exception(raw, &cfg, material) else {
            return Ok(None);
        };
        let text = snapshot.to_string();
        if digest != &sha256_hex(&text) {
            return Ok(None);
        }
        journal.write_text(file, &text)?;
        engine::boundary::cut("pin approved task words");
        snapshot
    };
    match snapshot["withWords"].take() {
        Value::Object(fields) => Ok(Some(fields)),
        _ => fail("The approved task snapshot is missing its task fields."),
    }
}

fn owner_reply<'a>(journal: &'a Journal, step: &str) -> Option<&'a str> {
    journal
        .events()
        .iter()
        .rev()
        .find(|event| event["step"] == step && event["kind"] == "rerun")?["ownerAnswer"]
        .as_str()
        .map(str::trim)
}

enum ModelStep<'a> {
    Plan { feedback: Option<PlanGap<'a>> },
    Facts { name: String, question: &'a Value },
    Draft,
    Fix,
    Fix2,
    Review,
    ReviewFix,
    ReviewFix2,
}

impl ModelStep<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Plan { feedback: None } => "plan",
            Self::Plan { feedback: Some(_) } => "replan",
            Self::Facts { name, .. } => name,
            Self::Draft => "draft",
            Self::Fix => "fix",
            Self::Fix2 => "fix 2",
            Self::Review => "review",
            Self::ReviewFix => "review fix",
            Self::ReviewFix2 => "review fix 2",
        }
    }

    fn role(&self) -> &'static str {
        match self {
            Self::Plan { .. } | Self::Facts { .. } => "researcher",
            Self::Draft | Self::Fix | Self::Fix2 => "writer",
            Self::Review | Self::ReviewFix | Self::ReviewFix2 => "architect",
        }
    }
}

struct Outcome {
    draft: &'static str,
    review: &'static str,
    approved: bool,
}

#[derive(Default)]
struct OwnerDecisions {
    answered: Vec<String>,
    pending: Vec<Value>,
    pending_step: Option<String>,
    closed: bool,
}

impl OwnerDecisions {
    fn from_journal(journal: &Journal) -> Self {
        let mut state = Self::default();
        let mut waiting = None;
        for event in journal.events() {
            if event["step"] == TASK_SCREENING_STEP || event["step"] == REVIEW_DECISION_STEP {
                continue;
            }
            if event["step"] == EVIDENCE_STEP {
                state.closed |= event["noNewDecisions"] == true;
                continue;
            }
            if event["kind"] == "waiting" && event["decisions"].is_array() {
                waiting = Some(event);
            }
            let Some(reply) = event["ownerAnswer"].as_str() else {
                continue;
            };
            let Some(wait) = waiting.take().filter(|wait| wait["step"] == event["step"]) else {
                continue;
            };
            let decisions = wait["decisions"].as_array().expect("waiting decisions");
            state.closed |= event["noNewDecisions"] == true;
            state.pending.clear();
            state.pending_step = event["step"].as_str().map(String::from);
            if let Some(confirmed) = event["answeredDecisions"].as_array() {
                state
                    .answered
                    .extend(confirmed.iter().filter_map(Value::as_str).map(String::from));
                state.pending = decisions
                    .iter()
                    .filter(|decision| !state.is_answered(decision))
                    .cloned()
                    .collect();
            } else if let [decision] = decisions.as_slice() {
                let matches = decision["screened"] != true
                    && decision["options"].as_array().is_some_and(|options| {
                        options
                            .iter()
                            .any(|option| option.as_str() == Some(reply.trim()))
                    });
                if matches {
                    if let Some(question) = decision["question"].as_str() {
                        state.answered.push(question.to_string());
                    }
                }
            }
        }
        state
    }

    fn is_answered(&self, decision: &Value) -> bool {
        let key = decision_key(decision["question"].as_str().unwrap_or(""));
        self.answered
            .iter()
            .any(|question| decision_key(question) == key)
    }

    fn pending_for(&self, step: &str) -> &[Value] {
        if self.pending_step.as_deref() == Some(step) {
            &self.pending
        } else {
            &[]
        }
    }

    fn reconcile(&self, step: &str, draft: &mut Value) {
        let pending = self.pending_for(step);
        if draft["ownerDecisionsReconciled"] == true
            || (self.answered.is_empty() && pending.is_empty() && !self.closed)
        {
            return;
        }
        let Some(decisions) = draft["ownerDecisions"].as_array_mut() else {
            return;
        };
        decisions.retain(|decision| !self.is_answered(decision));
        for pending in pending {
            let key = decision_key(pending["question"].as_str().unwrap_or(""));
            if !decisions
                .iter()
                .any(|decision| decision_key(decision["question"].as_str().unwrap_or("")) == key)
            {
                decisions.push(pending.clone());
            }
        }
        if self.closed && !decisions.is_empty() {
            let assumptions = decisions
                .drain(..)
                .map(|decision| {
                    let question = decision["question"]
                        .as_str()
                        .unwrap_or("")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    if let Some(default) = decision["default"].as_str() {
                        let proposed = default.split_whitespace().collect::<Vec<_>>().join(" ");
                        format!("- {question} Provisional assumption is {proposed}.")
                    } else {
                        format!("- {question} The choice remains open.")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            draft["markdown"] = json!(format!(
                "{}\n\n## Assumptions\n\n{assumptions}",
                draft_markdown(draft)
            ));
        }
        draft["ownerDecisionsReconciled"] = json!(true);
    }
}

fn decision_key(question: &str) -> String {
    let folded = question
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let end = [
        " (ответ владельца",
        " — ответ владельца",
        " - ответ владельца",
        " (owner's answer",
        " — owner answer",
    ]
    .into_iter()
    .filter_map(|suffix| folded.find(suffix))
    .min()
    .unwrap_or(folded.len());
    folded[..end]
        .trim_end_matches([' ', '?', '.', ':'])
        .to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EvidenceReply {
    Continue,
    AddSources,
    Stop,
}

impl EvidenceReply {
    fn from_journal(journal: &Journal) -> Option<Self> {
        match owner_reply(journal, EVIDENCE_STEP)? {
            CONTINUE_ANYWAY => Some(Self::Continue),
            ADD_SOURCES => Some(Self::AddSources),
            STOP => Some(Self::Stop),
            _ => None,
        }
    }
}

struct PlanGap<'a> {
    reason: &'static str,
    questions: Vec<&'a str>,
}

impl PlanGap<'_> {
    fn message(&self) -> String {
        format!("{}\n- {}", self.reason, self.questions.join("\n- "))
    }
}

enum Next<'a> {
    Call(ModelStep<'a>),
    Wait(&'static str),
    NoRepositoryFacts(FactCounts),
    RefusePlan(PlanGap<'a>),
    ReviewClarifications(Outcome),
    Finish(Outcome),
}

fn has_repositories(material: &Value) -> bool {
    material["sources"]
        .as_array()
        .is_some_and(|sources| !sources.is_empty())
}

fn next_step<'a>(
    material: &'a Value,
    steps: &'a Map<String, Value>,
    research_started: bool,
    draft_started: bool,
    evidence_reply: Option<EvidenceReply>,
    revise: bool,
) -> Result<Next<'a>> {
    let questions = if material["needsPlan"] == true {
        let Some(plan) = steps.get("plan") else {
            return Ok(Next::Call(ModelStep::Plan { feedback: None }));
        };
        let revised = steps.get("replan");
        let questions = &revised.unwrap_or(plan)["questions"];
        if has_repositories(material) && !research_started {
            if let Some(gap) = plan_gap(material, questions) {
                return Ok(if revised.is_some() {
                    Next::RefusePlan(gap)
                } else {
                    Next::Call(ModelStep::Plan {
                        feedback: Some(gap),
                    })
                });
            }
        }
        questions
    } else {
        &material["questions"]
    };
    let questions = questions
        .as_array()
        .ok_or_else(|| GatewayError("The journal has no research question list.".into()))?;
    for (index, question) in questions.iter().enumerate() {
        let name = format!("facts {}", index + 1);
        if !steps.contains_key(&name) {
            return Ok(Next::Call(ModelStep::Facts { name, question }));
        }
    }
    if !draft_started
        && has_repositories(material)
        && evidence_reply != Some(EvidenceReply::Continue)
    {
        let counts = FactCounts::from_steps(material, steps);
        if counts.repository == 0 {
            return Ok(Next::NoRepositoryFacts(counts));
        }
    }
    for (draft_name, review_name, write, review) in [
        ("draft", "review", ModelStep::Draft, ModelStep::Review),
        ("fix", "review fix", ModelStep::Fix, ModelStep::ReviewFix),
    ] {
        let Some(draft) = steps.get(draft_name) else {
            return Ok(Next::Call(write));
        };
        if draft["ownerDecisions"]
            .as_array()
            .is_some_and(|decisions| !decisions.is_empty())
        {
            return Ok(Next::Wait(draft_name));
        }
        let Some(verdict) = steps.get(review_name) else {
            return Ok(Next::Call(review));
        };
        let clear = review_contract::blocking_findings(verdict).next().is_none();
        let outcome = Outcome {
            draft: draft_name,
            review: review_name,
            approved: verdict["verdict"] == "approved" && clear,
        };
        let clarification = verdict["verdict"] == "blocked"
            || ((clear
                && verdict["findings"]
                    .as_array()
                    .is_some_and(|findings| !findings.is_empty()))
                || (draft_name == "fix" && verdict["verdict"] == "changes_requested"));
        if clarification && revise {
            let Some(revised) = steps.get("fix 2") else {
                return Ok(Next::Call(ModelStep::Fix2));
            };
            if revised["ownerDecisions"]
                .as_array()
                .is_some_and(|decisions| !decisions.is_empty())
            {
                return Ok(Next::Wait("fix 2"));
            }
            let Some(final_review) = steps.get("review fix 2") else {
                return Ok(Next::Call(ModelStep::ReviewFix2));
            };
            return Ok(Next::Finish(Outcome {
                draft: "fix 2",
                review: "review fix 2",
                approved: final_review["verdict"] == "approved"
                    && review_contract::blocking_findings(final_review)
                        .next()
                        .is_none(),
            }));
        }
        if clarification {
            return Ok(Next::ReviewClarifications(outcome));
        }
        if outcome.approved || draft_name == "fix" {
            return Ok(Next::Finish(outcome));
        }
    }
    unreachable!("the final review produces an outcome")
}

fn decision_screening(step: &str, draft: &Value) -> Option<String> {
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

fn review_screening(steps: &Map<String, Value>) -> Option<String> {
    let mut fields: BTreeMap<(&str, &str), BTreeSet<&str>> = BTreeMap::new();
    for (step, review) in steps
        .iter()
        .filter(|(step, _)| matches!(step.as_str(), "review" | "review fix" | "review fix 2"))
    {
        for entry in review["rejectedLines"].as_array().into_iter().flatten() {
            if let (Some(field), Some(reason)) = (entry["field"].as_str(), entry["reason"].as_str())
            {
                fields
                    .entry((step.as_str(), field))
                    .or_default()
                    .insert(reason);
            }
        }
    }
    (!fields.is_empty()).then(|| {
        format!(
            "Review screening removed text from {} field(s): {}.",
            fields.len(),
            fields
                .into_iter()
                .map(|((step, field), reasons)| format!(
                    "{step}: {field} ({})",
                    reasons.into_iter().collect::<Vec<_>>().join(", ")
                ))
                .collect::<Vec<_>>()
                .join("; ")
        )
    })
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
            assert_eq!(
                question.contains("resume in the foreground"),
                restored_fits
            );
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

    #[test]
    fn review_screening_counts_fields_once_and_sorts_reasons() {
        let steps = json!({
            "review": {"rejectedLines": [
                {"field": "summary", "reason": "private-word"},
                {"field": "summary", "reason": "credential"},
                {"field": "summary", "reason": "credential"}
            ]},
            "draft": {"rejectedLines": [
                {"field": "markdown", "reason": "private-word"}
            ]}
        });
        assert_eq!(
            review_screening(steps.as_object().unwrap()).as_deref(),
            Some("Review screening removed text from 1 field(s): review: summary (credential, private-word).")
        );

        let steps = json!({
            "review fix": {"rejectedLines": [
                {"field": "summary", "reason": "private-word"}
            ]},
            "review": {"rejectedLines": [
                {"field": "summary", "reason": "credential"}
            ]}
        });
        assert_eq!(
            review_screening(steps.as_object().unwrap()).as_deref(),
            Some("Review screening removed text from 2 field(s): review: summary (credential); review fix: summary (private-word).")
        );
    }
}

fn review_question(review: &Value, steps: &Map<String, Value>) -> String {
    let mut question = if review["verdict"] == "blocked" {
        let mut text = String::from("The reviewer could not judge the brief.");
        for item in review["notVerified"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let excerpt: String = item.chars().take(300).collect();
            let excerpt = excerpt.split_whitespace().collect::<Vec<_>>().join(" ");
            text.push_str(&format!("\n- {excerpt}"));
            if item.chars().count() > 300 {
                text.push('…');
            }
        }
        text.push_str("\nHow should the brief proceed?");
        text
    } else {
        String::from("Review findings remain. How should the brief proceed?")
    };
    if let Some(screening) = review_screening(steps) {
        question.push('\n');
        question.push_str(&screening);
    }
    question
}

fn wait_for_owner(
    journal: &mut Journal,
    step: &str,
    questions: &Value,
    draft: Option<&Path>,
    mut result: Value,
) -> Result<Exit> {
    let decisions = questions.as_array().into_iter().flatten();
    let mut prompt = decisions
        .clone()
        .filter_map(|item| item["question"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if decisions.into_iter().any(|item| item["screened"] == true) {
        let next = "Rephrase each screened owner decision in your reply.";
        prompt.push('\n');
        prompt.push_str(next);
        result["next"] = json!(next);
    }
    if let Some(screening) = result["decisionScreening"].as_str() {
        prompt.push('\n');
        prompt.push_str(screening);
    }
    if !journal.last_event().is_some_and(|event| {
        event["kind"] == "waiting" && event["step"] == step && event["decisions"] == *questions
    }) {
        journal.append(
            json!({ "kind": "waiting", "step": step, "attempt": journal.attempt(step),
            "question": prompt, "decisions": questions, "draft": draft }),
        )?;
    }
    result["status"] = json!("waiting");
    result["question"] = json!(prompt);
    result["ownerDecisions"] = questions.clone();
    if let Some(path) = draft {
        result["draft"] = json!(path);
    }
    Ok(Exit { code: 2, result })
}

fn model_step(
    journal: &mut Journal,
    cfg: &Config,
    material: &Value,
    run: &Value,
    steps: &Map<String, Value>,
    owner: &OwnerDecisions,
    call: ModelStep<'_>,
) -> std::result::Result<Value, gateway::CallError> {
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
        ModelStep::Draft | ModelStep::Fix | ModelStep::Fix2 => {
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
            if matches!(call, ModelStep::Fix | ModelStep::Fix2) {
                let (draft_name, review_name) = if matches!(call, ModelStep::Fix2) {
                    if steps.contains_key("fix") {
                        ("fix", "review fix")
                    } else {
                        ("draft", "review")
                    }
                } else {
                    ("draft", "review")
                };
                attachments.push((
                    "draft.md".into(),
                    draft_markdown(&steps[draft_name]).into_bytes(),
                ));
                let feedback = cleaned_values(&steps[review_name], &clean);
                attachments.push(("review.json".into(), feedback.to_string().into_bytes()));
                if matches!(call, ModelStep::Fix2) {
                    let answer = owner_reply(journal, REVIEW_DECISION_STEP).unwrap_or_default();
                    attachments.push(("owner-answer.txt".into(), answer.to_string().into_bytes()));
                    preamble.push_str(" Apply the owner's instruction in owner-answer.txt to the reviewed candidate.");
                }
            }
        }
        ModelStep::Review | ModelStep::ReviewFix | ModelStep::ReviewFix2 => {
            schema = review_contract::REVIEW_SCHEMA;
            gateway_role = ROLES[1];
            preamble.push_str("Independently review this brief against the goal and pinned evidence. Flag unsupported facts, ambiguous outcomes, broad scope, and checks that miss the intended behavior.");
            let name = if matches!(call, ModelStep::ReviewFix | ModelStep::ReviewFix2) {
                preamble.push_str("\n\n");
                preamble.push_str(FOLLOW_UP_REVIEW.trim());
                let previous_name =
                    if matches!(call, ModelStep::ReviewFix2) && steps.contains_key("review fix") {
                        "review fix"
                    } else {
                        "review"
                    };
                let previous = cleaned_values(&steps[previous_name], &clean);
                attachments.push(("review.json".into(), previous.to_string().into_bytes()));
                if matches!(call, ModelStep::ReviewFix2) {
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
                    screen_draft(answer, &mut screening)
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

fn plan_gap<'a>(material: &Value, questions: &'a Value) -> Option<PlanGap<'a>> {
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

fn draft_markdown(draft: &Value) -> String {
    draft["markdown"]
        .as_str()
        .unwrap_or("")
        .trim()
        .replace("\r\n", "\n")
}

fn brief(run: &Value, draft: &Value) -> String {
    format!(
        "{}\n{}\n",
        run["marker"].as_str().unwrap_or(""),
        draft_markdown(draft)
    )
}

fn output(path: &Path) -> Result<Option<String>> {
    for ancestor in path.ancestors() {
        if fs::symlink_metadata(ancestor).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return fail("The requested brief path crosses a link.");
        }
    }
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[derive(Default)]
struct FactCounts {
    accepted: usize,
    rejected: usize,
    repository: usize,
}

impl FactCounts {
    fn from_steps(material: &Value, steps: &Map<String, Value>) -> Self {
        let mut counts = Self::default();
        for (_, data) in steps.iter().filter(|(name, _)| name.starts_with("facts ")) {
            let facts = data["facts"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            counts.accepted += facts.len();
            counts.rejected += data["rejectedFacts"].as_array().map(Vec::len).unwrap_or(0);
            counts.repository += data["repositoryFacts"]
                .as_u64()
                .and_then(|count| usize::try_from(count).ok())
                .filter(|&count| count <= facts.len())
                .unwrap_or_else(|| {
                    // Older verified answers have no count. Use the source selection in their pinned inputs.
                    facts
                        .iter()
                        .filter_map(|fact| fact["file"].as_str())
                        .filter(|alias| design_material::repository_alias(material, alias))
                        .count()
                });
        }
        counts
    }

    fn report(&self, result: &mut Value, has_repos: bool) {
        result["facts"] = json!(self.accepted);
        result["rejectedFacts"] = json!(self.rejected);
        if has_repos {
            result["repositoryFacts"] = json!(self.repository);
            result["contextFacts"] = json!(self.accepted - self.repository);
        }
    }
}

fn refuse(journal: &mut Journal, mut result: Value, reason: &str) -> Result<Exit> {
    result["approved"] = json!(false);
    result["refused"] = json!(reason);
    journal.write_value("result.json", &result)?;
    finish(journal, result)
}

fn save_result(
    journal: &mut Journal,
    run: &Value,
    material: &Value,
    steps: &Map<String, Value>,
    mut result: Value,
    decision: Outcome,
) -> Result<Exit> {
    let text = brief(run, &steps[decision.draft]);
    let digest = sha256_hex(&text);
    let candidate = journal.write_text("candidate.md", &text)?;
    result["review"] = steps[decision.review].clone();
    if let Some(screening) = review_screening(steps) {
        result["reviewScreening"] = json!(screening);
    }
    result["reviewedSha256"] = json!(digest);
    result["candidate"] = json!(candidate);
    FactCounts::from_steps(material, steps).report(&mut result, has_repositories(material));
    result["approved"] = json!(decision.approved);
    result["verdict"] = json!(if decision.approved {
        "approved"
    } else {
        "changes_requested"
    });
    if decision.approved {
        let path = Path::new(run["out"].as_str().unwrap_or(""));
        let current = output(path)?.as_deref().map(sha256_hex);
        if current.as_deref() != Some(&digest) {
            if json!(current) != run["previousOutput"] {
                result["approved"] = json!(false);
                result["verdict"] = json!("blocked");
                result["stoppedAt"] = json!("publish brief: the existing output has changed");
            } else {
                journal.append(json!({ "kind": "publishing", "step": "publish brief", "attempt": 1, "digest": digest }))?;
                if let Err(error) = publish(path, &text, current.is_some()) {
                    let at = "infrastructure at publish brief";
                    journal.append(json!({ "kind": "stop", "step": "publish brief", "stoppedAt": at, "what": error.0 }))?;
                    result["approved"] = json!(false);
                    result["stoppedAt"] = json!(at);
                    result["infra"] = json!(error.0);
                    return Ok(Exit { code: 2, result });
                }
                engine::boundary::cut("publish design brief");
            }
        }
        if result["approved"] == true {
            result["path"] = json!(path);
        }
    }
    journal.write_value("result.json", &result)?;
    finish(journal, result)
}

fn finish(journal: &mut Journal, result: Value) -> Result<Exit> {
    if !journal
        .events()
        .iter()
        .any(|event| event["kind"] == "finished")
    {
        journal.append(json!({ "kind": "finished", "step": "result" }))?;
    }
    Ok(Exit {
        code: if result["approved"] == true { 0 } else { 2 },
        result,
    })
}
