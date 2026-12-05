use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{FlowWorld, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const QUESTION: &str = "What does clamp do today?";
const MATH_ALIAS: &str = "repo1/src/math.mjs";
const STEPS: [&str; 4] = ["plan", "facts 1", "draft", "review"];
const CONTINUE: &str = "Continue without those lines";
const STOP: &str = "Stop to rephrase";
const ALLOW: &str = "Allow these words for this run";

struct Response {
    code: i32,
    json: Value,
    stdout: String,
    stderr: String,
}

impl Response {
    fn id(&self) -> io::Result<&str> {
        required_text(&self.json, "runId")
    }

    fn journal(&self) -> io::Result<&Path> {
        required_text(&self.json, "journal").map(Path::new)
    }
}

struct BriefFixture<'a> {
    w: &'a mut World,
    exe: &'a Path,
    observations: &'a mut Observations,
    flow: FlowWorld,
    env: Vec<(&'static str, PathBuf)>,
}

impl<'a> BriefFixture<'a> {
    fn new(
        w: &'a mut World,
        exe: &'a Path,
        observations: &'a mut Observations,
    ) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        Ok(Self {
            w,
            exe,
            observations,
            flow,
            env: Vec::new(),
        })
    }

    fn observe(&mut self, name: &str, value: Value) {
        observe(self.w, self.observations, name, value);
    }

    fn check(&mut self, message: &str, passed: bool) -> io::Result<()> {
        self.w.assertion(message.into(), passed)
    }

    fn expect(
        &mut self,
        name: &str,
        actual: Value,
        expected: Value,
        message: &str,
    ) -> io::Result<()> {
        let passed = actual == expected;
        self.observe(name, actual);
        self.check(message, passed)
    }

    fn args(&self, output: &Path, extra: Value) -> io::Result<PathBuf> {
        let mut args = json!({
            "label": "clamp", "goal": "Keep the clamp output within the requested range.",
            "repos": [self.flow.repo], "out": output, "publicRepo": true,
            "questions": [{"question": QUESTION, "files": ["src/math.mjs"]}],
            "models": {"architect": {"candidates": [{"provider": "codex", "model": "fake-architect", "effort": "high"}]}},
        });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let path = self.w.dir.join("brief-input.json");
        write_json(&path, &args)?;
        Ok(path)
    }

    fn command(&mut self, args: &[&str], cut: Option<&str>) -> io::Result<Response> {
        let cwd = self.w.dir.clone();
        for pair in args.windows(2) {
            if matches!(pair[0], "--args" | "--file") {
                let path = cwd.join(pair[1]);
                let name = if pair[0] == "--args" {
                    "briefInput"
                } else {
                    "replyInput"
                };
                self.observe(name, json!({"path": path, "bytes": fs::read(&path)?}));
            }
        }
        let argv = std::iter::once("flow")
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let paths = self
            .env
            .iter()
            .map(|(key, value)| (*key, value.to_string_lossy()))
            .collect::<Vec<_>>();
        let mut env = paths
            .iter()
            .map(|(key, value)| (*key, value.as_ref()))
            .collect::<Vec<_>>();
        env.extend(cut.map(|step| ("ZODCHI_FLOW_CUT", step)));
        let (code, stdout, stderr) = self.w.command_with_env(self.exe, &argv, &cwd, &env)?;
        Ok(Response {
            code,
            json: serde_json::from_str(&stdout).unwrap_or(Value::Null),
            stdout,
            stderr,
        })
    }

    fn start(&mut self, args: &Path, cut: Option<&str>) -> io::Result<Response> {
        self.command(&["design-brief", "--args", &args.to_string_lossy()], cut)
    }

    fn resume(&mut self, id: &str, args: Option<&Path>, cut: Option<&str>) -> io::Result<Response> {
        if let Some(args) = args {
            self.command(
                &[
                    "design-brief",
                    "--resume",
                    id,
                    "--args",
                    &args.to_string_lossy(),
                ],
                cut,
            )
        } else {
            self.command(&["design-brief", "--resume", id], cut)
        }
    }

    fn reply(&mut self, id: &str, file: &Path) -> io::Result<Response> {
        self.command(&["reply", id, "--file", &file.to_string_lossy()], None)
    }

    fn commit_source(&mut self, relative: &str, contents: &str, message: &str) -> io::Result<()> {
        let repo = &self.flow.repo;
        let cwd = std::env::current_dir()?;
        fs::write(repo.join(relative), contents)?;
        for (args, env) in [
            (["add", "--", relative], &[][..]),
            (
                ["commit", "-qm", message],
                &[
                    ("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z"),
                    ("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z"),
                ][..],
            ),
        ] {
            let mut argv = vec!["-C".into(), repo.to_string_lossy().into_owned()];
            argv.extend(args.map(str::to_owned));
            let (code, _, stderr) = self
                .w
                .command_with_env(Path::new("git"), &argv, &cwd, env)?;
            if code != 0 {
                return Err(io::Error::other(format!(
                    "git {} failed ({code}): {stderr}",
                    args[0]
                )));
            }
        }
        Ok(())
    }

    fn set_denylist(&mut self, contents: &str) -> io::Result<()> {
        let file = self.w.dir.join("private-words.txt");
        fs::write(&file, contents)?;
        self.env.push(("ZODCHI_DENYLIST", file));
        Ok(())
    }

    fn plan(&self, question: &str, files: &[&str]) -> io::Result<()> {
        self.flow.answer(
            "plan",
            &json!({"questions": [{"question": question, "files": files}]}),
        )
    }

    fn approve_reviews(&self) -> io::Result<()> {
        self.flow
            .answer("review", &FlowWorld::review("approved", Vec::new()))
    }
}

