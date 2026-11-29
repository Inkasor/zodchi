use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use zodchi_flow_engine::journal::{is_run_id, live_pid};

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const ORIGINAL_OTHER: &str = "export const other = 1;\n";
const CHANGED_OTHER: &str = "export const other = 2;\n";
const SMOKE: &str = "node smoke.mjs";
const MATH_CHECK: &str = "node test/math.test.mjs";

pub fn flow_wave_land_moved(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-wave-land-moved";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let mut x = Wave::create(w)?;
            let patch = x.flow.modify_from(OTHER, ORIGINAL_OTHER, CHANGED_OTHER)?;
            x.write(&[("other", FlowWorld::patch(vec![patch], "other is 2"))])?;
            x.reviews("approved")?;
            let plan = x.single_node_plan(w, "other", OTHER, &[SMOKE])?;
            let id = x.start(w, exe, &plan)?;
            let (code, first) = x.wait(w, exe, &id, observations)?;
            w.assertion(
                "the wave finishes".into(),
                code == 0 && first["reconciler"] == "finished",
            )?;
            let first_ref = format!("refs/zodchi/integration/{id}");
            let first_tip = x.git(w, &["rev-parse", &first_ref])?;

            fs::write(x.flow.repo.join("notes.txt"), "moved\n")?;
            x.git(w, &["add", "--", "notes.txt"])?;
            x.git(w, &["commit", "-qm", "move the target during the wave"])?;
            let moved = x.git(w, &["rev-parse", "HEAD"])?;
            let (code, refused) = x.cli(w, exe, &["land", &id])?;
            w.assertion(
                "land refuses a moved target".into(),
                code == 2 && refused["status"] == "refused",
            )?;
            let resume_command = format!("zodchi flow wave resume {id}");
            w.assertion(
                "the refusal names the resume".into(),
                refused["reason"].as_str().is_some_and(|reason| {
                    reason.contains("moved") && reason.contains(&resume_command)
                }),
            )?;
            let head = x.git(w, &["rev-parse", "HEAD"])?;
            w.assertion(
                "the refused landing leaves the branch alone".into(),
                head == moved,
            )?;
            let (code, _) = x.cli(w, exe, &["resume", &id, "--detach"])?;
            w.assertion("the wave resumes onto the new target".into(), code == 0)?;
            let (code, second) = x.wait(w, exe, &id, observations)?;
            let integration = &second["integration"];
            w.assertion(
                "a second integration generation is based on the moved target".into(),
                code == 0
                    && second["reconciler"] == "finished"
                    && integration["generation"] == 2
                    && integration["base"] == moved.as_str(),
            )?;
            let second_ref = format!("{first_ref}-g2");
            let tip = x.git(w, &["rev-parse", &second_ref])?;
            let parent = x.git(w, &["rev-parse", &format!("{tip}^")])?;
            w.assertion(
                "the node was integrated again onto the moved target".into(),
                integration["reference"] == second_ref.as_str() && parent == moved,
            )?;
            let packages = x.runs("code-package")?;
            observe(
                w,
                observations,
                "packageRunsAfterReintegration",
                json!(run_ids(&packages)),
            );
            w.assertion(
                "re-integration starts no new package".into(),
                packages.len() == 1,
            )?;
            let reviews = x.runs("branch-review")?;
            observe(
                w,
                observations,
                "reviewRunsAfterReintegration",
                json!(run_ids(&reviews)),
            );
            w.assertion(
                "the new tip is reviewed again before landing".into(),
                reviews.len() == 2,
            )?;
            let previous = x.git(w, &["rev-parse", &first_ref])?;
            w.assertion(
                "the first generation's ref is left as it was".into(),
                previous == first_tip,
            )?;
            let (code, _) = x.cli(w, exe, &["land", &id])?;
            let head = x.git(w, &["rev-parse", "HEAD"])?;
            w.assertion(
                "the wave lands the reviewed tip by fast-forward".into(),
                code == 0 && head == tip,
            )?;
            let other = x.show(w, "HEAD", OTHER)?;
            let notes = x.show(w, "HEAD", "notes.txt")?;
            w.assertion(
                "the landed tip keeps the target's commit and the node's change".into(),
                other == CHANGED_OTHER && notes == "moved\n",
            )
        },
    )
}

