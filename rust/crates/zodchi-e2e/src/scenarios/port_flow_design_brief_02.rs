use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use zodchi_flow_engine::video_media::stamp;

const MATH: &str = "src/math.mjs";
const MATH_ALIAS: &str = "repo1/src/math.mjs";
const QUESTION: &str = "What does clamp do today?";
const PRIVATE_STEPS: [&str; 4] = ["facts 1", "facts 2", "draft", "review"];
const RECOVERED_PLAN: [&str; 3] = ["plan", "replan", "facts 1"];

pub fn flow_design_brief_private_jobs(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-private-jobs";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        fs::write(f.repo.join(".gitignore"), "")?;
        fixture_commit(
            &f.repo,
            &["-qm", "remove the fixture ignore rule", "--", ".gitignore"],
        )?;
        let output = w.dir.join("reviewed.md");
        let goal = format!(
            "{}\nRead {}/src/math.mjs.",
            "Проверить поведение функции в двух случаях. ".repeat(120),
            f.repo.display(),
        );
        let args = args_for(
            w,
            &f,
            &output,
            json!({
                "goal": goal,
                "questions": [
                    {"question": "What does clamp return?", "files": [MATH]},
                    {"question": "Which parameters are used?", "files": [MATH]},
                ],
                "models": {"researcher": {"candidates": [{"provider": "codex", "model": "fake-researcher", "effort": "high"}]}},
            }),
        )?;
        f.answer("facts 1", &facts(STUB.trim()))?;
        f.answer("facts 2", &facts(STUB.trim()))?;
        f.answer("draft", &draft("Run the clamp scenario.", json!([])))?;
        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        let (code, _) = start(w, exe, &args, &[], Some("submit facts 2"))?;
        check(
            w,
            "the first fact was accepted before the second job was submitted",
            code == 75,
        )?;

        let runs = w.zhome.join("flows");
        let id = first_run(w, observations, &runs)?;
        fs::write(w.zhome.join("models.json"), r#"{"version":1,"roles":{}}"#)?;
        let (code, result) = resume(w, exe, &id, &[], None)?;
        equal(
            w,
            "the second session uses the recorded research model and both validated steps",
            json!([
                code,
                result["runId"],
                result["facts"],
                result["models"]["researcher"]["model"]
            ]),
            json!([0, id, 2, "fake-researcher"]),
        )?;
        let steps = observed_steps(w, observations, &f, "stepsAfterResume")?;
        check(
            w,
            "the resumed run submits no duplicate model turns",
            steps == PRIVATE_STEPS,
        )?;
        let journal = Path::new(required_text(&result, "journal")?);
        let pin = read_json(&journal.join("run.json"))?;
        let request = read_json(
            &journal
                .join("requests")
                .join(format!("flow-{id}-facts-1.json")),
        )?;
        let prompt = required_text(&request, "prompt")?;
        observe(w, observations, "researchArgsPin", pin["inputs"].clone());
        observe(w, observations, "firstResearchPrompt", json!(prompt));
        check(
            w,
            "a path rewrite alone reaches research without a wait or a raw copy of the goal",
            pin["inputs"]["argsSha256"]
                .as_str()
                .is_some_and(|digest| !digest.is_empty())
                && pin["inputs"]["args"].is_null()
                && prompt.contains("Read <repo>/src/math.mjs.")
                && !prompt.contains(f.repo.to_string_lossy().as_ref()),
        )?;
        let jobs_exist = w.zhome.join("local-jobs").try_exists()?;
        let output_exists = output.try_exists()?;
        observe(
            w,
            observations,
            "privateJobsAndBrief",
            json!([jobs_exist, output_exists]),
        );
        check(
            w,
            "the private jobs and brief are stored as requested",
            jobs_exist && output_exists,
        )?;
        let status = git(&f.repo, &["status", "--porcelain", "--untracked-files=all"])?;
        observe(w, observations, "sourceCheckoutStatus", json!(status));
        check(
            w,
            "the source checkout gets no workflow scratch files",
            status.is_empty(),
        )?;

        let too_large = args_for(
            w,
            &f,
            &w.dir.join("oversized.md"),
            json!({"goal": "Я".repeat(140_000)}),
        )?;
        let (code, refusal) = start(w, exe, &too_large, &[], None)?;
        check(
            w,
            "the input gate reports the measured UTF-8 size and limit",
            code == 2 && contains(&refusal["refused"], "UTF-8 bytes (limit 262144)"),
        )?;
        unchanged_runs(
            w,
            observations,
            &f,
            &runs,
            &id,
            "afterOversizedGoal",
            "an oversized goal never starts a run or a model turn",
        )?;

        let generated = "src/generated.json";
        fs::write(f.repo.join(generated), vec![b'a'; 174_763])?;
        git(&f.repo, &["add", "--", generated])?;
        fixture_commit(&f.repo, &["-qm", "add an oversized tracked source"])?;
        let large_source = args_for(
            w,
            &f,
            &w.dir.join("large-source.md"),
            json!({
                "questions": [{"question": "Inspect the generated source.", "files": [generated]}],
            }),
        )?;
        let (code, rejected) = start(w, exe, &large_source, &[], None)?;
        let reason = rejected["refused"].as_str().unwrap_or_default();
        check(
            w,
            "an oversized Git source is named with its size and limit",
            code == 2
                && reason.lines().any(|line| {
                    line.split_once("repo1/src/generated.json")
                        .and_then(|(_, tail)| tail.split_once("174763"))
                        .is_some_and(|(_, tail)| tail.contains("174762"))
                }),
        )?;
        unchanged_runs(
            w,
            observations,
            &f,
            &runs,
            &id,
            "afterOversizedSource",
            "a large source hint fails before any model turn",
        )
    })
}

