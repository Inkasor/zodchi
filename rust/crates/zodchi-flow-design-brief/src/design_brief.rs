//! The design-brief effects: pinned sources, validated model output and publication of the approved Markdown.

use self::model_steps::{decision_screening, draft_markdown, model_step, plan_gap};
use crate::design_material;
use crate::design_review::{
    design_review_action, owner_reply as event_owner_reply, DesignReviewAction,
};
use engine::{
    boundary::Launch,
    catalog::ProjectGate,
    executor, gateway,
    input_common::{args_digest, args_match, TASK_SCREENING_STEP},
    journal::{self, read_project_level, Journal, ProjectLevel},
    models,
    publish::publish,
    Exit,
};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::Path;
use zodchi_core::{
    config::Config,
    role::{load_role, Overrides},
    util::{fail, iso, sha256_hex, GatewayError, Result},
};
use zodchi_flow_engine as engine;

mod model_steps;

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
    let level = read_project_level(&run)?;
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
    if let Some(level) = level {
        context["projectLevel"] = json!(level.as_str());
    }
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
            journal.events(),
        )? {
            Next::Call(call) => call,
            Next::Wait(step) => {
                let draft = &steps[step];
                let path = journal.write_text(&format!("{step}.md"), &brief(&run, draft, level))?;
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
            Next::ReviewClarifications {
                draft,
                review,
                question,
            } => {
                let path =
                    journal.write_text("candidate.md", &brief(&run, &steps[draft], level))?;
                context["review"] = steps[review].clone();
                FactCounts::from_steps(&material, &steps)
                    .report(&mut context, has_repositories(&material));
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
            Next::Finish((outcome, stopped)) => {
                if stopped {
                    context["stoppedAt"] = json!("owner stopped at review clarifications");
                }
                return save_result(
                    &mut journal,
                    &run,
                    &material,
                    &steps,
                    context,
                    outcome,
                    level,
                );
            }
        };
        let step = call.name().to_string();
        match model_step(
            &mut journal,
            &cfg,
            &material,
            (&run, level),
            &steps,
            &owner,
            call,
        ) {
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
    event_owner_reply(journal.events(), step)
}

enum ModelStep<'a> {
    Plan {
        feedback: Option<PlanGap<'a>>,
    },
    Facts {
        name: String,
        question: &'a Value,
    },
    Draft,
    Fix,
    Fix2 {
        draft: &'static str,
        review: &'static str,
        owner_answer: String,
    },
    Review,
    ReviewFix,
    ReviewFix2 {
        previous_review: &'static str,
    },
}

impl ModelStep<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Plan { feedback: None } => "plan",
            Self::Plan { feedback: Some(_) } => "replan",
            Self::Facts { name, .. } => name,
            Self::Draft => "draft",
            Self::Fix => "fix",
            Self::Fix2 { .. } => "fix 2",
            Self::Review => "review",
            Self::ReviewFix => "review fix",
            Self::ReviewFix2 { .. } => "review fix 2",
        }
    }

    fn role(&self) -> &'static str {
        match self {
            Self::Plan { .. } | Self::Facts { .. } => "researcher",
            Self::Draft | Self::Fix | Self::Fix2 { .. } => "writer",
            Self::Review | Self::ReviewFix | Self::ReviewFix2 { .. } => "architect",
        }
    }
}

struct Outcome {
    draft: &'static str,
    review: &'static str,
    approved: bool,
    review_screening: Option<String>,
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
    ReviewClarifications {
        draft: &'static str,
        review: &'static str,
        question: String,
    },
    Finish((Outcome, bool)),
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
    events: &[Value],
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
    Ok(match design_review_action(steps, events) {
        DesignReviewAction::Draft => Next::Call(ModelStep::Draft),
        DesignReviewAction::Review => Next::Call(ModelStep::Review),
        DesignReviewAction::Fix => Next::Call(ModelStep::Fix),
        DesignReviewAction::ReviewFix => Next::Call(ModelStep::ReviewFix),
        DesignReviewAction::Fix2 {
            draft,
            review,
            owner_answer,
        } => Next::Call(ModelStep::Fix2 {
            draft,
            review,
            owner_answer,
        }),
        DesignReviewAction::ReviewFix2 { previous_review } => {
            Next::Call(ModelStep::ReviewFix2 { previous_review })
        }
        DesignReviewAction::WaitForDraft(draft) => Next::Wait(draft),
        DesignReviewAction::WaitForClarifications {
            draft,
            review,
            question,
        } => Next::ReviewClarifications {
            draft,
            review,
            question,
        },
        DesignReviewAction::Finish {
            draft,
            review,
            approved,
            stopped_by_owner,
            review_screening,
        } => Next::Finish((
            Outcome {
                draft,
                review,
                approved,
                review_screening,
            },
            stopped_by_owner,
        )),
    })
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

fn brief(run: &Value, draft: &Value, level: Option<ProjectLevel>) -> String {
    let declaration = level
        .map(|level| format!("Level: {}\n", level.as_str()))
        .unwrap_or_default();
    format!(
        "{}\n{}{}\n",
        run["marker"].as_str().unwrap_or(""),
        declaration,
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
    level: Option<ProjectLevel>,
) -> Result<Exit> {
    let mut text = brief(run, &steps[decision.draft], level);
    let mut destination = None;
    if decision.approved && level.is_some() {
        let legacy = brief(run, &steps[decision.draft], None);
        let legacy_digest = sha256_hex(&legacy);
        let recorded = journal.last("publishing", "publish brief", 1);
        if recorded.and_then(|event| event["digest"].as_str()) == Some(&legacy_digest) {
            let snapshot = output(Path::new(run["out"].as_str().unwrap_or("")))?;
            if snapshot.as_deref() == Some(legacy.as_str()) {
                text = legacy;
            }
            destination = Some(snapshot);
        }
    }
    let digest = sha256_hex(&text);
    let candidate = journal.write_text("candidate.md", &text)?;
    result["review"] = steps[decision.review].clone();
    if let Some(screening) = decision.review_screening {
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
        let current = match destination {
            Some(snapshot) => snapshot,
            None => output(path)?,
        }
        .as_deref()
        .map(sha256_hex);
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

#[cfg(test)]
mod project_level_tests;
