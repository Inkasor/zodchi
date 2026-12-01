use super::{observe, record_flow};
use crate::{
    flow_world::{FlowWorld, FIXED},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const BROWSER_BYTES: &str = "browser fixture";
const DEFAULT_VARIABLE: &str = "ZODCHI_ACCEPTANCE_CHROMIUM";
const COMPETING_VARIABLE: &str = "zodchi_acceptance_chromium";
const ENV_SET: &str = "shell_environment_policy.set";
const WRITER_STEPS: [&str; 3] = ["write", "write continue 1", "write continue 2"];

pub fn flow_agent_browser_input(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-agent-browser-input";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let browser = w.dir.join("chromium-fixture");
        fs::write(&browser, BROWSER_BYTES)?;
        let browser_text = browser.to_string_lossy();
        let input = json!({"executable": browser});
        let invalid_inputs = [
            (
                json!({"mode": "agent", "browser": {"executable": browser, "variable": "PATH"}}),
                "protected environment variables are refused",
            ),
            (
                json!({"browser": input}),
                "expert mode refuses the browser input",
            ),
            (
                json!({"mode": "agent", "browser": {"executable": "chromium"}}),
                "relative browser paths are refused",
            ),
            (
                json!({"mode": "agent", "browser": {"executable": w.zhome}}),
                "a directory is not a browser file",
            ),
        ];
        for (index, (args, message)) in invalid_inputs.into_iter().enumerate() {
            let (code, _) = start(w, &f, exe, index + 1, &args, &[])?;
            w.assertion(message.into(), code == 2)?;
        }

        let roles = f.repo.join(".zodchi/roles");
        fs::create_dir_all(&roles)?;
        fs::write(
            roles.join("flow-work.json"),
            serde_json::to_vec(&json!({
                "extends": "flow-work",
                "config": {
                    "model_context_window": 272000,
                    (ENV_SET): {"EXISTING_FIXTURE": "kept", (DEFAULT_VARIABLE): "old"},
                    "shell_environment_policy.set.OTHER_FIXTURE": "also kept",
                    "shell_environment_policy.set.zodchi_acceptance_chromium": "wrong browser",
                },
            }))?,
        )?;
        let mut write = report("more", json!({"src/math.mjs": FIXED}));
        write["summary"] = json!(format!("launch failed at {browser_text}"));
        f.answer("write", &write)?;
        f.answer("write continue 1", &report("more", json!({})))?;
        let mut continuation = report("done", json!({}));
        continuation["summary"] = json!(format!("failed at {browser_text}"));
        continuation["checks"] = json!([{
            "command": "test", "exitCode": 1, "result": format!("browserType.launch: {browser_text}"),
        }]);
        f.answer("write continue 2", &continuation)?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;

        let (code, _) = start(
            w,
            &f,
            exe,
            5,
            &json!({"mode": "agent", "browser": input}),
            &[("ZODCHI_FLOW_CUT", "submit write continue 1")],
        )?;
        w.assertion("cut after submitting the continuation".into(), code == 75)?;

        let flows = w.zhome.join("flows");
        let names = fs::read_dir(&flows)?.collect::<io::Result<Vec<_>>>()?;
        let run = names
            .into_iter()
            .map(|entry| entry.file_name())
            .min()
            .and_then(|name| name.into_string().ok())
            .ok_or_else(|| invalid_data("missing Flow run ID after cut"))?;
        fs::write(&browser, "changed browser fixture")?;
        let (_, changed) = f.resume(w, exe, &run, &[])?;
        let changed = changed.unwrap_or(Value::Null);
        w.assertion(
            "submitted continuation replays, then changed bytes stop the next writer".into(),
            changed["stoppedAt"] == "browser prerequisite at write continue 2",
        )?;
        let events = read_events(&changed)?;
        let continuation_events: Vec<_> = events
            .iter()
            .filter(|event| {
                (event["kind"] == "done" && event["step"] == "write continue 1")
                    || (event["kind"] == "stop" && event["step"] == "write continue 2")
            })
            .map(|event| {
                json!({"kind": event["kind"], "step": event["step"], "stoppedAt": event["stoppedAt"]})
            })
            .collect();
        observe(
            w,
            observations,
            "eventsAfterChangedBrowser",
            json!(continuation_events),
        );
        w.assertion(
            "submitted continuation has a done receipt before the stop".into(),
            continuation_events
                .iter()
                .any(|event| event["kind"] == "done"),
        )?;
        w.assertion(
            "the changed pin stops write continue 2".into(),
            continuation_events.iter().any(|event| {
                event["kind"] == "stop"
                    && event["stoppedAt"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("browser prerequisite"))
            }),
        )?;

        let remark = w.dir.join("browser-remark.txt");
        let canonical = real_path(&browser)?;
        let canonical_text = canonical.to_string_lossy();
        let remark_text =
            format!("Keep the output integer. Browser paths: {browser_text} and {canonical_text}");
        fs::write(&remark, &remark_text)?;
        let (code, recorded) = owner_file_command(w, exe, "remark", &run, &remark)?;
        w.assertion(
            "the owner remark is recorded before review".into(),
            code == 0,
        )?;
        let remark_id = string(&recorded, "remarkId")?;
        let receipt: Value = serde_json::from_slice(&fs::read(
            flows
                .join(&run)
                .join("remarks")
                .join(format!("{remark_id}.json")),
        )?)?;
        observe(w, observations, "localRemarkText", receipt["text"].clone());
        w.assertion(
            "the local remark receipt remains unchanged".into(),
            receipt["text"] == remark_text,
        )?;

        fs::write(&browser, BROWSER_BYTES)?;
        let (code, resumed) = f.resume(w, exe, &run, &[])?;
        w.assertion(
            "resume completes".into(),
            code == 0 && resumed.is_some_and(|res| res["approved"] == true),
        )?;
        let calls = read_json_lines(&f.codex.join("fake-turns.jsonl"))?;
        observe(w, observations, "stepsAfterResume", json!(steps(&calls)));
        for step in WRITER_STEPS {
            let call = turn(&calls, step);
            let config = &call["config"];
            let env = &config[ENV_SET];
            let prompt = string(call, "prompt")?;
            let count = calls.iter().filter(|row| row["step"] == step).count();
            let competing = env.get(COMPETING_VARIABLE).is_some();
            let names_variable = prompt.contains(DEFAULT_VARIABLE);
            observe(
                w,
                observations,
                "writerBrowserSettings",
                json!({
                    "step": step,
                    "environment": env,
                    "contextWindow": config["model_context_window"],
                    "hasCompetingVariable": competing,
                    "promptNamesVariable": names_variable,
                    "callCount": count,
                }),
            );
            w.assertion(
                format!("{step} receives the pinned path"),
                same_path(&env[DEFAULT_VARIABLE], &real_path(&browser)?),
            )?;
            w.assertion(
                "writer role settings survive the override".into(),
                config["model_context_window"] == 272000 && env["EXISTING_FIXTURE"] == "kept",
            )?;
            w.assertion(
                "dotted leaf survives the merge".into(),
                env["OTHER_FIXTURE"] == "also kept",
            )?;
            if cfg!(windows) {
                w.assertion(
                    "Windows removes a differently cased competing variable".into(),
                    !competing,
                )?;
            }
            w.assertion(
                format!("{step} names the browser variable only in the first writer turn"),
                names_variable == (step == "write"),
            )?;
            w.assertion(format!("{step} runs only once"), count == 1)?;
        }
        let continuation_prompt = string(turn(&calls, "write continue 1"), "prompt")?;
        let mentions_browser = continuation_prompt.contains(browser_text.as_ref());
        observe(
            w,
            observations,
            "continuationMentionsBrowserPath",
            json!(mentions_browser),
        );
        w.assertion(
            "continuation handoff redacts the browser path".into(),
            !mentions_browser,
        )?;

        let review = turn(&calls, "review 1");
        let review_config = review.get("config").filter(|config| !config.is_null());
        let review_env = review_config.map_or(&Value::Null, |config| &config[ENV_SET]);
        observe(w, observations, "reviewEnvironment", review_env.clone());
        w.assertion(
            "review does not receive the browser".into(),
            review_config.is_some() && !truthy(review_env),
        )?;
        let prompt = string(review, "prompt")?;
        let has_remark = prompt.contains("Keep the output integer.");
        let has_placeholder = prompt.contains("<browser>");
        let has_configured = prompt.contains(browser_text.as_ref());
        let has_canonical = prompt.contains(canonical_text.as_ref());
        observe(
            w,
            observations,
            "reviewRemarkHandoff",
            json!({
                "hasRemark": has_remark, "hasBrowserPlaceholder": has_placeholder,
                "hasConfiguredPath": has_configured, "hasCanonicalPath": has_canonical,
            }),
        );
        w.assertion(
            "review receives the owner remark with both browser paths sanitized".into(),
            has_remark && has_placeholder && !has_configured && !has_canonical,
        )?;

        let attached = prompt
            .split_once("<attachment path=\"writer-checks.json\">\n")
            .and_then(|(_, rest)| rest.split_once("\n</attachment>"))
            .map(|(body, _)| body);
        w.assertion(
            "review receives writer check receipts".into(),
            attached.is_some_and(|body| !body.is_empty()),
        )?;
        let attachment: Value = serde_json::from_str(attached.unwrap_or_default())?;
        let checks = &attachment["checks"];
        observe(w, observations, "reviewWriterChecks", checks.clone());
        w.assertion(
            "review check attachment redacts the browser path".into(),
            checks.as_array().is_some_and(|checks| {
                checks.iter().any(|check| {
                    check["result"].as_str().is_some_and(|result| {
                        result.contains("browserType.launch")
                            && !result.contains(browser_text.as_ref())
                    })
                })
            }),
        )
    })
}