fn required_text<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("missing text field {key}")))
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|value| value.contains(text))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn facts(claim: &str, file: &str, quote: &str) -> Value {
    json!({"facts": [{"claim": claim, "file": file, "line": 1, "quote": quote}], "unknowns": []})
}

fn clamp_facts() -> Value {
    facts(
        "The clamp implementation currently returns the original value.",
        MATH_ALIAS,
        STUB.trim(),
    )
}

fn draft(criterion: &str) -> Value {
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
    json!({"markdown": markdown, "ownerDecisions": [], "unverified": []})
}

fn request_prompt(run: &Response, step: &str) -> io::Result<String> {
    let path = run
        .journal()?
        .join("requests")
        .join(format!("flow-{}-{step}.json", run.id()?));
    Ok(required_text(&read_json(&path)?, "prompt")?.to_owned())
}

struct ScreeningRun {
    waiting: Response,
    output: PathBuf,
    prior: usize,
    args: PathBuf,
}

impl BriefFixture<'_> {
    fn begin_screening(
        &mut self,
        name: &str,
        public_repo: bool,
        goal: &str,
        questions: &[&str],
        context: &[&Path],
        denied: &str,
    ) -> io::Result<ScreeningRun> {
        let output = self.w.dir.join(format!("{name}.md"));
        let prior = self.flow.steps()?.len();
        let args = self.args(&output, json!({"publicRepo": public_repo, "goal": goal, "questions": questions, "context": context}))?;
        let waiting = self.start(&args, None)?;
        let mut options = vec![CONTINUE, STOP];
        if public_repo {
            options.push(ALLOW);
        }
        self.expect(
            &format!("{name}Waiting"),
            json!([
                waiting.code,
                waiting.json["status"],
                waiting.json["ownerDecisions"][0]["options"],
                self.flow.steps()?.len(),
                output.exists()
            ]),
            json!([2, "waiting", options, prior, false]),
            "the workflow waits for a screening choice before using a model",
        )?;
        let question = &waiting.json["question"];
        self.observe(&format!("{name}Question"), question.clone());
        self.check(
            "the question identifies the affected goal line and reason",
            contains(question, "goal:2 (private-word)"),
        )?;
        self.check("the question reports the mixed goal line as a private word and keeps the marker-only line",
            contains(question, "goal:5 (private-word)") && !contains(question, "goal:4 ("))?;

        let journal = waiting.journal()?;
        let pin = read_json(&journal.join("run.json"))?;
        let pinned_args = json!([
            truthy(&pin["inputs"]["argsSha256"]),
            truthy(&pin["inputs"]["args"])
        ]);
        self.expect(
            &format!("{name}ArgumentPin"),
            pinned_args,
            json!([true, false]),
            "the run pins its argument digest without saving the withheld goal in run.json",
        )?;

        let material = read_json(&journal.join("material.json"))?;
        let screening = material["taskScreening"]
            .as_object()
            .ok_or_else(|| io::Error::other("missing taskScreening object"))?;
        self.expect(
            &format!("{name}RetainedMaterial"),
            json!([
                screening.contains_key("withWords"),
                screening.contains_key("words"),
                material
                    .to_string()
                    .to_lowercase()
                    .contains(&denied.to_lowercase()),
                journal.join("task-screening.json").exists(),
            ]),
            json!([false, false, false, false]),
            "waiting retains screening locations without saving the denied lines or matched word",
        )?;
        Ok(ScreeningRun {
            waiting,
            output,
            prior,
            args,
        })
    }

    fn choose(&mut self, run: &ScreeningRun, choice: &str) -> io::Result<Response> {
        let file = self.w.dir.join("screening-choice.txt");
        fs::write(&file, choice)?;
        let replied = self.reply(run.waiting.id()?, &file)?;
        self.expect(
            "screeningReply",
            json!([replied.code, replied.json["status"]]),
            json!([0, "ready"]),
            "the normal reply command records the screening choice",
        )?;
        Ok(replied)
    }

    fn no_leak(
        &mut self,
        run: &ScreeningRun,
        responses: &[&Response],
        hidden: &[&str],
    ) -> io::Result<()> {
        let journal = run.waiting.journal()?;
        let mut diagnostics = ["events.jsonl", "result.json", "material.json"]
            .iter()
            .map(|name| fs::read_to_string(journal.join(name)))
            .collect::<io::Result<Vec<_>>>()?;
        for response in std::iter::once(&run.waiting).chain(responses.iter().copied()) {
            diagnostics.push(response.stdout.clone());
            diagnostics.push(response.stderr.clone());
        }
        let hidden = hidden
            .iter()
            .map(|value| value.to_lowercase())
            .collect::<Vec<_>>();
        let contains_hidden = diagnostics
            .iter()
            .map(|text| {
                let text = text.to_lowercase();
                hidden.iter().any(|value| text.contains(value))
            })
            .collect::<Vec<_>>();
        let clean = !contains_hidden.iter().any(|&found| found);
        self.observe("diagnosticsContainMatchedText", json!(contains_hidden));
        self.check(
            "events, results and CLI diagnostics omit the matched task text",
            clean,
        )
    }
}