pub fn flow_wave_final_amend(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-wave-final-amend";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let mut x = Wave::create(w)?;
            let math = x.math_patch()?;
            let fix = x.flow.modify_from(OTHER, ORIGINAL_OTHER, CHANGED_OTHER)?;
            x.write(&[
                ("math", math),
                ("fix", FlowWorld::patch(vec![fix], "clamp keeps x in range")),
            ])?;
            x.reviews("changes_requested")?;
            let plan = x.single_node_plan(w, "math", MATH, &[MATH_CHECK])?;
            let id = x.start(w, exe, &plan)?;
            let (code, failed) = x.wait(w, exe, &id, observations)?;
            assert_failed_review(w, code, &failed)?;
            let old_tip = field(&failed["integration"], "tip")?;
            let fix_args = x.node(w, "fix", OTHER, &[])?;
            let (code, _) = x.cli(w, exe, &["amend", &id, "--args", path_arg(&fix_args)?])?;
            w.assertion("fix is recorded".into(), code == 0)?;
            fs::write(&fix_args, "{}")?;
            observe(
                w,
                observations,
                "fixArgsAfterAmend",
                json!(fs::read(&fix_args)?),
            );
            x.flow
                .answer("review", &FlowWorld::review("approved", vec![]))?;
            let (code, _) = x.long_cli(w, exe, &["resume", &id], &[], 240)?;
            w.assertion("fix and final stage succeed".into(), code == 0)?;
            let (_, status) = x.cli(w, exe, &["status", &id, "--json"])?;
            let integration = &status["integration"];
            let tip = field(integration, "tip")?;
            w.assertion("fix advances the integration tip".into(), tip != old_tip)?;
            let first_ref = format!("refs/zodchi/integration/{id}");
            let second_ref = format!("{first_ref}-g2");
            w.assertion(
                "amend starts a numbered generation at the checked tip".into(),
                integration["generation"] == 2
                    && integration["base"] == old_tip
                    && integration["reference"] == second_ref.as_str(),
            )?;
            let previous_tip = x.git(w, &["rev-parse", &first_ref])?;
            w.assertion(
                "the previous generation stays at its checked tip".into(),
                previous_tip == old_tip,
            )?;
            w.assertion(
                "new tip is verified and approved".into(),
                status["final"]["verify"]["verdict"] == "passed"
                    && status["final"]["review"]["verdict"] == "approved",
            )?;
            let packages = x.runs("code-package")?;
            let fix_run = packages
                .iter()
                .find(|run| run["inputs"]["args"]["base"] == old_tip);
            observe(
                w,
                observations,
                "fixPackageBase",
                json!(fix_run.map(|run| {
                    json!({"id": run["id"], "base": run["inputs"]["args"]["base"]})
                })),
            );
            w.assertion(
                "fix package uses the prior integration tip as its base".into(),
                fix_run.is_some(),
            )?;
            let other = x.show(w, tip, OTHER)?;
            w.assertion("approved fix was integrated".into(), other == CHANGED_OTHER)?;
            let (code, _) = x.cli(w, exe, &["land", &id])?;
            w.assertion("reviewed fix can land".into(), code == 0)
        },
    )
}

pub fn flow_wave_final_retry(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-wave-final-retry";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let mut x = Wave::create(w)?;
            x.write(&[("math", x.math_patch()?)])?;
            x.reviews("changes_requested")?;
            let plan = x.single_node_plan(w, "math", MATH, &[MATH_CHECK])?;
            let id = x.start(w, exe, &plan)?;
            let (code, failed) = x.wait(w, exe, &id, observations)?;
            assert_failed_review(w, code, &failed)?;
            let (code, _) = x.cli(w, exe, &["land", &id])?;
            w.assertion("unapproved wave cannot land".into(), code == 2)?;
            let tip = field(&failed["integration"], "tip")?;
            x.flow
                .answer("review", &FlowWorld::review("approved", vec![]))?;
            let (code, _) = x.cli(w, exe, &["retry", &id, "--final"])?;
            w.assertion("retry recorded".into(), code == 0)?;
            let (code, _) = x.long_cli(w, exe, &["resume", &id], &[], 240)?;
            w.assertion("final stage succeeds".into(), code == 0)?;
            let (_, status) = x.cli(w, exe, &["status", &id, "--json"])?;
            w.assertion(
                "same tip is freshly verified and approved".into(),
                status["integration"]["tip"] == tip
                    && status["final"]["verify"]["verdict"] == "passed"
                    && status["final"]["review"]["verdict"] == "approved",
            )?;
            let verifies = x.runs("verify")?;
            let commits: Vec<_> = verifies.iter().map(|run| &run["commit"]).collect();
            observe(w, observations, "verifyCommitsAfterRetry", json!(commits));
            w.assertion(
                "both final attempts verify the tip".into(),
                json!(commits) == json!([tip, tip]),
            )?;
            let reviews = x.runs("branch-review")?;
            observe(
                w,
                observations,
                "reviewRunsAfterRetry",
                json!(run_ids(&reviews)),
            );
            w.assertion("retry starts a distinct review".into(), reviews.len() == 2)?;
            let (code, _) = x.cli(w, exe, &["land", &id])?;
            w.assertion("approved retry can land".into(), code == 0)
        },
    )
}