pub fn flow_design_brief_decision(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-decision";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let output = f.repo.join(".agent-tmp").join("reviewed.md");
        let args = args_for(w, &f, &output, json!({}))?;
        let denylist = w.dir.join("fixture-private-words.txt");
        fs::write(&denylist, "Fixture Person\n")?;
        let env = [("ZODCHI_DENYLIST", path_text(&denylist)?)];
        f.answer("facts 1", &facts(STUB.trim()))?;
        f.answer("draft", &draft("Run the clamp scenario.", json!([
            {"question": "Which limit should lead?", "options": ["Lower", "Upper"], "default": "Upper"},
            {"question": "How should the old result be handled?", "options": ["Keep it", "Replace it"], "default": "Keep it and ask Fixture Person to confirm."},
            {"question": "Who should review the draft?", "options": ["A maintainer", "Fixture Person"], "default": "Fixture Person"},
            {"question": "What should Fixture Person review?", "options": ["The scope", "The checks"], "default": "The checks"},
        ])))?;
        let (code, initial) = start(w, exe, &args, &env, None)?;
        let id = required_text(&initial, "runId")?;
        let journal = w.zhome.join("flows").join(id);
        let workflow_exists = journal.join("workflow.js").try_exists()?;
        observe(
            w,
            observations,
            "journalWorkflowExists",
            json!(workflow_exists),
        );
        check(
            w,
            "the native brief journal contains data only",
            !workflow_exists,
        )?;
        let steps = observed_steps(w, observations, &f, "stepsBeforeOwnerReply")?;
        let published = observed_exists(w, observations, "briefBeforeOwnerReply", &output)?;
        equal(
            w,
            "the run waits for the owner before publishing",
            json!([
                code,
                initial["status"],
                initial["ownerDecisions"][0]["question"],
                steps,
                published
            ]),
            json!([
                2,
                "waiting",
                "Which limit should lead?",
                ["facts 1", "draft"],
                false
            ]),
        )?;
        let (_, status) = flow(w, exe, &["status", id], &env, None)?;
        equal(
            w,
            "the second client can read the choices",
            json!([
                status["version"],
                status["status"],
                status["ownerDecisions"][0]["default"]
            ]),
            json!(["2", "waiting", "Upper"]),
        )?;
        let pending = &status["ownerDecisions"][1];
        equal(
            w,
            "an unmatched recommendation is removed and the actual choice stays with the owner",
            json!([pending["question"], pending["options"], pending["default"]]),
            json!([
                "How should the old result be handled?",
                ["Keep it", "Replace it"],
                null
            ]),
        )?;
        let screened = initial["ownerDecisions"]
            .as_array()
            .into_iter()
            .flatten()
            .skip(2)
            .map(|item| {
                json!([
                    item["question"],
                    item["options"],
                    item["screened"],
                    item["withheldOptions"]
                ])
            })
            .collect::<Vec<_>>();
        equal(
            w,
            "decisions retain placeholders for fully screened fields without the withheld text",
            json!(screened),
            json!([
                ["Who should review the draft?", ["A maintainer"], true, 1],
                [
                    "Question 4 withheld by screening.",
                    ["The scope", "The checks"],
                    true,
                    0
                ],
            ]),
        )?;
        check(
            w,
            "the result asks the owner to rephrase screened decisions without exposing the private word",
            contains(&initial["next"], "Rephrase") && !initial.to_string().contains("Fixture Person"),
        )?;

        let input = w.dir.join("choice.txt");
        fs::write(&input, "Use the upper limit. Keep the old result.")?;
        let (code, _) = flow(
            w,
            exe,
            &["reply", id, "--file", path_text(&input)?],
            &env,
            None,
        )?;
        check(w, "the answer is recorded on the original run", code == 0)?;
        let revised = draft("Run the clamp scenario for the upper limit.", json!([]));
        f.answer("draft", &revised)?;
        let first_review = FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]);
        f.answer("review", &first_review)?;
        let fixed = draft(
            "Run node test/math.test.mjs and check the upper and lower limits.",
            json!([]),
        );
        f.answer("fix", &fixed)?;
        let mut nit = FlowWorld::finding("F2");
        nit["severity"] = json!("nit");
        nit["problem"] = json!("The module layout could be described in more detail.");
        let mut final_review = FlowWorld::review("approved", vec![nit.clone()]);
        final_review["summary"] = json!("Fixture Person first note.\nFixture Person second note.");
        f.answer("review fix", &final_review)?;
        let (code, review_choice) = resume(w, exe, id, &env, None)?;
        let published = observed_exists(w, observations, "briefBeforeAcceptance", &output)?;
        equal(
            w,
            "the owner can accept, revise, or stop before publication",
            json!([
                code,
                review_choice["status"],
                review_choice["ownerDecisions"][0]["options"],
                published
            ]),
            json!([
                2,
                "waiting",
                [
                    "Accept with clarifications",
                    "Revise with the owner's answer",
                    "Stop"
                ],
                false
            ]),
        )?;
        equal(
            w,
            "the owner sees the remaining clarification",
            review_choice["review"]["findings"].clone(),
            json!([nit]),
        )?;
        let notice =
            "Review screening removed text from 1 field(s): review fix: summary (private-word).";
        check(
            w,
            "the review question counts screened fields and hides both private lines",
            contains(&review_choice["question"], notice)
                && review_choice["review"]["summary"] == "[removed by screening: private-word]"
                && !review_choice.to_string().contains("Fixture Person"),
        )?;
        fs::write(&input, "Accept with clarifications")?;
        let (code, _) = flow(
            w,
            exe,
            &["reply", id, "--file", path_text(&input)?],
            &env,
            None,
        )?;
        check(
            w,
            "the normal reply command records acceptance with clarifications",
            code == 0,
        )?;
        let (code, _) = resume(w, exe, id, &env, Some("publish design brief"))?;
        check(
            w,
            "the runner cut after the brief was published",
            code == 75,
        )?;
        let (code, result) = resume(w, exe, id, &env, None)?;
        let delivered = fs::read(&output)?;
        let digest =
            stamp(&output).map_err(|error| io::Error::other(error.to_string()))?["sha256"].clone();
        observe(
            w,
            observations,
            "publishedBrief",
            json!({"bytes": delivered, "sha256": digest}),
        );
        equal(
            w,
            "the published file matches the journal digest",
            json!([
                code,
                result["approved"],
                result["facts"],
                result["reviewedSha256"]
            ]),
            json!([0, true, 1, digest]),
        )?;
        check(
            w,
            "the result reports the same screened field without private text",
            result["reviewScreening"] == notice && !result.to_string().contains("Fixture Person"),
        )?;
        let steps = observed_steps(w, observations, &f, "stepsAfterPublication")?;
        check(
            w,
            "no fact, review or publication was paid for twice",
            steps == ["facts 1", "draft", "draft", "review", "fix", "review fix"],
        )?;
        let turns = observed_prompts(w, observations, &f, "publicationPrompts")?;
        for (step, prompt) in &turns {
            if step == "draft" || step == "fix" {
                check(w, "the drafting and revision requests spell out the exact headings and decision defaults",
                    prompt.contains("`## Review boundary`") && prompt.contains("`## Checks`") && prompt.contains("verbatim"))?;
            }
        }
        let review_prompt = turn_prompt(&turns, "review")?;
        let fix_prompt = turn_prompt(&turns, "fix")?;
        let review_fix_prompt = turn_prompt(&turns, "review fix")?;
        check(
            w,
            "first review sees the Markdown starting with the title",
            attachment(review_prompt, "brief.md") == revised["markdown"].as_str(),
        )?;
        check(
            w,
            "revision receives just the draft Markdown",
            attachment(fix_prompt, "draft.md") == revised["markdown"].as_str(),
        )?;
        check(
            w,
            "final review sees the revised Markdown starting with the title",
            attachment(review_fix_prompt, "brief.md") == fixed["markdown"].as_str(),
        )?;
        let review_json = attachment(review_fix_prompt, "review.json").ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing review.json attachment")
        })?;
        equal(
            w,
            "the follow-up review sees the prior findings",
            serde_json::from_str(review_json)?,
            first_review,
        )?;
        let stop_rule =
            "A new finding is important only if it falls inside the brief's Review boundary.";
        check(
            w,
            "only the follow-up review limits new important findings to the review boundary",
            review_fix_prompt.contains(stop_rule) && !review_prompt.contains(stop_rule),
        )?;
        let expected = format!(
            "<!-- design-brief: clamp -->\n{}\n",
            required_text(&fixed, "markdown")?
        );
        check(
            w,
            "publication adds exactly one ownership marker to the reviewed Markdown",
            delivered == expected.as_bytes(),
        )?;

        let stopped_output = f.repo.join(".agent-tmp").join("stopped-review.md");
        let stopped_args = args_for(w, &f, &stopped_output, json!({"label": "clamp-stop"}))?;
        let (code, stop_choice) = start(w, exe, &stopped_args, &env, None)?;
        equal(
            w,
            "the same review defaults to Stop on a separate run",
            json!([
                code,
                stop_choice["status"],
                stop_choice["review"]["verdict"],
                stop_choice["ownerDecisions"][0]["default"]
            ]),
            json!([2, "waiting", "approved", "Stop"]),
        )?;
        let stopped_id = required_text(&stop_choice, "runId")?;
        fs::write(&input, "Stop")?;
        let (code, _) = flow(
            w,
            exe,
            &["reply", stopped_id, "--file", path_text(&input)?],
            &env,
            None,
        )?;
        check(w, "the normal reply command records Stop", code == 0)?;
        let (code, stopped) = resume(w, exe, stopped_id, &env, None)?;
        let published = observed_exists(w, observations, "briefAfterStop", &stopped_output)?;
        equal(
            w,
            "Stop ends the run without publishing even when the reviewer approved",
            json!([
                code,
                stopped["approved"],
                stopped["verdict"],
                stopped["stoppedAt"],
                published
            ]),
            json!([
                2,
                false,
                "changes_requested",
                "owner stopped at review clarifications",
                false
            ]),
        )
    })
}

