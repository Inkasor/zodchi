use super::{observe, record_flow};
use crate::{
    flow_world::{FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";
const KEY: &str = "not-a-real-key-for-the-flow-claude-scenarios";
const MATH: &str = "src/math.mjs";
const CLAUDE_STEPS: [Option<&str>; 2] = [Some("preflight"), Some("write")];

struct ClaudeWorld {
    flow: FlowWorld,
    home: PathBuf,
    program: String,
    path: Option<String>,
}

impl ClaudeWorld {
    fn create(w: &mut World, enabled: bool) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let home = w.dir.join("claude-home");
        fs::create_dir_all(home.join("answers"))?;
        fs::write(home.join("fake-auth.json"), "{}")?;
        if enabled {
            fs::write(w.zhome.join("flow.json"), r#"{"claude":true}"#)?;
        }

        // This is the Claude CLI protocol fixture, invoked by Flow through its normal transport.
        let fake = w.checkout()?.join("scripts/e2e/fake-claude.mjs");
        fs::metadata(&fake)?;
        #[cfg(windows)]
        let (program, path) = (path_str(&fake)?.to_owned(), None);
        #[cfg(unix)]
        let (program, path) = {
            use std::{env, os::unix::fs::PermissionsExt};

            let bin = w.dir.join("bin");
            fs::create_dir(&bin)?;
            let shim = bin.join("claude");
            let quoted = path_str(&fake)?.replace('\'', "'\\''");
            fs::write(&shim, format!("#!/bin/sh\nexec node '{quoted}' \"$@\"\n"))?;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755))?;
            let inherited = env::var_os("PATH").unwrap_or_default();
            let dirs = env::split_paths(&inherited).filter(|dir| !dir.as_os_str().is_empty());
            let path =
                env::join_paths(std::iter::once(bin).chain(dirs)).map_err(io::Error::other)?;
            // An empty override selects PATH even if the parent set ZODCHI_CLAUDE_BIN.
            (String::new(), Some(path_str(Path::new(&path))?.to_owned()))
        };

        Ok(Self {
            flow,
            home,
            program,
            path,
        })
    }

    fn env(&self) -> io::Result<Vec<(&'static str, &str)>> {
        let mut env = vec![
            ("FAKE_CLAUDE_HOME", path_str(&self.home)?),
            ("ANTHROPIC_API_KEY", KEY),
            ("ZODCHI_CLAUDE_BIN", self.program.as_str()),
        ];
        if let Some(path) = &self.path {
            env.push(("PATH", path));
        }
        Ok(env)
    }

    fn script_answers(&self, claude_writer: bool) -> io::Result<()> {
        let patch = FlowWorld::patch(
            vec![self.flow.modify_from(MATH, STUB, FIXED)?],
            "clamp keeps x in range",
        );
        if claude_writer {
            fs::write(
                self.home.join("answers/write.json"),
                serde_json::to_vec(&patch)?,
            )?;
        } else {
            self.flow.answer("write", &patch)?;
        }
        self.flow
            .answer("review 1", &FlowWorld::review("approved", vec![]))
    }

    fn calls(&self) -> io::Result<Vec<Value>> {
        FlowWorld::journal(&self.home.join("calls.jsonl"))
    }
}

