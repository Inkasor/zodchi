use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, FlowWorld, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use zodchi_flow_engine::video_media;

const MATH: &str = "src/math.mjs";
const MATH_ALIAS: &str = "repo1/src/math.mjs";
const EXTRACT_ALIAS: &str = "context-1.md";

struct BriefCommand {
    code: i32,
    json: Value,
    stdout: String,
    stderr: String,
}

fn flow(
    w: &mut World,
    exe: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> io::Result<BriefCommand> {
    let argv = std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let cwd = w.dir.clone();
    let (code, stdout, stderr) = w.command_with_env(exe, &argv, &cwd, env)?;
    // The oracle treats command output without a JSON document as null.
    let json = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    Ok(BriefCommand {
        code,
        json,
        stdout,
        stderr,
    })
}

fn args_for(w: &World, f: &FlowWorld, output: &Path, extra: Value) -> io::Result<PathBuf> {
    let mut args = json!({
        "label": "clamp",
        "goal": "Keep the clamp output within the requested range.",
        "repos": [f.repo], "out": output, "publicRepo": true,
        "questions": [{"question": "What does clamp do today?", "files": [MATH]}],
        "models": {"architect": {"candidates": [
            {"provider": "codex", "model": "fake-architect", "effort": "high"}
        ]}},
    });
    let Value::Object(fields) = extra else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "brief args overrides must be an object",
        ));
    };
    args.as_object_mut().unwrap().extend(fields);
    let path = w.dir.join("brief-input.json");
    fs::write(&path, serde_json::to_vec(&args)?)?;
    Ok(path)
}

fn start(w: &mut World, exe: &Path, args: &Path, env: &[(&str, &str)]) -> io::Result<BriefCommand> {
    flow(
        w,
        exe,
        &["design-brief", "--args", &args.to_string_lossy()],
        env,
    )
}

fn resume(w: &mut World, exe: &Path, id: &str, env: &[(&str, &str)]) -> io::Result<BriefCommand> {
    flow(w, exe, &["design-brief", "--resume", id], env)
}

fn fact(claim: &str, file: &str, line: usize, quote: &str) -> Value {
    json!({"claim": claim, "file": file, "line": line, "quote": quote})
}

fn clamp_fact(line: usize, quote: &str) -> Value {
    fact(
        "The clamp implementation currently returns the original value.",
        MATH_ALIAS,
        line,
        quote,
    )
}

fn facts(quote: &str) -> Value {
    json!({"facts": [clamp_fact(1, quote)], "unknowns": []})
}

fn draft(criterion: &str, decisions: Vec<Value>) -> Value {
    json!({
        "markdown": format!("# Bounded clamp\n\n## Goal\nRespect the specified limits.\n\n## Review boundary\nImportant: clamp must return the limit when the input exceeds it.\nOut of scope: a new module layout.\n\n## Checks\n{criterion}"),
        "ownerDecisions": decisions,
        "unverified": [],
    })
}

fn string<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("missing string field {field}")))
}

fn array<'a>(value: &'a Value, field: &str) -> io::Result<&'a [Value]> {
    value[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(format!("missing array field {field}")))
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|value| value.contains(text))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn json_lines(text: &str) -> io::Result<Vec<Value>> {
    text.trim()
        .lines()
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn prompts(f: &FlowWorld) -> io::Result<Vec<String>> {
    json_lines(&fs::read_to_string(f.codex.join("fake-turns.jsonl"))?)?
        .iter()
        .map(|turn| string(turn, "prompt").map(str::to_owned))
        .collect()
}

fn done<'a>(events: &'a [Value], step: &str) -> io::Result<&'a Value> {
    events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == step)
        .and_then(|event| event.get("result"))
        .ok_or_else(|| io::Error::other(format!("no completed result for {step}")))
}