pub fn flow_design_brief_unsafe_evidence(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-unsafe-evidence";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let output_dir = f.repo.join(".agent-tmp");
        let output = output_dir.join("brief.md");
        fs::create_dir_all(&output_dir)?;
        fs::write(&output, "User's existing notes.\n")?;
        let args = args_for(w, &f, &output, json!({"questions": [QUESTION]}))?;
        let (code, _) = start(w, exe, &args, &[], None)?;
        let steps = observed_steps(w, observations, &f, "stepsAfterForeignRefusal")?;
        check(
            w,
            "a foreign brief is refused before any model turn",
            code == 2 && steps.is_empty(),
        )?;
        fs::rename(&output, output_dir.join("existing.md"))?;
        fs::write(f.repo.join("src/worktree-only.mjs"), STUB)?;
        f.answer("plan", &json!({"questions": [{"question": QUESTION, "files": ["repo1/src/worktree-only.mjs"]}]}))?;
        f.answer(
            "replan",
            &json!({"questions": [{"question": QUESTION, "files": [MATH_ALIAS]}]}),
        )?;
        f.answer("facts 1", &facts("This quote does not occur in the file."))?;
        f.answer(
            "draft",
            &draft(
                "Review the evidence before defining the clamp scenario.",
                json!([]),
            ),
        )?;
        f.answer("review", &FlowWorld::review("blocked", vec![]))?;
        let (code, _) = start(w, exe, &args, &[], Some("submit replan"))?;
        check(
            w,
            "a file absent from the pinned commit triggers the second planning call",
            code == 75,
        )?;
        let runs = w.zhome.join("flows");
        let id = first_run(w, observations, &runs)?;
        let (code, waiting) = resume(w, exe, &id, &[], None)?;
        let steps = observed_steps(w, observations, &f, "stepsAtEvidenceWait")?;
        equal(w, "the recovered plan starts research once and a rejected quote cannot authorize drafting",
            json!([code, waiting["status"], waiting["repositoryFacts"], waiting["contextFacts"], steps]),
            json!([2, "waiting", 0, 0, RECOVERED_PLAN]))?;
        let choice = w.dir.join("evidence-choice.txt");
        let choice_arg = path_text(&choice)?;
        fs::write(&choice, "I read the question.")?;
        let (code, _) = flow(
            w,
            exe,
            &["reply", &id, "--file", choice_arg, "--answered", "all"],
            &[],
            None,
        )?;
        check(
            w,
            "the usual reply command records the acknowledgement",
            code == 0,
        )?;
        let (_, waiting) = resume(w, exe, &id, &[], None)?;
        let steps = observed_steps(w, observations, &f, "stepsAfterAcknowledgement")?;
        equal(
            w,
            "marking the question answered without choosing to proceed cannot start a draft",
            json!([waiting["status"], steps]),
            json!(["waiting", RECOVERED_PLAN]),
        )?;
        fs::write(&choice, "Continue anyway")?;
        let (code, _) = flow(w, exe, &["reply", &id, "--file", choice_arg], &[], None)?;
        check(
            w,
            "the owner explicitly chooses to draft with an evidence gap",
            code == 0,
        )?;
        let (code, result) = resume(w, exe, &id, &[], None)?;
        let steps = observed_steps(w, observations, &f, "stepsAfterBlockedReview")?;
        let published = observed_exists(w, observations, "briefAfterBlockedReview", &output)?;
        equal(w, "planning supplies the source, the bad quote yields no fact, and a blocked review stops before a fix or publication",
            json!([code, result["status"], result["facts"], result["rejectedFacts"], result["review"]["verdict"], steps, published]),
            json!([2, "waiting", 0, 1, "blocked", ["plan", "replan", "facts 1", "draft", "review"], false]))?;
        check(
            w,
            "the blocked review asks the owner how to proceed",
            contains(
                &result["question"],
                "The reviewer could not judge the brief.",
            ) && result["ownerDecisions"][0]["options"]
                == json!([
                    "Accept with clarifications",
                    "Revise with the owner's answer",
                    "Stop"
                ]),
        )?;
        let (_, status) = flow(w, exe, &["status", &id], &[], None)?;
        check(
            w,
            "the blocked review exposes the structured owner answer form",
            ["accept", "revise", "answer:", "stop"]
                .iter()
                .all(|part| contains(&status["answerForm"]["template"], part)),
        )?;
        let turns = observed_prompts(w, observations, &f, "blockedReviewPrompts")?;
        check(
            w,
            "the second planning call names the ungrounded question",
            turn_prompt(&turns, "replan")?.contains(QUESTION),
        )?;
        for step in ["plan", "replan"] {
            let prompt = turn_prompt(&turns, step)?;
            check(w, &format!("{step} explains when to cite an extract's repository file and when to mark a question notCode"),
                prompt.contains("When a code question needs an owner extract, cite the original file alias.")
                    && prompt.contains("Set notCode to true only for questions unrelated to code."))?;
        }
        let prompt = turn_prompt(&turns, "draft")?;
        check(
            w,
            "the writer sees the evidence gap without the claim associated with the invalid quote",
            !prompt.contains("This quote does not occur")
                && prompt.contains("No cited facts could be verified"),
        )
    })
}