pub fn flow_claude_writer(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-claude-writer";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let c = ClaudeWorld::create(w, true)?;
        let f = &c.flow;
        let config = w.dir.join("claude-config");
        fs::create_dir(&config)?;
        let profile = json!({"HOME": w.home, "USERPROFILE": w.home, "CLAUDE_CONFIG_DIR": config});
        let mut env = c.env()?;
        env.extend([
            ("CLAUDE_CONFIG_DIR", path_str(&config)?),
            ("FAKE_CLAUDE_LOG_PROFILE", "1"),
        ]);
        c.script_answers(true)?;
        let args = w.dir.join(ARGS_FILE);
        f.args(
            &args,
            &json!({"models": {"expertWriter": {"candidates": [
                {"provider": "claude", "model": "haiku"}
            ]}}}),
        )?;

        env.push(("ZODCHI_FLOW_CUT", "submit write"));
        let (code, _) = f.run(w, exe, &args, &env)?;
        env.pop();
        w.assertion(
            "the process ends right after the call, before its receipt".into(),
            code == 75,
        )?;

        let run_id = first_run(w)?;
        let (code, result) = f.resume(w, exe, &run_id, &env)?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the resumed run goes on to approval, exit 0".into(),
            code == 0 && result["verdict"] == "approved",
        )?;
        let bound = &result["models"]["expertWriter"]["account"];
        let digest = bound.as_str().and_then(|s| s.strip_prefix("claude-"));
        w.assertion(
            "the Claude writer is bound to the account of its sign-in at the gate, as a digest"
                .into(),
            digest.is_some_and(|s| {
                s.len() == 16
                    && s.bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }),
        )?;
        w.assertion(
            "the pair uses the default Haiku effort and a distinct Codex reviewer".into(),
            result["models"] == json!({
                "expertWriter": {"provider": "claude", "model": "haiku", "effort": "high", "account": bound},
                "reviewer": {"provider": "codex", "model": "fake-writer", "effort": "medium"},
            }),
        )?;

        let log = c.calls()?;
        let calls = model_calls(&log);
        let steps = call_steps(&calls);
        observe(w, observations, "claudeSteps", json!(steps));
        w.assertion(
            "Claude ran the preflight at the gate and the write step once".into(),
            steps == CLAUDE_STEPS,
        )?;
        let version_count = log.iter().filter(|row| row["kind"] == "version").count();
        let auth_count = log.iter().filter(|row| row["kind"] == "auth").count();
        observe(
            w,
            observations,
            "claudeProbeCounts",
            json!([version_count, auth_count]),
        );
        w.assertion(
            "the program was checked once; its sign-in at the gate and again right before the call"
                .into(),
            [version_count, auth_count] == [1, 2],
        )?;
        for call in &calls {
            let step = field(&call["step"], "Claude call step")?;
            let argv = call_args(call)?;
            observe(
                w,
                observations,
                "claudeCall",
                json!({
                    "step": step, "args": argv, "cwd": call["cwd"], "profile": call["profile"],
                    "model": call["model"], "effort": call["effort"], "apiKey": call["apiKey"],
                }),
            );
            w.assertion(
                format!("the {step} call uses -p and --no-session-persistence"),
                has_arg(argv, "-p") && has_arg(argv, "--no-session-persistence"),
            )?;
            w.assertion(
                format!(
                    "the {step} call sees the temporary HOME, USERPROFILE and CLAUDE_CONFIG_DIR"
                ),
                call["profile"] == profile,
            )?;
        }
        let write = calls[1];
        let argv = call_args(write)?;
        w.assertion(
            "the call has the pinned model and effort, and no ANTHROPIC_ variable".into(),
            write["model"] == "haiku" && write["effort"] == "high" && write["apiKey"] == false,
        )?;
        let settings_file = after_arg(argv, "--settings")
            .ok_or_else(|| io::Error::other("Claude settings path is missing"))?;
        let settings = read_json(&f.repo.join(settings_file))?;
        observe(w, observations, "claudeWriteSettings", settings.clone());
        w.assertion(
            "the tool-free Haiku call lets Claude Code choose its default auto-compaction window"
                .into(),
            settings == json!({"disableAllHooks": true}),
        )?;
        w.assertion(
            "the call has no tools, no MCP servers, no hooks or plugins".into(),
            after_arg(argv, "--tools") == Some("")
                && has_arg(argv, "--safe-mode")
                && has_arg(argv, "--strict-mcp-config"),
        )?;
        let prompt = field(&write["prompt"], "Claude write prompt")?;
        let brief_in_prompt = prompt.contains("Make clamp(x, lo, hi) keep x");
        let schema_in_prompt = prompt.contains("A structured patch of one code package");
        observe(
            w,
            observations,
            "claudeWritePrompt",
            json!({"brief": brief_in_prompt, "schema": schema_in_prompt}),
        );
        w.assertion(
            "the message carries the brief and the step's schema".into(),
            brief_in_prompt && schema_in_prompt,
        )?;

        let steps = f.steps()?;
        observe(w, observations, "codexSteps", json!(steps));
        w.assertion("Codex ran the review only".into(), steps == ["review 1"])?;
        let commits = f.commits()?.len();
        let math = read_text(&f.repo.join(MATH))?;
        observe(
            w,
            observations,
            "committedPatch",
            json!({"commits": commits, "math": math}),
        );
        w.assertion(
            "the patch of the Claude writer is committed".into(),
            commits == 1 && math == FIXED,
        )?;

        let journal = Path::new(field(&result["journal"], "run journal")?);
        let events = FlowWorld::journal(&journal.join("events.jsonl"))?;
        let claim = events
            .iter()
            .find(|e| e["kind"] == "done" && e["step"] == "claim")
            .ok_or_else(|| io::Error::other("claim completion missing from journal"))?;
        let claim_path = Path::new(field(&claim["result"]["file"], "claim file")?);
        let home_entries = entries_under(&w.home)?;
        let extras: Vec<_> = home_entries
            .iter()
            .filter(|rel| rel.as_path() == Path::new(".zodchi") || !rel.starts_with(".zodchi"))
            .collect();
        observe(
            w,
            observations,
            "profileEntriesOutsideZodchi",
            json!(extras),
        );
        w.assertion(
            "the temporary HOME and USERPROFILE contain only Flow's .zodchi directory and its contents".into(),
            extras.len() == 1 && extras[0].as_path() == Path::new(".zodchi"),
        )?;
        let claim_in_home = claim_path
            .strip_prefix(&w.home)
            .is_ok_and(|rel| home_entries.iter().any(|entry| entry == rel));
        observe(w, observations, "claimInProfile", json!(claim_in_home));
        w.assertion(
            "the temporary home contains Flow's package claim".into(),
            claim_in_home,
        )?;
        let config_entries = entry_names(&config)?;
        observe(
            w,
            observations,
            "claudeConfigEntries",
            json!(config_entries),
        );
        w.assertion(
            "the temporary CLAUDE_CONFIG_DIR stays empty".into(),
            config_entries.is_empty(),
        )?;

        let intents = write_intents(&events);
        observe(
            w,
            observations,
            "writeIntents",
            json!(intents
                .iter()
                .map(|row| json!({
                    "key": row["key"], "executor": row["executor"], "model": row["model"],
                }))
                .collect::<Vec<_>>()),
        );
        w.assertion("one intent for the write step".into(), intents.len() == 1)?;
        let intent = intents[0];
        w.assertion(
            "the intent names the Claude executor before the call".into(),
            intent["executor"] == "claude" && intent["model"] == "haiku",
        )?;
        let done = events
            .iter()
            .find(|e| e["kind"] == "done" && e["step"] == "write");
        let done_has_patch = done.is_some_and(|row| row.to_string().contains("Math.max(lo, x)"));
        observe(
            w,
            observations,
            "writeDoneContainsPatch",
            json!(done_has_patch),
        );
        w.assertion(
            "the validated answer is journaled as done".into(),
            done_has_patch,
        )?;

        let job = journal
            .join("claude")
            .join(field(&intent["key"], "Claude intent key")?);
        let final_state = read_json(&job.join("final.json"))?;
        let started = match &final_state["turnStartedAt"] {
            Value::Null => false,
            Value::Bool(value) => *value,
            Value::Number(value) => value.as_f64().is_some_and(|n| n != 0.0),
            Value::String(value) => !value.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        };
        let raw = if final_state["status"] == "succeeded" && started {
            read_json(&job.join("raw.json"))?
        } else {
            Value::Null
        };
        observe(
            w,
            observations,
            "claudeReceipt",
            json!({
                "status": final_state["status"], "turnStarted": started, "account": final_state["account"], "rawType": raw["type"],
            }),
        );
        w.assertion(
            "the raw final message and the final state are in the journal".into(),
            final_state["status"] == "succeeded" && started && raw["type"] == "result",
        )?;
        let mut text = String::new();
        for path in entries_under(journal)? {
            let file = journal.join(path);
            if fs::metadata(&file)?.is_file() {
                text.push_str(&read_text(&file)?);
                text.push('\n');
            }
        }
        let has_key = text.contains(KEY);
        let has_org = text.contains("org-fake-one");
        observe(w, observations, "journalContainsCallerKey", json!(has_key));
        w.assertion(
            "the API key of the caller reaches no file of the journal".into(),
            !has_key,
        )?;
        observe(
            w,
            observations,
            "journalContainsAccountName",
            json!(has_org),
        );
        w.assertion(
            "the job names the bound account by its digest, never by its name".into(),
            !has_org && &final_state["account"] == bound,
        )?;

        let cache = read_json(&w.zhome.join("claude-preflight.json"))?;
        let cache_keys: Vec<_> = cache
            .as_object()
            .into_iter()
            .flat_map(|cache| cache.keys())
            .collect();
        observe(
            w,
            observations,
            "claudePreflightCacheKeys",
            json!(cache_keys),
        );
        w.assertion(
            "the passed preflight is cached for this CLI version, model and effort".into(),
            cache_keys.iter().any(|key| key.ends_with("|haiku|high")),
        )?;
        let claim = f.claim()?.unwrap_or(Value::Null);
        observe(w, observations, "claimStatus", claim["status"].clone());
        w.assertion(
            "the claim is closed as done".into(),
            claim["status"] == "done",
        )?;

        let (code, _) = f.resume(w, exe, field(&result["runId"], "run ID")?, &env)?;
        let claude_count = model_calls(&c.calls()?).len();
        let codex_count = f.steps()?.len();
        observe(
            w,
            observations,
            "finishedResumeCallCounts",
            json!([claude_count, codex_count]),
        );
        w.assertion(
            "resuming the finished run calls nothing".into(),
            code == 0 && claude_count == 2 && codex_count == 1,
        )
    })
}