pub fn flow_design_brief_private_word_exception(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-private-word-exception";
    record_flow(
        bin,
        out,
        scratch,
        id,
        "brief-private",
        |w, exe, observations| {
            private_word_exception(&mut BriefFixture::new(w, exe, observations)?)
        },
    )
}

fn private_word_exception(f: &mut BriefFixture<'_>) -> io::Result<()> {
    let allowed = "Fixture Harbor";
    let denied = "Fixture Ledger";
    let sensitive = "local-only-value";
    f.set_denylist(&format!("{allowed}\n{denied}\n"))?;
    let relative = "src/Fixture Harbor-id.mjs";
    let source_line = r#"export const header = "X-Fixture Harbor-Product";"#;
    let setting = ["to", "ken"].concat();
    f.commit_source(
        relative,
        &format!(
            "{source_line}\n// {denied}\nconst {setting} = {};\n",
            json!(sensitive)
        ),
        "add the private identifier fixture",
    )?;
    let output = f.w.dir.join("private.md");
    let identifier_question = "Where is the identifier defined?";
    let mut options =
        json!({"allowPrivateWords": ["fixture harbor"], "questions": [identifier_question]});
    let args = f.args(&output, options.clone())?;
    let public_run = f.start(&args, None)?;
    f.check(
        "a public brief cannot declare a private-word exception",
        public_run.code == 2
            && contains(
                &public_run.json["refused"],
                "only for private design briefs",
            ),
    )?;

    let alias = format!("repo1/{relative}");
    f.plan(identifier_question, &[&alias])?;
    f.flow.answer(
        "facts 1",
        &facts("Uses the Fixture Harbor header.", &alias, source_line),
    )?;
    f.flow
        .answer("draft", &draft(&format!("Verify the header from {alias}.")))?;
    f.approve_reviews()?;
    options["publicRepo"] = json!(false);
    let args = f.args(&output, options)?;
    let result = f.start(&args, None)?;
    f.expect(
        "privateBriefResult",
        json!([result.code, result.json["facts"], f.flow.steps()?]),
        json!([0, 1, STEPS]),
        "the same alias is available to planning, research and drafting",
    )?;
    let turns = fs::read_to_string(f.w.codex.join("fake-turns.jsonl"))?;
    f.expect(
        "privateSourceInTurns",
        json!([
            turns.contains(&alias),
            turns.contains("X-Fixture Harbor-Product"),
            turns.contains(denied),
            turns.contains(sensitive),
        ]),
        json!([true, true, false, false]),
        "the exact exception preserves the identifier and screens other words and credential lines",
    )?;
    let published = fs::read_to_string(&output)?;
    f.observe("privateBrief", json!(published));
    f.check(
        "the approved draft keeps the real relative path",
        published.contains(&alias),
    )?;

    let goal_line = format!("Review the clamp rollout with {denied}.");
    let goal_keyword_line = "Fix the token refresh";
    let mixed_goal_line = format!("Review password handling with {denied}.");
    let repo_path = f.flow.repo.to_string_lossy().into_owned();
    let zhome_path = f.w.zhome.to_string_lossy().into_owned();
    let goal = [
        "Keep the clamp within its range.",
        &goal_line,
        "Check both limits.",
        goal_keyword_line,
        &mixed_goal_line,
        &format!("Read {repo_path}/src/math.mjs."),
        &format!("Keep local notes in {zhome_path}/notes."),
    ]
    .join("\n");
    let question_keyword_line = "How is the cookie renewed?";
    let extract = f.w.dir.join("rollout.md");
    let invented = ["sk", "live", &"fixturevalue".repeat(3)].join("-");
    let context_line = format!("Keep the rollout notes from {denied}.");
    let context_keyword_line = "Describe how the cookie is scoped.";
    let marker_lines = [
        goal_keyword_line,
        question_keyword_line,
        context_keyword_line,
    ];
    let hidden = [denied, invented.as_str(), mixed_goal_line.as_str()];
    fs::write(
        &extract,
        format!(
            "Compare the two limits.\n{} = {}\n{context_line}\n{context_keyword_line}\n",
            ["api", "_key"].concat(),
            json!(format!("{invented}-{denied}"))
        ),
    )?;
    f.flow.answer("facts 1", &clamp_facts())?;
    f.flow.answer("draft", &draft("Check both limits."))?;

    let screened_question = format!("{QUESTION}\n[private text removed]\n{question_keyword_line}");
    let continued = f.begin_screening(
        "without-lines",
        false,
        &goal,
        &[&format!(
            "{QUESTION}\nAsk {denied}.\n{question_keyword_line}"
        )],
        &[&extract],
        denied,
    )?;
    let id = continued.waiting.id()?;
    let waiting = f.command(&["status", id], None)?;
    let repeated = f.resume(id, Some(&continued.args), None)?;
    f.expect(
        "screeningStatusAndResume",
        json!([
            waiting.json["status"],
            repeated.json["question"],
            f.flow.steps()?.len()
        ]),
        json!([
            "waiting",
            continued.waiting.json["question"],
            continued.prior
        ]),
        "status and resume expose the same waiting decision before any model call",
    )?;
    let locations = [
        "questions[1]:2 (private-word)",
        "context-1.md:2 (credential)",
        "context-1.md:3 (private-word)",
    ];
    f.check(
        "the owner can identify affected lines in questions and context documents",
        locations
            .iter()
            .all(|location| contains(&continued.waiting.json["question"], location))
            && !contains(&continued.waiting.json["question"], "questions[1]:3 (")
            && !contains(&continued.waiting.json["question"], "context-1.md:4 ("),
    )?;
    let keep = f.choose(&continued, CONTINUE)?;
    f.plan(
        &format!("{screened_question}\nSend the report to {denied}."),
        &[MATH_ALIAS],
    )?;
    let resumed = f.resume(id, None, None)?;
    let steps = f.flow.steps()?;
    f.expect(
        "continuedScreenedTask",
        json!([
            resumed.code,
            steps.get(continued.prior..).unwrap_or_default(),
            continued.output.exists()
        ]),
        json!([0, STEPS, true]),
        "continue uses the retained task on the same run",
    )?;
    let prompt = request_prompt(&continued.waiting, "plan")?;
    f.observe("screenedPlanPrompt", json!(prompt));
    f.check(
        "the planner gets the remaining goal and context lines",
        prompt.contains("Keep the clamp within its range.")
            && prompt.contains("Check both limits.")
            && !prompt.contains(denied)
            && !prompt.contains(&invented),
    )?;
    f.check(
        "known machine paths in task lines retain the surrounding text under aliases",
        prompt.contains("Read <repo>/src/math.mjs.")
            && prompt.contains("Keep local notes in <zodchi-home>/notes.")
            && !prompt.contains(&repo_path)
            && !prompt.contains(&zhome_path),
    )?;
    f.check(
        "continuing keeps marker-only lines and withholds the mixed private-word line",
        marker_lines.iter().all(|&line| prompt.contains(line))
            && !prompt.contains(&mixed_goal_line),
    )?;
    f.no_leak(&continued, &[&waiting, &repeated, &keep, &resumed], &hidden)?;

    let stopped = f.begin_screening("rephrase", false, &goal, &[QUESTION], &[], denied)?;
    let stop_reply = f.choose(&stopped, STOP)?;
    let refused = f.resume(stopped.waiting.id()?, None, None)?;
    let step_count = f.flow.steps()?.len();
    let published = stopped.output.exists();
    f.observe(
        "rephrasingStepCountAndOutput",
        json!([step_count, published]),
    );
    f.check(
        "stopping to rephrase finishes without a request or publication",
        refused.code == 2
            && contains(&refused.json["refused"], "stopped to rephrase")
            && step_count == stopped.prior
            && !published,
    )?;
    f.no_leak(&stopped, &[&stop_reply, &refused], &hidden)?;

    let permitted =
        f.begin_screening("allow-words", true, &goal, &[QUESTION], &[&extract], denied)?;
    let allow_reply = f.choose(&permitted, ALLOW)?;
    let id = permitted.waiting.id()?;
    let receipt_file = permitted.waiting.journal()?.join("task-screening.json");
    let missing_args = f.resume(id, None, None)?;
    let receipt_exists = receipt_file.exists();
    f.observe("receiptAfterMissingArguments", json!(receipt_exists));
    f.check(
        "the owner gets the resupply command when approving without the original arguments",
        missing_args.json["status"] == "waiting"
            && contains(&missing_args.json["next"], "--args")
            && !receipt_exists,
    )?;
    let original_extract = fs::read(&extract)?;
    fs::write(&extract, "An edit before the approved copy is pinned.\n")?;
    let changed_input = f.resume(id, Some(&permitted.args), None)?;
    f.expect(
        "changedExtract",
        json!([
            changed_input.json["status"],
            receipt_file.exists(),
            f.flow.steps()?.len()
        ]),
        json!(["waiting", false, permitted.prior]),
        "a changed extract cannot be approved or sent under the original screening decision",
    )?;
    fs::write(&extract, original_extract)?;
    let pinned = f.resume(id, Some(&permitted.args), Some("pin approved task words"))?;
    f.expect(
        "approvedTaskPin",
        json!([pinned.code, f.flow.steps()?.len()]),
        json!([75, permitted.prior]),
        "the approved text is pinned before any model turn",
    )?;
    fs::write(&extract, "An edit after the run pinned the document.\n")?;
    f.plan(
        &format!("{QUESTION}\nSend the report to {denied}."),
        &[MATH_ALIAS],
    )?;
    let interrupted = f.resume(id, None, Some("submit plan"))?;
    f.check(
        "the allowed prompt is pinned before the first call",
        interrupted.code == 75,
    )?;
    let receipt = read_json(&receipt_file)?;
    f.expect(
        "approvedPrivateWords",
        receipt["allowPrivateWords"].clone(),
        json!([denied.to_lowercase()]),
        "the private journal records the approved word for this run",
    )?;
    let prompt = request_prompt(&permitted.waiting, "plan")?;
    f.observe("approvedPlanPrompt", json!(prompt));
    f.check(
        "the approved original lines reach the planner while the credential stays withheld",
        prompt.contains(&goal_line)
            && prompt.contains(&context_line)
            && !prompt.contains(&invented)
            && !prompt.contains("An edit after the run"),
    )?;
    f.check(
        "the word exception restores the mixed line and marker-only lines stay visible",
        prompt.contains(&mixed_goal_line)
            && prompt.contains(goal_keyword_line)
            && prompt.contains(context_keyword_line),
    )?;
    let approved = f.resume(id, None, None)?;
    let steps = f.flow.steps()?;
    f.expect(
        "approvedTaskResume",
        json!([
            approved.code,
            steps.get(permitted.prior..).unwrap_or_default()
        ]),
        json!([0, STEPS]),
        "the accepted task uses its saved plan turn after interruption",
    )?;
    f.no_leak(
        &permitted,
        &[
            &allow_reply,
            &missing_args,
            &changed_input,
            &pinned,
            &interrupted,
            &approved,
        ],
        &hidden,
    )
}