pub fn flow_agent_browser_reply_redaction(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-agent-browser-reply-redaction";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let browser = w.zhome.join("chromium-fixture");
        let browser_text = browser.to_string_lossy();
        let variable = "APP_TEST_CHROME";
        fs::write(&browser, BROWSER_BYTES)?;
        let summary = format!("Launch failed at {browser_text}");
        let mut blocked = report("blocked", json!({}));
        blocked["summary"] = json!(summary);
        f.answer("write", &blocked)?;
        let (_, first) = start(
            w,
            &f,
            exe,
            1,
            &json!({
                "mode": "agent", "browser": {"executable": browser, "variable": variable},
            }),
            &[],
        )?;
        w.assertion(
            "the writer waits for a reply".into(),
            first["status"] == "waiting",
        )?;
        let events = read_events(&first)?;
        let write = events
            .iter()
            .find(|row| row["kind"] == "done" && row["step"] == "write");
        let journal_summary = &write.unwrap_or(&Value::Null)["result"]["summary"];
        observe(
            w,
            observations,
            "blockedWriterSummary",
            journal_summary.clone(),
        );
        w.assertion(
            "the original journal receipt is preserved".into(),
            *journal_summary == summary,
        )?;

        let reply = w.dir.join("reply.txt");
        fs::write(&reply, "Continue the work.")?;
        let run = string(&first, "runId")?;
        let (code, _) = owner_file_command(w, exe, "reply", run, &reply)?;
        w.assertion("the owner reply is recorded".into(), code == 0)?;
        f.answer("write", &report("done", json!({"src/math.mjs": FIXED})))?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let (code, resumed) = f.resume(w, exe, run, &[])?;
        w.assertion(
            "the reply resumes the writer".into(),
            code == 0 && resumed.is_some_and(|res| res["approved"] == true),
        )?;

        let calls = read_json_lines(&f.codex.join("fake-turns.jsonl"))?;
        observe(w, observations, "stepsAfterReply", json!(steps(&calls)));
        let writer_path = &turn(&calls, "write")["config"][ENV_SET][variable];
        observe(w, observations, "alternateBrowserPath", writer_path.clone());
        w.assertion(
            "writer receives the alternate variable".into(),
            same_path(writer_path, &real_path(&browser)?),
        )?;
        let review_config = turn(&calls, "review 1").get("config").map(Value::to_string);
        let review_has_variable = review_config
            .as_ref()
            .map(|config| config.contains(variable));
        observe(
            w,
            observations,
            "reviewNamesAlternateVariable",
            json!(review_has_variable),
        );
        w.assertion(
            "review does not receive the alternate variable".into(),
            review_has_variable == Some(false),
        )?;
        let prompt = string(calls.get(1).unwrap_or(&Value::Null), "prompt")?;
        let has_summary = prompt.contains("Launch failed at");
        let has_browser = prompt.contains(browser_text.as_ref());
        observe(
            w,
            observations,
            "replyHandoff",
            json!({
                "hasSummary": has_summary, "hasBrowserPath": has_browser,
            }),
        );
        w.assertion(
            "the reply handoff redacts the browser path".into(),
            has_summary && !has_browser,
        )
    })
}