fn run_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| {
            entry?
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("non-Unicode flow run name"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

fn first_run(runs: &[String]) -> io::Result<&str> {
    runs.first()
        .map(String::as_str)
        .ok_or_else(|| io::Error::other("no flow run created"))
}

fn events_text(journal: &str) -> io::Result<String> {
    fs::read_to_string(Path::new(journal).join("events.jsonl"))
}

fn assignment(name: &str, value: &str) -> String {
    format!("{name} = {}", json!(value))
}

pub fn flow_design_brief_unfit_plan(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-unfit-plan";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let output = w.dir.join("unfit-brief.md");
        let questions = [
            "Where is clamp implemented?",
            "Which arguments does clamp read?",
            "What result does clamp return?",
            "Where do callers use clamp?",
            "Which tests exercise the limits?",
        ];
        let unsourced = json!({"questions": questions.map(|question| json!({"question": question, "files": []}))});
        f.answer("plan", &unsourced)?;
        f.answer("replan", &unsourced)?;
        let args = args_for(w, &f, &output, json!({"questions": []}))?;
        let refused = start(w, exe, &args, &[])?;
        let steps = f.steps()?;
        let published = output.try_exists()?;
        observe(w, observations, "stepsAfterUngroundedPlans", json!(steps));
        observe(w, observations, "unfitBriefExists", json!(published));
        w.assertion(
            "two ungrounded plans refuse the run and name all five questions".into(),
            refused.code == 2
                && refused.json["approved"] == false
                && refused.json["offendingQuestions"] == json!(questions)
                && steps == ["plan", "replan"]
                && !published,
        )?;
        w.assertion(
            "the refusal explains the missing repository evidence by question".into(),
            questions
                .iter()
                .all(|question| contains(&refused.json["refused"], question)),
        )?;

        let recovered = resume(w, exe, string(&refused.json, "runId")?, &[])?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterRefusalResume", json!(steps));
        w.assertion(
            "resuming a refusal uses the same result without a third planning call".into(),
            recovered.code == 2
                && recovered.json["offendingQuestions"] == json!(questions)
                && steps == ["plan", "replan"],
        )?;

        let general = questions
            .iter()
            .enumerate()
            .map(|(index, question)| {
                let files: &[&str] = if index == 0 { &[MATH_ALIAS] } else { &[] };
                json!({"question": question, "files": files, "notCode": true})
            })
            .collect::<Vec<_>>();
        let general = json!({"questions": general});
        f.answer("plan", &general)?;
        f.answer("replan", &general)?;
        let args = args_for(w, &f, &output, json!({"questions": []}))?;
        let all_general = start(w, exe, &args, &[])?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterAllGeneralPlans", json!(steps));
        w.assertion(
            "marking every question notCode fails even with a repository alias in the plan".into(),
            all_general.code == 2
                && all_general.json["offendingQuestions"] == json!(questions)
                && steps == ["plan", "replan", "plan", "replan"],
        )?;
        w.assertion(
            "the refusal explains why all-general questions are unfit".into(),
            contains(&all_general.json["refused"], "notCode"),
        )?;

        let runs = w.zhome.join("flows");
        let before = run_names(&runs)?;
        observe(
            w,
            observations,
            "runsBeforeMissingRepository",
            json!(before),
        );
        let args = args_for(w, &f, &output, json!({"repos": []}))?;
        let without_repos = start(w, exe, &args, &[])?;
        let after = run_names(&runs)?;
        let steps = f.steps()?;
        observe(w, observations, "runsAfterMissingRepository", json!(after));
        observe(w, observations, "stepsAfterMissingRepository", json!(steps));
        w.assertion(
            "the no-repository result and lack of run events stay the same".into(),
            without_repos.code == 2
                && without_repos.json
                    == json!({
                        "workflow": "design-brief", "approved": false,
                        "refused": "Design brief needs at least one repository.",
                    })
                && after == before
                && steps == ["plan", "replan", "plan", "replan"],
        )
    })
}