pub fn flow_design_brief_large_source(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-design-brief-large-source";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        large_source(&mut BriefFixture::new(w, exe, observations)?)
    })
}

fn attachment<'a>(prompt: &'a str, name: &str) -> Option<&'a str> {
    let start = format!("<attachment path=\"{name}\">\n");
    let (_, body) = prompt.split_once(&start)?;
    body.split_once("\n</attachment>")
        .map(|(contents, _)| contents)
}

fn large_source(f: &mut BriefFixture<'_>) -> io::Result<()> {
    let question = "What limit does the generated configuration declare?";
    let relative = "src/generated.mjs";
    let alias = "repo1/src/generated.mjs";
    let quote = "export const limit = 42;";
    f.commit_source(
        relative,
        &format!("{quote}{}", "\n// padding\n".repeat(20_000)),
        "add a large generated file",
    )?;
    let extract = f.w.dir.join("extract.md");
    fs::write(&extract, format!("{quote}\n"))?;
    let cited = |file: &str| facts("The declared limit is 42.", file, quote);
    f.plan(question, &[alias, MATH_ALIAS])?;
    f.flow.answer("facts 1", &cited("context-1.md"))?;
    f.flow.answer(
        "draft",
        &draft("Confirm the declared limit from the supplied extract."),
    )?;
    f.approve_reviews()?;
    let output = f.w.dir.join("with-extract.md");
    let args = f.args(
        &output,
        json!({"questions": [question], "context": [extract]}),
    )?;
    let context_only = f.start(&args, None)?;
    f.expect(
        "contextOnlyEvidence",
        json!([
            context_only.code,
            context_only.json["status"],
            context_only.json["repositoryFacts"],
            context_only.json["contextFacts"],
            f.flow.steps()?,
        ]),
        json!([2, "waiting", 0, 1, ["plan", "facts 1"]]),
        "a readable repository source and a verified context quote still require an owner decision",
    )?;
    let output_exists = output.exists();
    f.observe("contextOnlyOutputExists", json!(output_exists));
    f.check(
        "the context-only stop explains the missing evidence before writing a draft",
        contains(&context_only.json["question"], "No repository facts")
            && !truthy(&context_only.json["draft"])
            && !output_exists,
    )?;

    let plan_prompt = request_prompt(&context_only, "plan")?;
    f.observe("largeSourcePlanPrompt", json!(plan_prompt));
    let available = attachment(&plan_prompt, "available-files.txt");
    f.check(
        "the readable inventory includes the extract alias",
        available
            .is_some_and(|contents| contents.contains("context-1.md") && !contents.contains(alias)),
    )?;
    let oversized = attachment(&plan_prompt, "oversized-files.txt")
        .map(|contents| contents.split('\n').collect::<Vec<_>>());
    f.expect(
        "oversizedFileAliases",
        json!(oversized),
        json!([alias]),
        "the planner can cite the oversized file by its pinned alias",
    )?;
    f.check(
        "the planner receives only the oversized file name",
        !plan_prompt.contains("// padding"),
    )?;
    let prompt = request_prompt(&context_only, "facts-1")?;
    f.observe("largeSourceFactsPrompt", json!(prompt));
    f.check(
        "facts receive the excerpt and the reason the large blob was omitted",
        prompt.contains("<attachment path=\"context-1.md\">")
            && prompt.contains(quote)
            && prompt.contains("limit 174762")
            && !prompt.contains("// padding"),
    )?;
    let id = context_only.id()?;
    let status = f.command(&["status", id], None)?;
    f.expect(
        "repositoryEvidenceChoices",
        json!([
            status.json["status"],
            status.json["ownerDecisions"][0]["options"]
        ]),
        json!(["waiting", ["Continue anyway", "Add sources", "Stop"]]),
        "the usual owner status displays all evidence choices",
    )?;
    let choice = f.w.dir.join("evidence-choice.txt");
    fs::write(&choice, "Continue anyway")?;
    let proceed = f.reply(id, &choice)?;
    f.check(
        "the owner can explicitly continue using the existing reply command",
        proceed.code == 0,
    )?;
    let result = f.resume(id, None, None)?;
    f.expect("contextExtractResume", json!([result.code, result.json["facts"], f.flow.steps()?]), json!([0, 1, STEPS]),
        "a stale large alias resolves to the attached extract and its verified quote after the owner chooses to proceed")?;

    let with_reply = f.w.dir.join("with-reply.md");
    f.plan(question, &[alias])?;
    let args = f.args(&with_reply, json!({"questions": [question]}))?;
    let waiting = f.start(&args, None)?;
    let steps = f.flow.steps()?;
    f.expect(
        "waitingForReadableSource",
        json!([waiting.code, waiting.json["status"], steps.last()]),
        json!([2, "waiting", "plan"]),
        "missing readable source asks for input without starting a fact call",
    )?;
    f.check(
        "the question names the missing source and the reply command",
        contains(&waiting.json["question"], alias)
            && contains(&waiting.json["question"], "flow reply"),
    )?;
    let id = waiting.id()?;
    let resumed_waiting = f.resume(id, None, None)?;
    f.expect(
        "unansweredSourceResume",
        json!([
            resumed_waiting.json["runId"],
            resumed_waiting.json["status"],
            f.flow.steps()?.len()
        ]),
        json!([id, "waiting", 5]),
        "resuming before an answer preserves the question without repeating the plan",
    )?;
    let reply = f.reply(id, &extract)?;
    f.check(
        "the owner supplies the focused extract to the existing run",
        reply.code == 0,
    )?;
    f.flow.answer("facts 1", &cited("owner-source.md"))?;
    let owner_only = f.resume(id, None, None)?;
    let steps = f.flow.steps()?;
    f.expect(
        "ownerExtractEvidence",
        json!([
            owner_only.code,
            owner_only.json["status"],
            owner_only.json["repositoryFacts"],
            owner_only.json["contextFacts"],
            steps.get(5..).unwrap_or_default(),
        ]),
        json!([2, "waiting", 0, 1, ["facts 1"]]),
        "a quote from the owner's extract is context evidence",
    )?;
    let accept_extract = f.reply(id, &choice)?;
    f.check(
        "the owner authorizes drafting from the extract",
        accept_extract.code == 0,
    )?;
    let draft_cut = f.resume(id, None, Some("submit draft"))?;
    f.check(
        "the owner extract supports a saved draft request",
        draft_cut.code == 75,
    )?;

    // Recreate a journal from before the repository evidence gate and origin counts.
    let journal = real_path(owner_only.journal()?)?;
    if !journal.starts_with(&f.w.zhome) {
        return Err(io::Error::other(
            "the owner extract journal is outside the fixture home",
        ));
    }
    let event_file = journal.join("events.jsonl");
    let mut events = fs::read_to_string(&event_file)?
        .trim()
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    events.retain(|event| event["step"] != "repository evidence");
    let researched = events
        .iter_mut()
        .find(|event| event["kind"] == "done" && event["step"] == "facts 1")
        .ok_or_else(|| io::Error::other("missing completed facts step in the journal"))?;
    researched["result"]
        .as_object_mut()
        .ok_or_else(|| io::Error::other("missing facts result object"))?
        .remove("repositoryFacts");
    let mut legacy_events = String::new();
    for (index, event) in events.iter_mut().enumerate() {
        event["seq"] = json!(index + 1);
        legacy_events.push_str(&serde_json::to_string(event)?);
        legacy_events.push('\n');
    }
    fs::write(&event_file, legacy_events)?;
    f.observe(
        "legacyEvidenceJournal",
        json!(FlowWorld::journal(&event_file)?),
    );
    let resumed = f.resume(id, None, None)?;
    let steps = f.flow.steps()?;
    f.expect(
        "legacyEvidenceResume",
        json!([
            resumed.code,
            resumed.json["runId"],
            resumed.json["facts"],
            steps.get(5..).unwrap_or_default()
        ]),
        json!([0, id, 1, ["facts 1", "draft", "review"]]),
        "the same run accepts a verified quote from the owner extract",
    )?;
    f.expect(
        "legacyEvidenceCounts",
        json!([
            resumed.json["repositoryFacts"],
            resumed.json["contextFacts"]
        ]),
        json!([0, 1]),
        "an older run resumes its saved draft with context-only evidence",
    )
}