fn args_for(w: &World, f: &FlowWorld, output: &Path, extra: Value) -> io::Result<PathBuf> {
    let args = w.dir.join("brief-input.json");
    let mut value = json!({
        "label": "clamp",
        "goal": "Keep the clamp output within the requested range.",
        "repos": [f.repo],
        "out": output,
        "publicRepo": true,
        "questions": [{"question": QUESTION, "files": [MATH]}],
        "models": {"architect": {"candidates": [{"provider": "codex", "model": "fake-architect", "effort": "high"}]}},
    });
    value
        .as_object_mut()
        .expect("brief arguments are an object")
        .extend(
            extra
                .as_object()
                .expect("brief argument overrides are an object")
                .clone(),
        );
    fs::write(&args, serde_json::to_vec(&value)?)?;
    Ok(args)
}

fn facts(quote: &str) -> Value {
    json!({
        "facts": [{"claim": "The clamp implementation currently returns the original value.", "file": MATH_ALIAS, "line": 1, "quote": quote}],
        "unknowns": [],
    })
}

fn draft(criterion: &str, owner_decisions: Value) -> Value {
    let markdown = [
        "# Bounded clamp",
        "",
        "## Goal",
        "Respect the specified limits.",
        "",
        "## Review boundary",
        "Important: clamp must return the limit when the input exceeds it.",
        "Out of scope: a new module layout.",
        "",
        "## Checks",
        criterion,
    ]
    .join("\n");
    json!({"markdown": markdown, "ownerDecisions": owner_decisions, "unverified": []})
}

