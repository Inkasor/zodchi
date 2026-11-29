use super::{observe, record_flow};
use crate::{
    flow_world::{git, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

const MATH: &str = "src/math.mjs";
const KEY: &str = "not-a-real-key-for-the-flow-claude-scenarios";
const MISSING: &str = "the claude program is missing";
const PROSE: &str = "Here is the patch: clamp now uses Math.min and Math.max.";
const STOPPED: &str = "gateway failed at write";

enum Claude {
    Missing,
    SignedOut,
    SignedIn,
}

struct ClaudeFixture {
    flow: FlowWorld,
    home: PathBuf,
    flow_config: PathBuf,
    program_override: String,
    search_path: Option<String>,
}

impl ClaudeFixture {
    fn create(w: &mut World, claude: Claude) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let home = w.dir.join("claude-home");
        fs::create_dir_all(home.join("answers"))?;
        if !matches!(claude, Claude::SignedOut) {
            fs::write(home.join("fake-auth.json"), "{}")?;
        }
        let flow_config = w.zhome.join("flow.json");
        fs::write(&flow_config, r#"{"claude":true}"#)?;
        let (program_override, search_path) = claude_program(w, claude)?;
        Ok(Self {
            flow,
            home,
            flow_config,
            program_override,
            search_path,
        })
    }

    fn enable(&self, enabled: bool) -> io::Result<()> {
        fs::write(
            &self.flow_config,
            serde_json::to_vec(&json!({"claude": enabled}))?,
        )
    }

    fn set_orgs(&self, orgs: &[&str]) -> io::Result<()> {
        fs::write(
            self.home.join("fake-auth.json"),
            serde_json::to_vec(&json!({"orgs": orgs}))?,
        )
    }

    fn patch(&self) -> io::Result<Value> {
        Ok(FlowWorld::patch(
            vec![self.flow.modify_from(MATH, STUB, FIXED)?],
            "clamp keeps x in range",
        ))
    }

    fn approve_review(&self) -> io::Result<()> {
        self.flow
            .answer("review 1", &FlowWorld::review("approved", vec![]))
    }

    fn write_answer(&self, text: impl AsRef<[u8]>) -> io::Result<()> {
        fs::write(self.home.join("answers/write.json"), text)
    }

    fn model_steps(&self) -> io::Result<Vec<String>> {
        FlowWorld::journal(&self.home.join("calls.jsonl"))?
            .into_iter()
            .filter(|call| call["kind"] == "call")
            .map(|call| required_string(&call, "step").map(str::to_owned))
            .collect()
    }

    fn overrides(&self) -> io::Result<Vec<(&str, &str)>> {
        let mut overrides = vec![
            ("FAKE_CLAUDE_HOME", path_str(&self.home)?),
            ("ANTHROPIC_API_KEY", KEY),
            ("ZODCHI_CLAUDE_BIN", self.program_override.as_str()),
        ];
        if let Some(path) = self.search_path.as_deref() {
            overrides.push(("PATH", path));
        }
        Ok(overrides)
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        args_number: u8,
        extra: &Value,
    ) -> io::Result<(i32, Value)> {
        let args = w.dir.join(format!(
            "args-00000000-0000-4000-8000-{args_number:012}.json"
        ));
        self.flow.args(&args, extra)?;
        let (code, result) = self.flow.run(w, exe, &args, &self.overrides()?)?;
        Ok((code, result.unwrap_or(Value::Null)))
    }

    fn rerun(&self, w: &mut World, exe: &Path, run_id: &str) -> io::Result<(i32, Value)> {
        let (code, result) = self.flow.command(
            w,
            exe,
            &[
                "code-package".into(),
                "--resume".into(),
                run_id.into(),
                "--rerun".into(),
                "write".into(),
            ],
            &self.overrides()?,
        )?;
        Ok((code, result.unwrap_or(Value::Null)))
    }
}

fn claude_program(w: &World, claude: Claude) -> io::Result<(String, Option<String>)> {
    let path = env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<_> = env::split_paths(&path)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    if matches!(claude, Claude::Missing) {
        dirs = path_without_claude(w, dirs)?;
    } else {
        let fake = w.checkout()?.join("scripts/e2e/fake-claude.mjs");
        if !fake.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("missing {}", fake.display()),
            ));
        }
        #[cfg(windows)]
        return Ok((path_str(&fake)?.to_owned(), None));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let bin = w.dir.join("bin");
            fs::create_dir(&bin)?;
            let program = bin.join("claude");
            let script = path_str(&fake)?.replace('\'', "'\\''");
            fs::write(
                &program,
                format!("#!/bin/sh\nexec node '{script}' \"$@\"\n"),
            )?;
            fs::set_permissions(program, fs::Permissions::from_mode(0o755))?;
            dirs.insert(0, bin);
        }
    }
    let path = env::join_paths(dirs).map_err(io::Error::other)?;
    let path = path
        .into_string()
        .map_err(|_| invalid("fixture PATH is not UTF-8"))?;
    // World overrides strings. An empty override is treated as unset by Claude discovery.
    Ok((String::new(), Some(path)))
}