pub fn flow_design_brief_claude(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-design-brief-claude";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        claude(&mut BriefFixture::new(w, exe, observations)?)
    })
}

fn claude(f: &mut BriefFixture<'_>) -> io::Result<()> {
    let home = f.w.dir.join("claude-fixture");
    fs::create_dir_all(home.join("answers"))?;
    fs::write(home.join("fake-auth.json"), "{}")?;
    write_json(&home.join("answers/facts-1.json"), &clamp_facts())?;
    write_json(
        &home.join("answers/draft.json"),
        &draft("Run the clamp scenario."),
    )?;
    let fake_claude = f.w.checkout()?.join("scripts/e2e/fake-claude.mjs");
    if !fake_claude.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("missing fixture {}", fake_claude.display()),
        ));
    }
    f.env.push(("FAKE_CLAUDE_HOME", home.clone()));
    f.env.push(("ZODCHI_CLAUDE_BIN", fake_claude));
    let model_options = json!({"models": {
        "writer": {"candidates": [{"provider": "claude", "model": "sonnet", "effort": "medium"}]},
        "researcher": {"candidates": [{"provider": "claude", "model": "haiku", "effort": "high"}]},
    }});
    let output = f.w.dir.join("mixed-brief.md");
    let args = f.args(&output, model_options.clone())?;
    let denied = f.start(&args, None)?;
    f.check(
        "explicit candidates still need the user's opt-in",
        denied.code == 2 && contains(&denied.json["refused"], "not enabled"),
    )?;
    let calls_file = home.join("calls.jsonl");
    f.expect(
        "claudeCallsBeforeOptIn",
        json!(calls_file.exists()),
        json!(false),
        "the disabled executor was never started",
    )?;
    write_json(&f.w.zhome.join("flow.json"), &json!({"claude": true}))?;
    let private_term = "Fixture Planning Group";
    f.set_denylist(&format!("{private_term}\n"))?;
    let mut screened_options = model_options.clone();
    screened_options["goal"] = json!(format!(
        "Keep the clamp within its range.\nReview the change with {private_term}."
    ));
    let screened_args = f.args(&f.w.dir.join("screened-claude.md"), screened_options)?;
    let screened = f.start(&screened_args, None)?;
    f.expect(
        "claudeScreeningGate",
        json!([
            screened.code,
            screened.json["status"],
            calls_file.exists(),
            f.flow.steps()?
        ]),
        json!([2, "waiting", false, []]),
        "task screening precedes even the first Claude availability call",
    )?;
    f.check(
        "the Claude run displays the affected input location",
        contains(&screened.json["question"], "goal:2 (private-word)"),
    )?;
    let reply_file = f.w.dir.join("screening-choice.txt");
    fs::write(&reply_file, STOP)?;
    let screened_id = screened.id()?;
    let stopped = f.reply(screened_id, &reply_file)?;
    f.expect(
        "claudeScreeningReply",
        stopped.json["status"].clone(),
        json!("ready"),
        "the owner can decline before any model preflight",
    )?;
    let refused = f.resume(screened_id, None, None)?;
    let calls_exist = calls_file.exists();
    f.observe("claudeCallsAfterRefusal", json!(calls_exist));
    f.check(
        "the refused task has no Claude calls",
        contains(&refused.json["refused"], "stopped to rephrase") && !calls_exist,
    )?;

    f.args(&output, model_options)?;
    f.approve_reviews()?;
    let cut = f.start(&args, Some("submit facts 1"))?;
    f.check(
        "the process stops after the Claude researcher has finished",
        cut.code == 75,
    )?;
    let mut runs = fs::read_dir(f.w.zhome.join("flows"))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    runs.retain(|id| id.as_os_str() != std::ffi::OsStr::new(screened_id));
    runs.sort();
    let id = runs
        .first()
        .and_then(|id| id.to_str())
        .ok_or_else(|| io::Error::other("missing Claude design brief run"))?;
    let result = f.resume(id, None, None)?;
    let models = &result.json["models"];
    f.expect(
        "mixedBriefModelSelection",
        json!([
            result.code,
            result.json["facts"],
            models["researcher"]["model"],
            models["writer"]["model"],
            models["architect"]["provider"],
        ]),
        json!([0, 1, "haiku", "sonnet", "codex"]),
        "the same run uses the pinned models and publishes the brief",
    )?;
    let calls = fs::read_to_string(&calls_file)?
        .trim()
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let expert_calls = calls
        .iter()
        .filter(|row| row["kind"] == "call" && row["step"] != "preflight")
        .map(|row| json!([row["step"], row["model"], row["effort"]]))
        .collect::<Vec<_>>();
    f.expect(
        "claudeExpertCalls",
        json!(expert_calls),
        json!([["facts 1", "haiku", "high"], ["draft", "sonnet", "medium"]]),
        "each Claude expert answers once, with the selected effort",
    )?;
    f.expect(
        "codexReviewCalls",
        json!(f.flow.steps()?),
        json!(["review"]),
        "the independent review is the only Codex turn",
    )
}