fn flow(
    w: &mut World,
    exe: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    cut: Option<&str>,
) -> io::Result<(i32, Value)> {
    let argv = std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut overrides = env.to_vec();
    if let Some(step) = cut {
        overrides.push(("ZODCHI_FLOW_CUT", step));
    }
    let cwd = w.dir.clone();
    let (code, stdout, _) = w.command_with_env(exe, &argv, &cwd, &overrides)?;
    // A cut or other refusal can leave stdout without a JSON response.
    Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
}

fn start(
    w: &mut World,
    exe: &Path,
    args: &Path,
    env: &[(&str, &str)],
    cut: Option<&str>,
) -> io::Result<(i32, Value)> {
    flow(
        w,
        exe,
        &["design-brief", "--args", path_text(args)?],
        env,
        cut,
    )
}

fn resume(
    w: &mut World,
    exe: &Path,
    id: &str,
    env: &[(&str, &str)],
    cut: Option<&str>,
) -> io::Result<(i32, Value)> {
    flow(w, exe, &["design-brief", "--resume", id], env, cut)
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("non-UTF-8 fixture path: {}", path.display()),
        )
    })
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn required_text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("missing {key} text")))
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|value| value.contains(text))
}

fn check(w: &mut World, message: &str, passed: bool) -> io::Result<()> {
    w.assertion(message.into(), passed)
}