fn path_without_claude(w: &World, dirs: Vec<PathBuf>) -> io::Result<Vec<PathBuf>> {
    let holds_claude = |dir: &Path| {
        ["claude", "claude.exe", "claude.cmd"]
            .iter()
            .any(|name| dir.join(name).exists())
    };
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    let node = dirs
        .iter()
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Node is required on PATH"))?;
    let resolved = real_path(&node)?;
    let mut kept: Vec<_> = dirs.into_iter().filter(|dir| !holds_claude(dir)).collect();
    // Preserve the original Node when removing a directory that supplies both programs.
    if node.parent().is_some_and(holds_claude) || resolved.parent().is_some_and(holds_claude) {
        let own = w.dir.join("node-bin");
        fs::create_dir(&own)?;
        let dest = own.join(name);
        #[cfg(windows)]
        fs::copy(&resolved, &dest)?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&resolved, &dest).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "cannot create Node fixture link {}: {error}",
                    dest.display()
                ),
            )
        })?;
        kept.insert(0, own);
    }
    Ok(kept)
}

pub fn flow_claude_missing(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-claude-missing";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let missing = ClaudeFixture::create(w, Claude::Missing)?;
        missing.flow.answer("write", &missing.patch()?)?;
        missing.approve_review()?;
        let (code, result) = missing.start(w, exe, 1, &json!({}))?;
        check(
            w,
            "approved by the Codex pair",
            code == 0 && result["models"]["expertWriter"]["provider"] == "codex",
        )?;
        check(
            w,
            "the skipped Claude candidate says the program is missing",
            skipped(
                &result,
                &format!("claude/opus: Claude preflight: {MISSING}"),
            ),
        )?;

        let only = json!({"models": {"expertWriter": {"candidates": [
            {"provider": "claude", "model": "opus", "effort": "high"}
        ]}}});
        let (code, refused) = missing.start(w, exe, 2, &only)?;
        check(
            w,
            "no valid pair left: refused with the reason",
            code == 2
                && mentions_in_order(
                    &refused["refused"],
                    &[
                        "No writer/reviewer pair of distinct models: ",
                        "claude program is missing",
                    ],
                ),
        )?;
        let commits = missing.flow.commits()?.len();
        observe(w, observations, "commitsAfterRefusal", json!(commits));
        check(w, "the refused run changed nothing", commits == 1)?;

        *w = w.next_fixture("flow-claude-signed-out")?;
        let signed_out = ClaudeFixture::create(w, Claude::SignedOut)?;
        signed_out.flow.answer("write", &signed_out.patch()?)?;
        signed_out.approve_review()?;
        let (code, result) = signed_out.start(w, exe, 1, &json!({}))?;
        check(
            w,
            "signed out: the Codex pair runs",
            code == 0 && result["models"]["expertWriter"]["provider"] == "codex",
        )?;
        let reason =
            "claude/opus: Claude preflight: Claude Code is not signed in with a Claude subscription";
        check(
            w,
            "the reason names the missing subscription sign-in",
            skipped(&result, reason),
        )?;
        let steps = signed_out.model_steps()?;
        observe(w, observations, "claudeStepsWhileSignedOut", json!(steps));
        check(w, "no model call was sent to Claude", steps.is_empty())
    })
}