pub fn flow_claude_cut(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-claude-cut";
    let fixture = "flow-claude-reserved";
    record_flow(bin, out, scratch, id, fixture, |w, exe, observations| {
        let c = ClaudeWorld::create(w, true)?;
        let f = &c.flow;
        c.script_answers(true)?;
        let args = w.dir.join(ARGS_FILE);
        f.args(&args, &json!({}))?;
        let mut env = c.env()?;
        env.push(("ZODCHI_FLOW_CUT", "claude reserved"));
        let (code, _) = f.run(w, exe, &args, &env)?;
        env.pop();
        w.assertion(
            "a cut after the key of the Claude call was reserved and before its job record".into(),
            code == 75,
        )?;

        let run_id = first_run(w)?;
        let (code, result) = f.resume(w, exe, &run_id, &env)?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "resume reads the reserved key as a call that never started and goes on to approval"
                .into(),
            code == 0 && result["verdict"] == "approved",
        )?;
        let log = c.calls()?;
        let steps = call_steps(&model_calls(&log));
        observe(w, observations, "claudeSteps", json!(steps));
        w.assertion(
            "Claude was asked the write step once".into(),
            steps == CLAUDE_STEPS,
        )?;
        let journal = Path::new(field(&result["journal"], "run journal")?);
        let events = FlowWorld::journal(&journal.join("events.jsonl"))?;
        let keys: Vec<_> = write_intents(&events)
            .into_iter()
            .map(|e| &e["key"])
            .collect();
        observe(w, observations, "writeIntentKeys", json!(keys));
        let retried = match keys.as_slice() {
            [first, second] => first
                .as_str()
                .is_some_and(|key| second.as_str() == Some(format!("{key}-r2").as_str())),
            _ => false,
        };
        w.assertion(
            "the reserved key is not reused: the step went on under the next key".into(),
            retried,
        )
    })
}