pub fn flow_design_brief_owner_closed(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-owner-closed";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let output = w.dir.join("owner-closed-brief.md");
        let args = args_for(w, &f, &output, json!({}))?;
        let first = json!({"question": "Which limit should lead?", "options": ["Lower", "Upper"], "default": "Upper"});
        let second = json!({"question": "Should the old result be retained?", "options": ["Keep it", "Replace it"], "default": "Keep it"});
        let next = json!({"question": "Should the next job be scheduled?", "options": ["Schedule it", "Leave it idle"], "default": "Leave it idle"});
        let mut initial = draft(
            "Проверить верхний предел.",
            vec![first.clone(), second.clone()],
        );
        initial["markdown"] = json!(string(&initial, "markdown")?
            .replacen("## Review boundary", "## Границы ревью", 1)
            .replacen("## Checks", "## Проверки", 1));
        f.answer("facts 1", &facts(STUB.trim()))?;
        f.answer("draft", &initial)?;
        let started = start(w, exe, &args, &[])?;
        w.assertion(
            "the localized brief reaches its owner questions".into(),
            started.code == 2
                && started.json["status"] == "waiting"
                && started.json["ownerDecisions"]
                    .as_array()
                    .is_some_and(|items| items.len() == 2),
        )?;
        let run = string(&started.json, "runId")?;
        let initial_file = fs::read_to_string(string(&started.json, "draft")?)?;
        observe(w, observations, "initialDraft", json!(initial_file));
        w.assertion(
            "the engine emits canonical headings".into(),
            initial_file.contains("\n## Review boundary\n")
                && initial_file.contains("\n## Checks\n"),
        )?;

        let reply = w.dir.join("owner-answer.txt");
        let reply_arg = reply.to_string_lossy();
        fs::write(&reply, "Use the upper limit.")?;
        let invalid = flow(
            w,
            exe,
            &["reply", run, "--file", &reply_arg, "--answered", "3"],
            &[],
        )?;
        w.assertion(
            "numbers outside the displayed list are refused".into(),
            invalid.code != 0,
        )?;
        let partial = flow(
            w,
            exe,
            &["reply", run, "--file", &reply_arg, "--answered", "1"],
            &[],
        )?;
        w.assertion(
            "the owner confirms just the first question".into(),
            partial.code == 0,
        )?;

        let repeated_question = format!(
            "{} (ответ владельца: верхний предел)",
            string(&first, "question")?
        );
        let mut repeated = first;
        repeated["question"] = json!(repeated_question);
        f.answer(
            "draft",
            &draft(
                "Check the upper limit.",
                vec![repeated.clone(), next.clone()],
            ),
        )?;
        let waiting = resume(w, exe, run, &[])?;
        let open = waiting.json["ownerDecisions"].as_array().map(|items| {
            items
                .iter()
                .map(|item| &item["question"])
                .collect::<Vec<_>>()
        });
        w.assertion(
            "the repeated question is removed and both open questions remain visible".into(),
            open.as_deref() == Some(&[&next["question"], &second["question"]][..]),
        )?;
        fs::write(&reply, "Keep it.")?;
        let closed = flow(
            w,
            exe,
            &[
                "reply",
                run,
                "--file",
                &reply_arg,
                "--answered",
                "2",
                "--no-new-decisions",
            ],
            &[],
        )?;
        w.assertion(
            "the owner answers one item and closes the decision round".into(),
            closed.code == 0,
        )?;
        let next_question = string(&next, "question")?.to_owned();
        f.answer(
            "draft",
            &draft(
                "Check the upper limit and preserve the old result.",
                vec![second, next, repeated],
            ),
        )?;
        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        let cut = resume(w, exe, run, &[("ZODCHI_FLOW_CUT", "publish design brief")])?;
        w.assertion(
            "the draft reaches review and publication without a third owner round".into(),
            cut.code == 75,
        )?;
        let result = resume(w, exe, run, &[])?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterPublicationResume", json!(steps));
        w.assertion(
            "resuming preserves the research and the approved revision".into(),
            result.code == 0
                && result.json["approved"] == true
                && steps == ["facts 1", "draft", "draft", "draft", "review"],
        )?;
        let brief = fs::read_to_string(output)?;
        observe(w, observations, "publishedBrief", json!(brief));
        w.assertion(
            "assumptions are written once across resume".into(),
            brief.split("\n## Assumptions\n").count() == 2,
        )?;
        w.assertion("the unresolved choice is a provisional assumption and the answered question stays closed".into(),
            brief.contains(&next_question) && brief.contains("Provisional assumption is Leave it idle.")
                && !brief.contains(&repeated_question))
    })
}