fn equal(w: &mut World, message: &str, actual: Value, expected: Value) -> io::Result<()> {
    // The original assertions also compare the order of fields in JSON objects.
    check(
        w,
        message,
        serde_json::to_vec(&actual)? == serde_json::to_vec(&expected)?,
    )
}

fn run_entries(runs: &Path) -> io::Result<Vec<String>> {
    let mut entries = fs::read_dir(runs)?
        .map(|entry| {
            entry?
                .file_name()
                .into_string()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 run entry"))
        })
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

fn first_run(w: &World, observations: &mut Observations, runs: &Path) -> io::Result<String> {
    let entries = run_entries(runs)?;
    observe(w, observations, "runsAfterCut", json!(entries));
    entries
        .into_iter()
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no design-brief run after cut"))
}

fn unchanged_runs(
    w: &mut World,
    observations: &mut Observations,
    f: &FlowWorld,
    runs: &Path,
    id: &str,
    name: &str,
    message: &str,
) -> io::Result<()> {
    let state = json!([run_entries(runs)?, f.steps()?]);
    observe(w, observations, name, state.clone());
    equal(w, message, state, json!([[id], PRIVATE_STEPS]))
}

fn observed_steps(
    w: &World,
    observations: &mut Observations,
    f: &FlowWorld,
    name: &str,
) -> io::Result<Vec<String>> {
    let steps = f.steps()?;
    observe(w, observations, name, json!(steps));
    Ok(steps)
}

fn observed_exists(
    w: &World,
    observations: &mut Observations,
    name: &str,
    path: &Path,
) -> io::Result<bool> {
    let exists = path.try_exists()?;
    observe(w, observations, name, json!(exists));
    Ok(exists)
}

fn observed_prompts(
    w: &World,
    observations: &mut Observations,
    f: &FlowWorld,
    name: &str,
) -> io::Result<Vec<(String, String)>> {
    let turns = FlowWorld::journal(&f.codex.join("fake-turns.jsonl"))?;
    let prompts = turns
        .iter()
        .map(|turn| {
            Ok((
                required_text(turn, "step")?.to_owned(),
                required_text(turn, "prompt")?.to_owned(),
            ))
        })
        .collect::<io::Result<Vec<_>>>()?;
    observe(w, observations, name, json!(prompts));
    Ok(prompts)
}

fn turn_prompt<'a>(turns: &'a [(String, String)], step: &str) -> io::Result<&'a str> {
    turns
        .iter()
        .find(|(name, _)| name == step)
        .map(|(_, prompt)| prompt.as_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("missing prompt for {step}"),
            )
        })
}

fn attachment<'a>(prompt: &'a str, name: &str) -> Option<&'a str> {
    let opening = format!("<attachment path=\"{name}\">\n");
    prompt
        .split(opening.as_str())
        .nth(1)?
        .split("\n</attachment>")
        .next()
}

#[path = "flow_design_brief_level.rs"]
mod level;
pub use level::flow_design_brief_level;