pub fn flow_claude_disabled(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-claude-disabled";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let c = ClaudeWorld::create(w, false)?;
        let f = &c.flow;
        c.script_answers(false)?;
        let args = w.dir.join(ARGS_FILE);
        f.args(
            &args,
            &json!({"models": {"expertWriter": {"candidates": [
                {"provider": "claude", "model": "opus", "effort": "high"},
                {"provider": "codex", "model": "fake-writer"},
            ]}}}),
        )?;
        let (code, result) = f.run(w, exe, &args, &c.env()?)?;
        let result = result.unwrap_or(Value::Null);
        let models = &result["models"];
        w.assertion(
            "approved by the Codex-only pair".into(),
            code == 0
                && models["expertWriter"]["model"] == "fake-writer"
                && models["reviewer"]["model"] == "fake-reviewer",
        )?;
        w.assertion(
            "the fallback uses the default effort and carries no account".into(),
            models["expertWriter"]
                == json!({"provider": "codex", "model": "fake-writer", "effort": "medium"}),
        )?;
        let skipped = &result["skipped"];
        w.assertion(
            "the first skipped candidate names why Claude was not used".into(),
            skipped[0].as_str().is_some_and(|s| {
                s.starts_with(
                    "expertWriter claude/opus: Claude is not an executor of this run: not enabled",
                )
            }),
        )?;
        w.assertion(
            "the reviewer of the same model is skipped".into(),
            skipped.as_array().into_iter().flatten().any(|row| {
                row.as_str().is_some_and(|s| {
                    s.contains("reviewer codex/fake-writer: the same model as the writer")
                })
            }),
        )?;
        let calls = c.calls()?.len();
        observe(w, observations, "claudeInvocationCount", json!(calls));
        w.assertion("the Claude program never ran".into(), calls == 0)
    })
}