pub fn flow_design_brief_screened_evidence(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-screened-evidence";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let legacy = "[a line that may hold a credential is left out]";
        let withheld = "[source line withheld]";
        let fixture_value = "screening-fixture-value";
        let private_word = "Fixture Person";
        let denylist = w.dir.join("fixture-private-words.txt");
        fs::write(&denylist, format!("{private_word}\n"))?;
        let denylist_arg = denylist.to_string_lossy();
        let env = [("ZODCHI_DENYLIST", denylist_arg.as_ref())];
        let template_line = "export const text = `sample`;";
        let excerpt = "token == expected";
        let comparison = format!("export const matches = (token, expected) => {excerpt};");
        let compared = format!("return {excerpt};");
        let source = f.repo.join(MATH);
        let added = format!("{template_line}\nconst {};\n{comparison}\nexport function matchesExpected(token, expected) {{\n  {compared}\n}}\n",
            assignment("api_key", fixture_value));
        fs::OpenOptions::new()
            .append(true)
            .open(&source)?
            .write_all(added.as_bytes())?;
        fixture_commit(
            &f.repo,
            &["-qm", "add a line that must be withheld", "--", MATH],
        )?;

        let args = args_for(w, &f, &w.dir.join("screened-brief.md"), json!({}))?;
        let excerpt_fact = clamp_fact(1, "=> x;");
        let template_fact = clamp_fact(2, r"2 export const text = \`sample\`");
        f.answer(
            "facts 1",
            &json!({
                "facts": [excerpt_fact, template_fact, clamp_fact(3, withheld),
                    clamp_fact(1, "unknown implementation"), clamp_fact(2, "=> x;")],
                "unknowns": [format!("Line 3 is unavailable: {legacy}."),
                    "The result has to be confirmed with Fixture Person."],
            }),
        )?;
        f.answer("draft", &draft("Run the clamp scenario.", vec![]))?;
        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        let interrupted = start(
            w,
            exe,
            &args,
            &[env[0], ("ZODCHI_FLOW_CUT", "submit facts 1")],
        )?;
        w.assertion(
            "there is a saved request before the facts are validated".into(),
            interrupted.code == 75,
        )?;
        let runs = w.zhome.join("flows");
        let after_cut = run_names(&runs)?;
        let run = first_run(&after_cut)?;
        observe(w, observations, "firstRunAfterFactsCut", json!(run));
        let result = resume(w, exe, run, &env)?;
        w.assertion(
            "the saved answer passes screening and keeps the verified facts".into(),
            result.code == 0
                && result.json["facts"] == 2
                && result.json["rejectedFacts"] == 3
                && result.json["infra"].is_null(),
        )?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterFactsResume", json!(steps));
        w.assertion(
            "continuing sends no second facts request".into(),
            steps == ["facts 1", "draft", "review"],
        )?;
        let first_prompts = prompts(&f)?;
        let facts_prompt = &first_prompts[0];
        let draft_prompt = &first_prompts[1];
        observe(w, observations, "screenedFactsPrompt", json!(facts_prompt));
        w.assertion(
            "the source hides the sensitive line with a neutral placeholder".into(),
            facts_prompt.contains(&format!("3 {withheld}"))
                && !facts_prompt.contains(fixture_value),
        )?;
        w.assertion("a clean task keeps the repository screening rule for a line containing a credential keyword".into(),
            facts_prompt.contains(&format!("\n4 {withheld}\n")) && !facts_prompt.contains(&comparison))?;
        observe(w, observations, "screenedDraftPrompt", json!(draft_prompt));
        w.assertion("the draft receives the full verified lines after accepting excerpts, numbering and escaped backticks".into(),
            draft_prompt.contains(&serde_json::to_string(STUB.trim())?)
                && draft_prompt.contains(&serde_json::to_string(template_line)?))?;
        let journal = runs.join(run).join("events.jsonl");
        let events = json_lines(&fs::read_to_string(journal)?)?;
        let evidence = done(&events, "facts 1")?;
        observe(w, observations, "screenedFactsResult", evidence.clone());
        let rejected = array(evidence, "rejectedFacts")?
            .iter()
            .map(|entry| &entry["fact"])
            .collect::<Vec<_>>();
        w.assertion(
            "the journal records each rejected fact by its original position".into(),
            json!(rejected) == json!([3, 4, 5]),
        )?;
        w.assertion(
            "screening an unresolved point leaves the verified facts intact".into(),
            evidence["withheldUnknowns"] == 1,
        )?;
        w.assertion(
            "the writer sees the missing information without the private text".into(),
            !draft_prompt.contains(private_word)
                && draft_prompt.contains("unresolved points were withheld"),
        )?;
        w.assertion(
            "the incorrect citation is absent from the draft input".into(),
            !draft_prompt.contains("unknown implementation"),
        )?;

        let refused_args = args_for(w, &f, &w.dir.join("refused-brief.md"), json!({}))?;
        let mut unsafe_fact = excerpt_fact.clone();
        unsafe_fact["claim"] = json!(format!("{legacy} {}", assignment("api_key", fixture_value)));
        f.answer("facts 1", &json!({"facts": [unsafe_fact], "unknowns": []}))?;
        let unsafe_result = start(w, exe, &refused_args, &env)?;
        w.assertion(
            "a placeholder does not exempt nearby sensitive text".into(),
            unsafe_result.code == 2
                && contains(
                    &unsafe_result.json["infra"],
                    "would change during screening",
                ),
        )?;

        let context_lines = ["The rollout uses the upper limit.", "Keep the old result."];
        fs::write(&source, format!("{}\n", context_lines.join("\n")))?;
        let questions = [
            "What does the pinned implementation contain?",
            "What did the owner choose for rollout?",
        ];
        let mixed_args = args_for(
            w,
            &f,
            &w.dir.join("mixed-evidence.md"),
            json!({"questions": questions, "context": [source]}),
        )?;
        let other_alias = "repo1/src/other.mjs";
        f.answer(
            "plan",
            &json!({"questions": [
                {"question": questions[0], "files": [MATH_ALIAS, other_alias]},
                {"question": questions[1], "files": [], "notCode": true},
            ]}),
        )?;
        f.answer(
            "facts 1",
            &json!({"facts": [
            clamp_fact(1, STUB.trim()),
            fact("The source also defines text.", MATH_ALIAS, 2, template_line),
            fact("The other module exports a constant.", other_alias, 1, "export const other = 1;"),
            fact("The source states the rollout policy.", MATH_ALIAS, 1, context_lines[0]),
            fact("The comparison checks equality.", MATH_ALIAS, 6, &compared),
            fact("The comparison uses the expected value.", MATH_ALIAS, 6, excerpt),
        ], "unknowns": []}),
        )?;
        let context_facts = context_lines
            .iter()
            .enumerate()
            .map(|(index, quote)| fact(quote, EXTRACT_ALIAS, index + 1, quote))
            .collect::<Vec<_>>();
        f.answer("facts 2", &json!({"facts": context_facts, "unknowns": []}))?;
        let existing = run_names(&runs)?;
        let prior_turns = f.steps()?.len();
        observe(w, observations, "runsBeforeMixedPlan", json!(existing));
        observe(
            w,
            observations,
            "turnCountBeforeMixedPlan",
            json!(prior_turns),
        );
        let cut = start(
            w,
            exe,
            &mixed_args,
            &[env[0], ("ZODCHI_FLOW_CUT", "submit facts 2")],
        )?;
        w.assertion(
            "a single notCode question can use the attached context without a file hint".into(),
            cut.code == 75,
        )?;
        let after = run_names(&runs)?;
        let mixed_run = after
            .iter()
            .find(|id| !existing.contains(id))
            .ok_or_else(|| io::Error::other("no mixed evidence run created"))?;
        observe(w, observations, "mixedRunAfterCut", json!(mixed_run));
        let mixed = resume(w, exe, mixed_run, &env)?;
        w.assertion("one path supplies distinct pinned and attached texts, and a quote from the wrong origin is rejected".into(),
            mixed.code == 0 && mixed.json["facts"] == 7 && mixed.json["repositoryFacts"] == 5
                && mixed.json["contextFacts"] == 2 && mixed.json["rejectedFacts"] == 1)?;
        let mixed_events = json_lines(&events_text(string(&mixed.json, "journal")?)?)?;
        let repo_facts = array(done(&mixed_events, "facts 1")?, "facts")?;
        let repo_comparisons = repo_facts[repo_facts.len().saturating_sub(2)..]
            .iter()
            .map(|entry| json!([entry["file"], entry["line"], entry["quote"]]))
            .collect::<Vec<_>>();
        observe(
            w,
            observations,
            "mixedRepositoryComparisons",
            json!(repo_comparisons),
        );
        w.assertion("the full quote and excerpt both verify against the identifier comparison in the pinned Git source".into(),
            json!(repo_comparisons) == json!([[MATH_ALIAS, 6, compared], [MATH_ALIAS, 6, compared]]))?;
        let steps = f.steps()?;
        let mixed_steps = steps.get(prior_turns..).unwrap_or_default();
        observe(w, observations, "stepsAfterMixedResume", json!(mixed_steps));
        w.assertion(
            "the mixed plan and the two sets of evidence are reused across the interruption".into(),
            mixed_steps == ["plan", "facts 1", "facts 2", "draft", "review"],
        )?;

        let invented = format!("sk-live-{}", "inventedvalue".repeat(3));
        let invented_line = "Use a token.";
        let extract = w.dir.join("comparison-extract.md");
        fs::write(&extract, format!("{comparison}\n"))?;
        let question = "What does the supplied comparison check?";
        f.answer("plan", &json!({"questions": [{"question": question, "files": [MATH_ALIAS, EXTRACT_ALIAS], "notCode": false}]}))?;
        let comparison_claim = "The comparison checks equality.";
        f.answer(
            "facts 1",
            &json!({"facts": [
            fact(comparison_claim, EXTRACT_ALIAS, 1, &comparison),
            fact("The comparison uses the expected value.", EXTRACT_ALIAS, 1, excerpt),
            fact(&format!("An invented value is {invented}."), EXTRACT_ALIAS, 1, &comparison),
            fact(invented_line, EXTRACT_ALIAS, 1, &comparison),
            fact(comparison_claim, MATH_ALIAS, 4, &comparison),
            excerpt_fact, template_fact,
        ], "unknowns": [format!("Confirm how callers handle the result.\n{invented}"),
            format!("password =\n{comparison}"), invented_line]}),
        )?;
        let mut writer = draft("Run the clamp scenario.", vec![]);
        let markdown = string(&writer, "markdown")?;
        let private_markdown_line = markdown.split('\n').count() + 3;
        writer["markdown"] = json!(format!(
            "{markdown}\n\n{comparison}\nAsk {private_word} to confirm."
        ));
        f.answer("draft", &writer)?;
        let mut review = FlowWorld::review("approved", vec![]);
        let summary = string(&review, "summary")?.to_owned();
        review["summary"] = json!(format!("{summary}\nAsk {private_word} to confirm."));
        f.answer("review", &review)?;
        let quoted_args = args_for(
            w,
            &f,
            &w.dir.join("quoted.md"),
            json!({"questions": [question], "context": [extract]}),
        )?;
        let before_quote = f.steps()?.len();
        observe(
            w,
            observations,
            "turnCountBeforeQuotedExtract",
            json!(before_quote),
        );
        let screened = start(w, exe, &quoted_args, &env)?;
        let after_quote = f.steps()?.len();
        observe(
            w,
            observations,
            "turnCountWhileExtractWaits",
            json!(after_quote),
        );
        w.assertion("a freshly supplied extract that matches the original task rule requires a screening choice before any model call".into(),
            screened.code == 2 && screened.json["status"] == "waiting"
                && screened.json["ownerDecisions"][0]["options"] == json!(["Continue without those lines", "Stop to rephrase"])
                && after_quote == before_quote)?;
        let screened_journal = string(&screened.json, "journal")?;
        let waiting_events = events_text(screened_journal)?;
        observe(
            w,
            observations,
            "eventsWhileExtractWaits",
            json!(json_lines(&waiting_events)?),
        );
        w.assertion(
            "the wait reports the affected extract line without exposing it".into(),
            contains(&screened.json["question"], "context-1.md:1 (credential)")
                && [&screened.stdout, &screened.stderr, &waiting_events]
                    .iter()
                    .all(|text| !text.contains(&comparison)),
        )?;

        // Recreate the older pin with the supplied comparison already visible in the extract.
        let screened_journal = Path::new(screened_journal);
        let mut material = read_json(&screened_journal.join("material.json"))?;
        observe(
            w,
            observations,
            "pinnedScreenedExtract",
            material["extracts"][EXTRACT_ALIAS].clone(),
        );
        w.assertion(
            "the fresh run pins the screened extract".into(),
            material["extracts"][EXTRACT_ALIAS] == withheld,
        )?;
        let attachment = format!("<attachment path=\"{EXTRACT_ALIAS}\">\n");
        material["context"] = json!(string(&material, "context")?.replacen(
            &format!("{attachment}{withheld}\n"),
            &format!("{attachment}{comparison}\n"),
            1
        ));
        material["extracts"][EXTRACT_ALIAS] = json!(comparison);
        material.as_object_mut().unwrap().remove("taskScreening");
        let mut pin = read_json(&screened_journal.join("run.json"))?;
        let quoted_id = format!("{}-pinned", string(&pin, "runId")?);
        if !zodchi_flow_engine::journal::is_run_id(&quoted_id) {
            return Err(io::Error::other("invalid pinned fixture run ID"));
        }
        let quoted_journal = runs.join(&quoted_id);
        fs::create_dir(&quoted_journal)?;
        fs::write(quoted_journal.join("events.jsonl"), "")?;
        let material_path = quoted_journal.join("material.json");
        fs::write(&material_path, serde_json::to_vec(&material)?)?;
        let stamp = video_media::stamp(&material_path)
            .map_err(|error| io::Error::other(error.to_string()))?;
        pin["runId"] = json!(quoted_id);
        pin["pair"] = mixed.json["models"].clone();
        pin["inputs"] =
            json!({"args": read_json(&quoted_args)?, "materialSha256": string(&stamp, "sha256")?});
        fs::write(quoted_journal.join("run.json"), serde_json::to_vec(&pin)?)?;

        let quoted = resume(w, exe, &quoted_id, &env)?;
        let steps = f.steps()?;
        let quoted_steps = &steps[steps.len().saturating_sub(4)..];
        observe(
            w,
            observations,
            "stepsAfterPinnedExtractResume",
            json!(quoted_steps),
        );
        w.assertion(
            "two Git facts and two quotes of the supplied comparison reach draft and review".into(),
            quoted.code == 0
                && quoted.json["facts"] == 4
                && quoted.json["repositoryFacts"] == 2
                && quoted.json["contextFacts"] == 2
                && quoted.json["rejectedFacts"] == 3
                && quoted_steps == ["plan", "facts 1", "draft", "review"],
        )?;
        let quoted_events = events_text(string(&quoted.json, "journal")?)?;
        let events = json_lines(&quoted_events)?;
        let research = done(&events, "facts 1")?;
        observe(w, observations, "pinnedExtractResearch", research.clone());
        let quoted_facts = array(research, "facts")?
            .iter()
            .map(|entry| json!([entry["file"], entry["quote"]]))
            .collect::<Vec<_>>();
        w.assertion(
            "both verified comparison quotes use the supplied extract line".into(),
            json!(quoted_facts)
                == json!([
                    [EXTRACT_ALIAS, comparison],
                    [EXTRACT_ALIAS, comparison],
                    [MATH_ALIAS, STUB.trim()],
                    [MATH_ALIAS, template_line],
                ]),
        )?;
        w.assertion("the journal records invented text and a quote of a withheld source line by position and reason".into(),
            research["rejectedFacts"] == json!([
                {"fact": 3, "reason": "credential"}, {"fact": 4, "reason": "credential"}, {"fact": 5, "reason": "source line withheld"},
            ]))?;
        w.assertion(
            "the unresolved points record only the unsafe lines".into(),
            research["rejectedLines"]
                == json!([
                    {"field": "unknowns[1]", "line": 2, "reason": "credential"},
                    {"field": "unknowns[2]", "line": 1, "reason": "credential"},
                    {"field": "unknowns[3]", "line": 1, "reason": "credential"},
                ]),
        )?;
        w.assertion(
            "the useful line in the same unresolved point survives".into(),
            contains(
                &research["unknowns"][0],
                "Confirm how callers handle the result.",
            ),
        )?;
        w.assertion(
            "a supplied line survives even beside an invented credential assignment".into(),
            research["unknowns"][1] == comparison,
        )?;
        let filtered = done(&events, "draft")?;
        observe(
            w,
            observations,
            "pinnedExtractDraftRejectedLines",
            filtered["rejectedLines"].clone(),
        );
        w.assertion("an invented private line in the draft is recorded without discarding the Markdown".into(),
            filtered["rejectedLines"] == json!([{"field": "markdown", "line": private_markdown_line, "reason": "private-word"}]))?;
        w.assertion(
            "the review retains its verdict and its useful summary line".into(),
            string(&quoted.json["review"], "summary")?.trim() == summary
                && quoted.json["review"]["rejectedLines"]
                    == json!([{"field": "summary", "line": 2, "reason": "private-word"}]),
        )?;
        let approved = fs::read_to_string(string(&quoted.json, "path")?)?;
        observe(
            w,
            observations,
            "pinnedExtractPublishedBrief",
            json!(approved),
        );
        let hidden = [invented.as_str(), invented_line, private_word];
        let no_leak = [&quoted.stdout, &quoted.stderr, &quoted_events, &approved]
            .iter()
            .all(|text| hidden.iter().all(|&value| !text.contains(value)));
        observe(w, observations, "pinnedExtractEvents", json!(events));
        w.assertion("the approved brief preserves supplied text and the rejected values stay out of output and events".into(),
            approved.contains(&comparison) && no_leak)
    })
}