pub fn flow_claude_invalid(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-claude-invalid";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let c = ClaudeFixture::create(w, Claude::SignedIn)?;
        c.write_answer(PROSE)?;
        c.approve_review()?;
        let (code, result) = c.start(w, exe, 1, &json!({}))?;
        check(
            w,
            "the run stops at the write step",
            code == 2 && result["stoppedAt"] == STOPPED,
        )?;
        check(
            w,
            "the failure says why",
            contains(&result["infra"], "not one JSON object"),
        )?;

        let claude = c.model_steps()?;
        observe(
            w,
            observations,
            "claudeStepsAfterInvalidAnswer",
            json!(claude),
        );
        let codex = c.flow.steps()?;
        observe(
            w,
            observations,
            "codexStepsAfterInvalidAnswer",
            json!(codex),
        );
        let commits = c.flow.commits()?.len();
        observe(w, observations, "commitsAfterInvalidAnswer", json!(commits));
        check(
            w,
            "one Claude call, no Codex writer instead, nothing committed",
            claude == ["preflight", "write"] && codex.is_empty() && commits == 0,
        )?;

        let math = c.flow.repo.join(MATH);
        let contents = fs::read(&math)?;
        observe(w, observations, "mathAfterInvalidAnswer", json!(contents));
        let claim = claim_status(&c.flow)?;
        observe(w, observations, "claimAfterInvalidAnswer", claim.clone());
        check(
            w,
            "nothing applied, the claim stays open",
            contents == STUB.as_bytes() && claim == "open",
        )?;

        let journal = Path::new(required_string(&result, "journal")?);
        let events = FlowWorld::journal(&journal.join("events.jsonl"))?;
        let intent = events
            .iter()
            .find(|event| event["kind"] == "intent" && event["step"] == "write")
            .ok_or_else(|| invalid("no write intent in the Flow journal"))?;
        let raw = fs::read(
            journal
                .join("claude")
                .join(required_string(intent, "key")?)
                .join("raw.json"),
        )?;
        observe(w, observations, "rawAfterInvalidAnswer", json!(raw));
        check(
            w,
            "the raw message is in the journal",
            String::from_utf8_lossy(&raw).contains("Here is the patch"),
        )?;

        let run_id = required_string(&result, "runId")?;
        let patch = c.patch()?;
        let mut extra = patch.clone();
        extra["note"] = json!("an extra field");
        c.write_answer(serde_json::to_vec(&extra)?)?;
        let (code, second) = c.rerun(w, exe, run_id)?;
        check(
            w,
            "an answer with a field outside the schema stops too",
            code == 2
                && contains(
                    &second["infra"],
                    "does not follow the step's schema: answer has note",
                ),
        )?;

        c.write_answer(serde_json::to_vec(&patch)?)?;
        let exit = c.home.join("answers/write.exit");
        fs::write(&exit, "3")?;
        let (code, crashed) = c.rerun(w, exe, run_id)?;
        check(
            w,
            "a valid answer followed by exit 3 is a recorded failure, not a success",
            code == 2
                && crashed["stoppedAt"] == STOPPED
                && contains(
                    &crashed["infra"],
                    "claude exited 3 after an answer in the schema",
                ),
        )?;
        let commits = c.flow.commits()?.len();
        observe(w, observations, "commitsAfterFailedExit", json!(commits));
        let contents = fs::read(&math)?;
        observe(w, observations, "mathAfterFailedExit", json!(contents));
        check(
            w,
            "nothing of the answer of a failed call was applied",
            commits == 0 && contents == STUB.as_bytes(),
        )?;

        fs::remove_file(exit)?;
        let (code, approved) = c.rerun(w, exe, run_id)?;
        let steps = c.model_steps()?;
        observe(w, observations, "claudeStepsAfterCleanRerun", json!(steps));
        check(
            w,
            "a rerun with a valid answer and a clean exit goes on to approval",
            code == 0
                && approved["verdict"] == "approved"
                && steps.iter().filter(|step| step.as_str() == "write").count() == 4,
        )?;
        let files = git(&c.flow.repo, &["show", "--name-only", "--format=", "HEAD"])?;
        observe(w, observations, "filesInFinalCommit", json!(files));
        check(w, "one commit of the claimed file", files == MATH)
    })
}