pub fn flow_agent_prerequisite_superseded(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-agent-prerequisite-superseded";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let mut write = report("more", json!({}));
        write["checks"] = json!([{
            "command": "node test.mjs", "exitCode": 1, "result": "ERR_MODULE_NOT_FOUND",
        }]);
        f.answer("write", &write)?;
        let mut blocked = report("blocked", json!({}));
        blocked["summary"] = json!("junction refused");
        blocked["checks"] = json!([{
            "command": "test", "exitCode": 1, "result": "Executable doesn't exist at /unrelated",
        }]);
        f.answer("write continue 1", &blocked)?;
        let (_, result) = start(w, &f, exe, 1, &json!({"mode": "agent"}), &[])?;
        observe(
            w,
            observations,
            "blockedPrerequisite",
            json!({
                "status": result["status"], "prerequisiteHint": result["prerequisiteHint"],
            }),
        );
        w.assertion(
            "only the blocked turn's browser-specific evidence counts".into(),
            result["status"] == "waiting" && !truthy(&result["prerequisiteHint"]),
        )
    })
}

fn report(status: &str, writes: Value) -> Value {
    json!({
        "status": status, "flowWrites": writes, "summary": status, "criteria": [],
        "questions": [], "changedFiles": [], "checks": [],
    })
}