pub fn flow_design_brief_stopped_reply(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-stopped-reply";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let args = args_for(w, &f, &w.dir.join("stopped-brief.md"), json!({}))?;
        f.answer("facts 1", &facts(STUB.trim()))?;
        f.answer("draft", &draft("Check the selected clamp limit.", vec![json!({
            "question": "Which limit should lead?", "options": ["Use Lower", "Use Upper"], "default": "Use Upper",
        })]))?;
        let first = start(w, exe, &args, &[])?;
        w.assertion(
            "the first draft waits for the owner".into(),
            first.json["status"] == "waiting",
        )?;
        let run = string(&first.json, "runId")?;
        let file = w.dir.join("reply.txt");
        let file_arg = file.to_string_lossy();
        let reply = ["reply", run, "--file", file_arg.as_ref()];
        fs::write(&file, "Use Upper")?;
        let initial_reply = flow(w, exe, &reply, &[])?;
        w.assertion(
            "the owner answers the original choice".into(),
            initial_reply.code == 0,
        )?;
        let mut incomplete = draft("Check the clamp.", vec![]);
        incomplete["markdown"] = json!("# An incomplete draft");
        f.answer("draft", &incomplete)?;
        let failed = resume(w, exe, run, &[])?;
        w.assertion(
            "the revised draft is stopped".into(),
            failed.json["stoppedAt"] == "invalid answer at draft",
        )?;
        let correction = "Correction from the owner. Use Lower.";
        fs::write(&file, correction)?;
        let recorded = flow(w, exe, &reply, &[])?;
        w.assertion(
            "the stopped run accepts the owner clarification".into(),
            recorded.code == 0 && recorded.json["step"] == "draft",
        )?;
        let status = flow(w, exe, &["status", run], &[])?;
        w.assertion(
            "recording the reply preserves the stopped step".into(),
            status.json["status"] == "stopped" && status.json["step"] == "draft",
        )?;

        f.answer("draft", &draft("Verify the lower limit.", vec![]))?;
        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        let ordinary = resume(w, exe, run, &[])?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterStoppedResume", json!(steps));
        w.assertion(
            "a normal resume uses the saved answer without spending a fresh turn".into(),
            ordinary.json["stoppedAt"] == "invalid answer at draft"
                && steps == ["facts 1", "draft", "draft"],
        )?;
        let approved = flow(
            w,
            exe,
            &["design-brief", "--resume", run, "--rerun", "draft"],
            &[],
        )?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterDraftRetry", json!(steps));
        w.assertion(
            "explicitly retrying the step preserves the facts and uses the original run".into(),
            approved.code == 0
                && approved.json["runId"] == run
                && approved.json["facts"] == 1
                && steps == ["facts 1", "draft", "draft", "draft", "review"],
        )?;
        let prompts = prompts(&f)?;
        let prompt = prompts
            .get(3)
            .ok_or_else(|| io::Error::other("missing retry prompt"))?;
        observe(w, observations, "draftRetryPrompt", json!(prompt));
        w.assertion("the correction is delivered after the original owner answer".into(),
            matches!((prompt.find("Use Upper"), prompt.find(correction)), (Some(initial), Some(revised)) if revised > initial))
    })
}