fn first_run(w: &World) -> io::Result<String> {
    // The original takes the first sorted directory entry as the resume argument.
    Ok(entry_names(&w.zhome.join("flows"))?
        .into_iter()
        .next()
        .unwrap_or_else(|| "undefined".into()))
}

fn entry_names(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| path_str(Path::new(&entry?.file_name())).map(str::to_owned))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

fn model_calls(log: &[Value]) -> Vec<&Value> {
    log.iter().filter(|row| row["kind"] == "call").collect()
}

fn call_steps<'a>(calls: &[&'a Value]) -> Vec<Option<&'a str>> {
    calls.iter().map(|&row| row["step"].as_str()).collect()
}

fn write_intents(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|e| e["kind"] == "intent" && e["step"] == "write")
        .collect()
}

fn call_args(call: &Value) -> io::Result<&[Value]> {
    call["args"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other("Claude call arguments are missing"))
}

fn has_arg(argv: &[Value], flag: &str) -> bool {
    argv.iter().any(|arg| arg == flag)
}

fn after_arg<'a>(argv: &'a [Value], flag: &str) -> Option<&'a str> {
    let index = argv.iter().position(|arg| arg == flag)?;
    argv.get(index + 1)?.as_str()
}

fn field<'a>(value: &'a Value, name: &str) -> io::Result<&'a str> {
    value
        .as_str()
        .ok_or_else(|| io::Error::other(format!("missing or invalid {name}")))
}

fn path_str(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other(format!("non-UTF-8 fixture path {}", path.display())))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn read_text(path: &Path) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

fn entries_under(root: &Path) -> io::Result<Vec<PathBuf>> {
    fn walk(root: &Path, relative: &Path, entries: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in fs::read_dir(root.join(relative))? {
            let entry = entry?;
            let rel = relative.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                walk(root, &rel, entries)?;
            }
            entries.push(rel);
        }
        Ok(())
    }

    let mut entries = Vec::new();
    walk(root, Path::new(""), &mut entries)?;
    entries.sort();
    Ok(entries)
}