pub fn flow_wave_integration_cut(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-wave-integration-cut";
    let first = "flow-wave-cut-integration-check";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        first,
        |w, exe, observations| {
            for (index, point) in ["integration check", "integration ref"]
                .into_iter()
                .enumerate()
            {
                if index != 0 {
                    *w = w.next_fixture("flow-wave-cut-integration-ref")?;
                }
                let x = Wave::create(w)?;
                x.write(&[("math", x.math_patch()?)])?;
                x.reviews("approved")?;
                let plan = x.single_node_plan(w, "math", MATH, &[MATH_CHECK])?;
                let (code, cut) = x.long_cli(
                    w,
                    exe,
                    &["run", path_arg(&plan)?],
                    &[("ZODCHI_FLOW_CUT", point)],
                    240,
                )?;
                w.assertion(format!("cut at {point}"), code == 75)?;
                let id = match cut["runId"].as_str().filter(|id| !id.is_empty()) {
                    Some(id) => Some(id.to_owned()),
                    None => x
                        .runs("wave")?
                        .last()
                        .and_then(|run| run["id"].as_str())
                        .map(str::to_owned),
                };
                observe(w, observations, "interruptedWaveId", json!(id));
                w.assertion("the interrupted wave is recorded".into(), id.is_some())?;
                let id = id
                    .filter(|id| is_run_id(id))
                    .ok_or_else(|| io::Error::other("missing or invalid interrupted wave id"))?;
                let events_file = x.flows.join(&id).join("events.jsonl");
                let interrupted = read_journal(&events_file)?;
                let integration_events: Vec<_> = interrupted
                    .iter()
                    .filter(|event| {
                        matches!(
                            event["kind"].as_str(),
                            Some("wave-integrate-intent" | "wave-integrate-done")
                        )
                    })
                    .collect();
                observe(
                    w,
                    observations,
                    "integrationEventsAtCut",
                    json!(integration_events),
                );
                let (code, _) = x.long_cli(w, exe, &["resume", &id], &[], 240)?;
                w.assertion(format!("resume after {point}"), code == 0)?;
                let events = read_journal(&events_file)?;
                let records: Vec<_> = events
                    .iter()
                    .filter(|event| {
                        event["kind"] == "wave-integrate-done" && event["outcome"] == "green"
                    })
                    .collect();
                observe(w, observations, "greenIntegrationRecords", json!(records));
                w.assertion("one integration result".into(), records.len() == 1)?;
                let tip = x.git(w, &["rev-parse", &format!("refs/zodchi/integration/{id}")])?;
                let tree = x.git(w, &["rev-parse", &format!("{tip}^{{tree}}")])?;
                w.assertion(
                    "the published commit is the checked tree".into(),
                    records[0]["commit"] == tip.as_str()
                        && records[0]["receipt"]["tree"] == tree.as_str(),
                )?;
                let parent = x.git(w, &["rev-parse", &format!("{tip}^")])?;
                w.assertion("the candidate was integrated once".into(), parent == x.base)?;
            }
            Ok(())
        },
    )
}

struct Wave {
    flow: FlowWorld,
    base: String,
    flows: PathBuf,
    worker_receipt: Option<PathBuf>,
}