fn start(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    index: usize,
    extra: &Value,
    overrides: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    let args = w
        .dir
        .join(format!("args-00000000-0000-4000-8000-{index:012}.json"));
    f.args(&args, extra)?;
    let (code, result) = f.run(w, exe, &args, overrides)?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn owner_file_command(
    w: &mut World,
    exe: &Path,
    subcommand: &str,
    run: &str,
    file: &Path,
) -> io::Result<(i32, Value)> {
    let cwd = w.dir.clone();
    let (code, stdout, _) = w.command(
        exe,
        &[
            "flow".into(),
            subcommand.into(),
            run.into(),
            "--file".into(),
            file.to_string_lossy().into_owned(),
        ],
        &cwd,
    )?;
    Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
}

fn read_events(result: &Value) -> io::Result<Vec<Value>> {
    read_json_lines(&Path::new(string(result, "journal")?).join("events.jsonl"))
}

fn read_json_lines(file: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(file)?
        .trim()
        .lines()
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn string<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| invalid_data(format!("missing string field {field}")))
}

fn steps(calls: &[Value]) -> Vec<&Value> {
    calls.iter().map(|call| &call["step"]).collect()
}

fn turn<'a>(calls: &'a [Value], step: &str) -> &'a Value {
    calls
        .iter()
        .find(|call| call["step"] == step)
        .unwrap_or(&Value::Null)
}

fn same_path(observed: &Value, canonical: &Path) -> bool {
    observed.as_str().is_some_and(|observed| {
        let path = Path::new(observed);
        let real = real_path(path);
        let resolved = real.as_deref().unwrap_or(path);
        if cfg!(windows) {
            resolved.to_string_lossy().to_lowercase() == canonical.to_string_lossy().to_lowercase()
        } else {
            resolved == canonical
        }
    })
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}