pub fn flow_claude_account(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-claude-account";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let c = ClaudeFixture::create(w, Claude::SignedIn)?;
        c.set_orgs(&["org-fake-one", "org-fake-two"])?;
        c.write_answer(serde_json::to_vec(&c.patch()?)?)?;
        c.approve_review()?;
        let (code, result) = c.start(w, exe, 1, &json!({}))?;
        check(
            w,
            "the run stops at the write step",
            code == 2 && result["stoppedAt"] == "gateway refused at write",
        )?;
        check(
            w,
            "the refusal says the account changed and nothing was sent",
            mentions_in_order(
                &result["infra"],
                &[
                    "signed in with another account ",
                    " than the one this run was bound to at the gate ",
                    "nothing was sent",
                ],
            ),
        )?;
        let claude = c.model_steps()?;
        observe(
            w,
            observations,
            "claudeStepsAfterAccountChange",
            json!(claude),
        );
        let codex = c.flow.steps()?;
        observe(
            w,
            observations,
            "codexStepsAfterAccountChange",
            json!(codex),
        );
        let commits = c.flow.commits()?.len();
        observe(w, observations, "commitsAfterAccountChange", json!(commits));
        let claim = claim_status(&c.flow)?;
        observe(w, observations, "claimAfterAccountChange", claim.clone());
        check(
            w,
            "the other account never got the step, no other model was asked, nothing committed, the claim open",
            claude == ["preflight"] && codex.is_empty() && commits == 0 && claim == "open",
        )?;
        let journal = Path::new(required_string(&result, "journal")?);
        let has_names = tree_contains(journal, "org-fake-")?;
        observe(
            w,
            observations,
            "journalContainsAccountNames",
            json!(has_names),
        );
        check(
            w,
            "neither account reaches the journal by its name",
            !has_names,
        )?;

        let run_id = required_string(&result, "runId")?;
        c.set_orgs(&["org-fake-one"])?;
        c.enable(false)?;
        let (code, off) = c.rerun(w, exe, run_id)?;
        check(
            w,
            "Claude disabled before the rerun: refused",
            code == 2 && contains(&off["infra"], "Claude is no longer enabled as an executor"),
        )?;
        let steps = c.model_steps()?;
        observe(w, observations, "claudeStepsWhileDisabled", json!(steps));
        check(
            w,
            "still only the preflight reached Claude",
            steps.len() == 1,
        )?;

        c.enable(true)?;
        let (code, back) = c.rerun(w, exe, run_id)?;
        let steps = c.model_steps()?;
        observe(w, observations, "claudeStepsAfterReenable", json!(steps));
        check(
            w,
            "enabled and signed in with the bound account again: the rerun goes on to approval",
            code == 0 && back["verdict"] == "approved" && steps == ["preflight", "write"],
        )
    })
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    // Trace.ok records the portion before a colon followed by a space.
    let recorded = name.split_once(": ").map_or(name, |(prefix, _)| prefix);
    w.assertion(recorded.into(), passed)
        .map_err(|_| io::Error::other(format!("assertion failed: {name}")))
}

fn claim_status(f: &FlowWorld) -> io::Result<Value> {
    Ok(f.claim()?.unwrap_or(Value::Null)["status"].clone())
}

fn contains(value: &Value, needle: &str) -> bool {
    value.as_str().is_some_and(|text| text.contains(needle))
}

fn skipped(result: &Value, reason: &str) -> bool {
    result["skipped"]
        .as_array()
        .is_some_and(|values| values.iter().any(|value| contains(value, reason)))
}

fn mentions_in_order(value: &Value, parts: &[&str]) -> bool {
    value.as_str().is_some_and(|text| {
        text.lines().any(|line| {
            parts
                .iter()
                .try_fold(line, |rest, part| {
                    rest.split_once(*part).map(|(_, tail)| tail)
                })
                .is_some()
        })
    })
}

fn tree_contains(dir: &Path, needle: &str) -> io::Result<bool> {
    let mut found = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            found |= tree_contains(&path, needle)?;
        } else if fs::metadata(&path)?.is_file() {
            found |= String::from_utf8_lossy(&fs::read(&path)?).contains(needle);
        }
    }
    Ok(found)
}

fn required_string<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| invalid(format!("missing string field {field}")))
}

fn path_str(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| invalid(format!("path is not UTF-8: {}", path.display())))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