impl Wave {
    fn create(w: &mut World) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let mut wave = Self {
            flow,
            base: String::new(),
            flows: w.zhome.join("flows"),
            worker_receipt: None,
        };
        wave.git(w, &["config", "core.autocrlf", "false"])?;
        let config = wave.flow.repo.join(".zodchi");
        fs::create_dir_all(&config)?;
        fs::write(
            config.join("verify.json"),
            serde_json::to_vec(&json!({"checks": [SMOKE]}))?,
        )?;
        wave.git(w, &["add", "--", ".zodchi/verify.json"])?;
        wave.git(w, &["commit", "-qm", "project verification plan"])?;
        let base = wave.git(w, &["rev-parse", "HEAD"])?;
        wave.base = base;
        Ok(wave)
    }

    fn git(&self, w: &mut World, args: &[&str]) -> io::Result<String> {
        let mut argv = vec!["-C".to_owned(), path_arg(&self.flow.repo)?.to_owned()];
        argv.extend(args.iter().map(|arg| (*arg).to_owned()));
        let date = "2026-01-01T00:00:00Z";
        let overrides = [("GIT_AUTHOR_DATE", date), ("GIT_COMMITTER_DATE", date)];
        let (code, stdout, stderr) = w.command_with_env(
            Path::new("git"),
            &argv,
            &self.flow.repo,
            if args[0] == "commit" { &overrides } else { &[] },
        )?;
        if code != 0 {
            return Err(io::Error::other(format!(
                "git {} failed ({code}): {}",
                args.join(" "),
                stderr.trim(),
            )));
        }
        Ok(stdout.trim().to_owned())
    }

    fn show(&self, w: &mut World, rev: &str, file: &str) -> io::Result<String> {
        let output = self.git(w, &["show", &format!("{rev}:{file}")])?;
        Ok(format!("{output}\n"))
    }

    fn write(&self, answers: &[(&str, Value)]) -> io::Result<()> {
        // The fake picks the first marker that occurs in a prompt.
        let mut entries = Vec::new();
        for (node, answer) in answers {
            entries.push(format!(
                "{}:{}",
                serde_json::to_string(&format!("WAVE-NODE-{node}"))?,
                serde_json::to_string(answer)?,
            ));
        }
        let dir = self.flow.codex.join("fake-flow");
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("write.json"),
            format!(r#"{{"flowByPrompt":{{{}}}}}"#, entries.join(",")),
        )
    }

    fn math_patch(&self) -> io::Result<Value> {
        let change = self.flow.modify_from(MATH, STUB, FIXED)?;
        Ok(FlowWorld::patch(vec![change], "clamp keeps x in range"))
    }

    fn reviews(&self, final_verdict: &str) -> io::Result<()> {
        self.flow
            .answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let findings = if final_verdict == "changes_requested" {
            vec![FlowWorld::finding("F1")]
        } else {
            vec![]
        };
        self.flow
            .answer("review", &FlowWorld::review(final_verdict, findings))
    }

    fn node(&self, w: &World, id: &str, file: &str, checks: &[&str]) -> io::Result<PathBuf> {
        let brief = w.dir.join(format!("brief-{id}.md"));
        fs::write(
            &brief,
            format!("# Brief: {id}\n\nMarker WAVE-NODE-{id}. Change {file} only.\n"),
        )?;
        let args = w.dir.join(format!("args-{id}.json"));
        // Match the fixture's serialized field order as well as its values.
        fs::write(
            &args,
            format!(
                r#"{{"label":{},"brief":{},"repo":{},"files":{},"checks":{},"verify":{}}}"#,
                serde_json::to_string(&format!("wave-{id}"))?,
                serde_json::to_string(&brief)?,
                serde_json::to_string(&self.flow.repo)?,
                serde_json::to_string(&[file])?,
                serde_json::to_string(checks)?,
                serde_json::to_string(&[SMOKE])?,
            ),
        )?;
        Ok(args)
    }

    fn single_node_plan(
        &self,
        w: &World,
        id: &str,
        file: &str,
        checks: &[&str],
    ) -> io::Result<PathBuf> {
        let args = self.node(w, id, file, checks)?;
        let plan = w.dir.join("wave.json");
        let label = w
            .dir
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("missing fixture name"))?;
        fs::write(
            &plan,
            format!(
                r#"{{"label":{},"repo":{},"packages":[{{"id":{},"args":{}}}],"check":{}}}"#,
                serde_json::to_string(label)?,
                serde_json::to_string(&self.flow.repo)?,
                serde_json::to_string(id)?,
                serde_json::to_string(&args)?,
                serde_json::to_string(&[SMOKE])?,
            ),
        )?;
        Ok(plan)
    }

    fn cli(&self, w: &mut World, exe: &Path, args: &[&str]) -> io::Result<(i32, Value)> {
        let (code, stdout, _) = w.command(exe, &wave_argv(args), &self.flow.repo)?;
        Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
    }

    fn long_cli(
        &self,
        w: &mut World,
        exe: &Path,
        args: &[&str],
        overrides: &[(&str, &str)],
        timeout_secs: u64,
    ) -> io::Result<(i32, Value)> {
        // World uses a fixed 120-second deadline. The original long-running
        // wave calls need a per-invocation deadline and the same receipt format.
        let argv = wave_argv(args);
        let cwd = &self.flow.repo;
        let mut entry = json!({
            "program": exe, "argv": argv, "cwd": cwd, "code": null,
            "stdout": null, "stderr": null, "timedOut": false,
        });
        if !overrides.is_empty() {
            entry["env"] = json!(overrides
                .iter()
                .copied()
                .collect::<std::collections::BTreeMap<_, _>>());
        }
        let result = (|| {
            let checkout = w.checkout()?;
            let output = w.out.join(format!("{}.stdout", w.commands.len()));
            let errors = output.with_extension("stderr");
            let mut command = Command::new(exe);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            let mut child = command
                .args(&argv)
                .current_dir(cwd)
                .env("HOME", &w.home)
                .env("USERPROFILE", &w.home)
                .env("CODEX_HOME", &w.codex)
                .env("ZODCHI_HOME", &w.zhome)
                .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
                .env(
                    "ZODCHI_CODEX_BIN",
                    checkout.join("scripts/e2e/fake-codex-flow.mjs"),
                )
                .env("ZODCHI_ROLES", checkout.join("roles"))
                .env_remove("OPENAI_API_KEY")
                .env_remove("ZODCHI_DENYLIST")
                .env_remove("ZODCHI_FLOW_CUT")
                .envs(overrides.iter().copied())
                .stdin(Stdio::null())
                .stdout(File::create(&output)?)
                .stderr(File::create(&errors)?)
                .spawn()?;
            let deadline = Instant::now() + Duration::from_secs(timeout_secs);
            let status = loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= deadline {
                    entry["timedOut"] = json!(true);
                    if let Err(error) = child.kill() {
                        if let Some(status) = child.try_wait()? {
                            entry["timedOut"] = json!(false);
                            break status;
                        }
                        return Err(error);
                    }
                    break child.wait()?;
                }
                thread::sleep(Duration::from_millis(25));
            };
            let code = if entry["timedOut"] == true {
                None
            } else {
                status.code()
            };
            entry["code"] = json!(code);
            let stdout = fs::read(output)?;
            let stderr = fs::read(errors)?;
            entry["stdout"] = json!(String::from_utf8_lossy(&stdout));
            entry["stderr"] = json!(String::from_utf8_lossy(&stderr));
            entry["stdoutBytes"] = json!(stdout);
            entry["stderrBytes"] = json!(stderr);
            if code == Some(-1073741502) {
                return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
            }
            Ok((
                code.unwrap_or(-1),
                serde_json::from_slice(&stdout).unwrap_or(Value::Null),
            ))
        })();
        if let Err(error) = &result {
            entry["error"] = json!(error.to_string());
        }
        w.commands.push(entry);
        result
    }

    fn start(&mut self, w: &mut World, exe: &Path, plan: &Path) -> io::Result<String> {
        let (code, started) = self.cli(w, exe, &["run", path_arg(plan)?, "--detach"])?;
        w.assertion(
            "the wave starts detached".into(),
            code == 0 && started["status"] == "submitted",
        )?;
        let id = field(&started, "runId")?;
        if !is_run_id(id) {
            return Err(io::Error::other("invalid detached wave id"));
        }
        self.worker_receipt = Some(self.flows.join(id).join("worker.json"));
        Ok(id.to_owned())
    }

    fn wait(
        &self,
        w: &mut World,
        exe: &Path,
        id: &str,
        observations: &mut Observations,
    ) -> io::Result<(i32, Value)> {
        let (code, result) =
            self.long_cli(w, exe, &["wait", id, "--timeout-min", "4"], &[], 270)?;
        let nodes = result["nodes"].as_array().into_iter().flatten();
        for node in nodes.clone() {
            if matches!(node["state"].as_str(), Some("failed" | "unknown")) {
                if let Some(run) = node["runId"].as_str().filter(|run| !run.is_empty()) {
                    self.flow.status(w, exe, run, &[])?;
                }
            }
        }
        if code == 3 {
            self.flow.status(w, exe, id, &[])?;
            for node in nodes {
                if matches!(node["state"].as_str(), Some("integrated" | "skipped")) {
                    continue;
                }
                let Some(run) = node["runId"].as_str().filter(|run| !run.is_empty()) else {
                    continue;
                };
                self.flow.status(w, exe, run, &[])?;
                self.dump_unfinished(w, observations, &node["id"], run)?;
            }
        }
        Ok((code, result))
    }

    fn dump_unfinished(
        &self,
        w: &World,
        observations: &mut Observations,
        node: &Value,
        run: &str,
    ) -> io::Result<()> {
        if !is_run_id(run) {
            return Err(io::Error::other("invalid unfinished package id"));
        }
        let dir = self.flows.join(run);
        let tail = read_optional(&dir.join("events.jsonl"))?.map(|text| {
            let mut lines: Vec<_> = text
                .lines()
                .filter(|line| !line.is_empty())
                .rev()
                .take(8)
                .map(str::to_owned)
                .collect();
            lines.reverse();
            lines
        });
        observe(
            w,
            observations,
            "unfinishedNodeEvents",
            json!({"node": node, "tail": tail}),
        );
        let worker = read_optional(&dir.join("worker.json"))?;
        for (file, content) in [
            ("worker.json", worker.clone()),
            (
                "lock/owner.json",
                read_optional(&dir.join("lock/owner.json"))?,
            ),
            (
                "worker-result.json",
                read_optional(&dir.join("worker-result.json"))?,
            ),
            ("result.json", read_optional(&dir.join("result.json"))?),
        ] {
            observe(
                w,
                observations,
                "unfinishedNodeFile",
                json!({
                    "node": node, "file": file, "text": content.as_deref().map(str::trim),
                }),
            );
        }
        #[cfg(not(windows))]
        if let Some(pid) = worker
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .and_then(|receipt| receipt["pid"].as_u64())
            .filter(|pid| *pid != 0)
        {
            let process = Command::new("ps")
                .args([
                    "-o",
                    "pid=,ppid=,stat=,lstart=,command=",
                    "-p",
                    &pid.to_string(),
                ])
                .output()?;
            let text = String::from_utf8_lossy(&process.stdout);
            observe(
                w,
                observations,
                "unfinishedNodeProcess",
                json!({
                    "node": node, "code": process.status.code(), "text": text.trim(),
                }),
            );
        }
        Ok(())
    }

    fn runs(&self, workflow: &str) -> io::Result<Vec<Value>> {
        let entries = match fs::read_dir(&self.flows) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error),
        };
        let mut entries = entries.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        let mut runs = Vec::new();
        for entry in entries {
            let Some(text) = read_optional(&entry.path().join("run.json"))? else {
                continue;
            };
            let mut run: Value = serde_json::from_str(&text)?;
            if run["workflow"] == workflow {
                let name = entry.file_name();
                let fields = run
                    .as_object_mut()
                    .ok_or_else(|| io::Error::other("run is not an object"))?;
                fields
                    .entry("id")
                    .or_insert_with(|| json!(name.to_string_lossy()));
                runs.push(run);
            }
        }
        Ok(runs)
    }
}

impl Drop for Wave {
    fn drop(&mut self) {
        let Some(path) = &self.worker_receipt else {
            return;
        };
        let Ok(Some(text)) = read_optional(path) else {
            return;
        };
        let Ok(receipt) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let Some(pid) = live_pid(&receipt) else {
            return;
        };
        let pid = pid.to_string();
        #[cfg(windows)]
        let (program, args) = (
            std::env::var_os("SystemRoot")
                .map(|root| PathBuf::from(root).join("System32/taskkill.exe"))
                .unwrap_or_else(|| PathBuf::from("taskkill.exe")),
            ["/pid", pid.as_str(), "/f"],
        );
        #[cfg(not(windows))]
        let (program, args) = ("kill", ["-TERM", pid.as_str()]);
        let mut command = Command::new(program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        // As in the original cleanup, the worker can exit before the signal arrives.
        let _ = command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn wave_argv(args: &[&str]) -> Vec<String> {
    ["flow", "wave"]
        .into_iter()
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect()
}

fn path_arg(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other(format!("non-UTF-8 fixture path: {}", path.display())))
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| io::Error::other(format!("missing or invalid {key}")))
}

fn assert_failed_review(w: &mut World, code: i32, result: &Value) -> io::Result<()> {
    w.assertion(
        "final review escalates".into(),
        code == 2 && result["final"]["review"]["verdict"] == "changes_requested",
    )
}

fn run_ids(runs: &[Value]) -> Vec<&Value> {
    runs.iter().map(|run| &run["id"]).collect()
}

fn read_optional(file: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_journal(file: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(file)?
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}
