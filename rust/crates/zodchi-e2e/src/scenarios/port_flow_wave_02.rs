use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{real_path, selected_codex_fixture, World},
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use zodchi_flow_engine::journal::{is_run_id, live_pid};

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const SMOKE_CHECK: &str = "node smoke.mjs";
const MATH_CHECK: &str = "node test/math.test.mjs";
const RETRY_REASON: &str = "the finding is addressed by the brief";

pub fn flow_wave_empty(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-wave-empty";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut cleanup = ReconcilerCleanup::default();
        let mut wave = Wave::create(w, exe, observations, None)?;
        let plan = wave.w.dir.join("wave-empty.json");
        write_json(
            &plan,
            &json!({"label":"empty", "repo":wave.flow.repo, "packages":[]}),
        )?;
        let (code, started) = wave.command(&["run", path_text(&plan)?, "--detach"])?;
        let run_id = started["runId"].as_str().filter(|id| !id.is_empty());
        if let Some(run_id) = run_id.filter(|id| is_run_id(id)) {
            cleanup.watch(&wave, run_id)?;
        }
        wave.check("empty wave starts", code == 0)?;
        wave.check("the wave has a durable id", run_id.is_some())?;
        let run_id = run_id.ok_or_else(|| io::Error::other("missing wave id"))?;
        let (code, _) = wave.command(&["wait", run_id, "--timeout-min", "0.5"])?;
        wave.check("waiting for a finished wave succeeds", code == 0)?;
        let (code, status) = wave.command(&["status", run_id, "--json"])?;
        wave.check("finished wave remains observable", code == 0)?;
        wave.check(
            "finished empty wave has no frontier",
            status["frontier"] == json!([]),
        )
    })
}

pub fn flow_wave_resume(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-wave-resume";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut cleanup = ReconcilerCleanup::default();
        resume_after_launch(
            &mut Wave::create(w, exe, observations, Some(SMOKE_CHECK))?,
            &mut cleanup,
        )?;
        *w = w.next_fixture("flow-wave-resume-intent")?;
        resume_after_intent(
            &mut Wave::create(w, exe, observations, Some(SMOKE_CHECK))?,
            &mut cleanup,
        )
    })
}

fn resume_after_launch(wave: &mut Wave<'_>, cleanup: &mut ReconcilerCleanup) -> io::Result<()> {
    wave.answer_math_write()?;
    wave.flow.answer("review 1", &approved())?;
    wave.flow.answer("review", &approved())?;
    let math = wave.node("math", MATH, MATH_CHECK, None)?;
    let plan = wave.plan(vec![math], SMOKE_CHECK)?;

    let code = wave.cut(&plan, "wave launch run")?;
    wave.check("the reconciler is cut after the launch", code == 75)?;
    let packages = wave.packages()?;
    wave.observe("packagesAfterLaunchCut", json!(packages));
    wave.check(
        "the package was launched before the cut",
        !packages.is_empty(),
    )?;
    let launched = &packages[0];
    let launched_id = run_id(&launched["id"])?;
    let waves: Vec<_> = wave
        .flow_entries()?
        .into_iter()
        .filter(|id| id != launched_id)
        .collect();
    wave.observe("waveJournalsAfterLaunchCut", json!(waves));
    wave.check("one wave journal", waves.len() == 1)?;
    let id = &waves[0];
    cleanup.watch(wave, id)?;

    let journal = wave.events(id)?;
    let intents = event_rows(
        &journal,
        "wave-launch-intent",
        &["node", "attempt", "label"],
    );
    wave.observe("launchIntentsBeforeResume", json!(intents));
    wave.check(
        "the intent's label is the package's label",
        intents == vec![json!(["math", 1, launched["label"]])],
    )?;
    let links = event_rows(&wave.events(id)?, "wave-launch-run", &["runId"]);
    wave.observe("launchLinksBeforeResume", json!(links));
    wave.check("the run was not linked before the cut", links.is_empty())?;

    wave.resume(id)?;
    let (code, waited) = wave.wait(id, 4)?;
    wave.check(
        "the resumed reconciler links the launched package and finishes",
        code == 0
            && node_states(&waited)["math"] == "integrated"
            && waited["nodes"][0]["runId"] == launched_id,
    )?;
    let packages = field_rows(&wave.packages()?, &["id"]);
    wave.observe("packageIdsAfterResume", json!(packages));
    wave.check(
        "no second package run",
        packages == vec![json!([launched_id])],
    )?;
    let links = event_rows(&wave.events(id)?, "wave-launch-run", &["runId"]);
    wave.observe("launchLinksAfterResume", json!(links));
    wave.check(
        "the run is linked once",
        links == vec![json!([launched_id])],
    )
}

fn resume_after_intent(wave: &mut Wave<'_>, cleanup: &mut ReconcilerCleanup) -> io::Result<()> {
    wave.answer_math_write()?;
    wave.flow.answer("review 1", &approved())?;
    let math = wave.node("math", MATH, MATH_CHECK, None)?;
    let plan = wave.plan(vec![math], SMOKE_CHECK)?;

    let code = wave.cut(&plan, "wave launch intent")?;
    let packages = wave.packages()?;
    wave.observe("packagesAfterIntentCut", json!(packages));
    wave.check(
        "the reconciler is cut after the intent, before any package",
        code == 75 && packages.is_empty(),
    )?;
    let entries = wave.flow_entries()?;
    wave.observe("waveJournalsAfterIntentCut", json!(entries));
    let id = entries
        .first()
        .ok_or_else(|| io::Error::other("missing wave journal after intent cut"))?;
    cleanup.watch(wave, id)?;

    wave.resume(id)?;
    let (code, unknown) = wave.wait(id, 2)?;
    wave.check(
        "an intent without a run is an unknown outcome for the owner",
        code == 2
            && field_rows(rows(&unknown["escalations"]), &["node", "kind"])
                == vec![json!(["math", "unknown"])],
    )?;
    let escalation = &unknown["escalations"][0];
    wave.check(
        "the escalation names the launch key",
        contains(&escalation["question"], &format!("({id}, math, 1)")),
    )?;
    wave.check(
        "the escalation suggests retrying or skipping the node",
        escalation["reply"] == owner_commands(id),
    )?;
    let packages = wave.packages()?;
    let steps = wave.flow.steps()?;
    wave.observe(
        "packagesAndTurnsAfterIntentResume",
        json!({"packages":packages, "steps":steps}),
    );
    wave.check(
        "no package and no model call after the cut",
        packages.is_empty() && steps.is_empty(),
    )
}

pub fn flow_wave_rework(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-wave-rework";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut cleanup = ReconcilerCleanup::default();
        let mut wave = Wave::create(w, exe, observations, Some(MATH_CHECK))?;
        let fixed = wave.math_patch(FIXED, "clamp fixed after the red integration")?;
        let wrong = wave.math_patch(
            "export const clamp = (x, lo, hi) => lo;\n",
            "clamp returns lo",
        )?;
        // The rework prompt also includes the frozen node brief. Its marker must win.
        wave.answer_by_marker(
            "write",
            [
                ("Rework after a red integration", fixed),
                ("WAVE-NODE-math", wrong),
            ],
        )?;
        wave.flow.answer("review 1", &approved())?;
        wave.flow.answer("review", &approved())?;
        let math = wave.node("math", MATH, SMOKE_CHECK, None)?;
        let plan = wave.plan(vec![math], MATH_CHECK)?;
        let id = wave.start(&plan, &mut cleanup)?;
        let (code, waited) = wave.wait(&id, 4)?;
        wave.check(
            "the node integrates on its second attempt",
            code == 0
                && waited["reconciler"] == "finished"
                && node_states(&waited) == json!({"math":"integrated"}),
        )?;
        wave.check(
            "the rework is charged to the node's work budget",
            field_rows(rows(&waited["nodes"]), &["attempts", "workUsed"]) == vec![json!([2, 1])],
        )?;
        let done: Vec<_> = wave
            .events(&id)?
            .into_iter()
            .filter(|event| event["kind"] == "wave-integrate-done")
            .collect();
        wave.observe(
            "integrationResults",
            json!(field_rows(&done, &["attempt", "outcome", "checks"])),
        );
        wave.check(
            "the first integration is red, the rework green",
            field_rows(&done, &["attempt", "outcome"])
                == vec![json!([1, "red"]), json!([2, "green"])],
        )?;
        let red_check = &done[0]["checks"][0];
        wave.check(
            "the red record names the failing check",
            red_check["command"] == MATH_CHECK
                && red_check["exitCode"].as_i64().is_some_and(|code| code != 0),
        )?;

        let mut packages = wave.packages()?;
        packages.sort_by(|p, q| p["label"].as_str().cmp(&q["label"].as_str()));
        wave.observe("packagesByAttemptLabel", json!(packages));
        let attempts: Vec<_> = packages
            .iter()
            .map(|run| {
                run["label"]
                    .as_str()
                    .and_then(|label| label.split('-').nth(2))
            })
            .collect();
        wave.check(
            "the attempts have their own labels",
            attempts == [Some("a1"), Some("a2")],
        )?;
        let rework = &packages[1];
        let brief = wave.read_brief(rework)?;
        wave.observe("reworkBrief", json!(brief));
        wave.check(
            "the rework brief carries the frozen brief and the failing check output",
            brief.contains("WAVE-NODE-math")
                && brief.contains(MATH_CHECK)
                && brief.contains("clamp is wrong"),
        )?;
        let reference = format!("refs/zodchi/integration/{id}");
        let parent = git(&wave.flow.repo, &["rev-parse", &format!("{reference}^")])?;
        wave.observe(
            "integrationParent",
            json!({"base":wave.flow.base, "parent":parent}),
        );
        wave.check(
            "the red integration left the ref unmoved: the rework started from the same tip",
            rework["base"] == wave.flow.base.as_str() && parent == wave.flow.base,
        )?;
        let math_at_tip = git(&wave.flow.repo, &["show", &format!("{reference}:{MATH}")])? + "\n";
        wave.observe("mathAtIntegrationTip", json!(math_at_tip));
        wave.check(
            "the integrated tip has the corrected clamp",
            math_at_tip == FIXED,
        )?;
        let (code, _) = wave.command(&["land", &id])?;
        wave.check("the reworked wave lands", code == 0)
    })
}

pub fn flow_wave_skip_retry(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-wave-skip-retry";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let mut cleanup = ReconcilerCleanup::default();
        let mut wave = Wave::create(w, exe, observations, Some(SMOKE_CHECK))?;
        let math = wave.math_patch(FIXED, "clamp keeps x in range")?;
        let other = FlowWorld::patch(
            vec![wave.flow.modify_from(
                OTHER,
                "export const other = 1;\n",
                "export const other = 2;\n",
            )?],
            "other is 2",
        );
        wave.answer_by_marker(
            "write",
            [("WAVE-NODE-math", math), ("WAVE-NODE-other", other)],
        )?;
        wave.answer_by_marker(
            "review 1",
            [
                (
                    "WAVE-NODE-math",
                    FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
                ),
                ("WAVE-NODE-other", approved()),
            ],
        )?;
        wave.flow.answer("review", &approved())?;
        let math = wave.node("math", MATH, MATH_CHECK, Some(1))?;
        let other = wave.node("other", OTHER, SMOKE_CHECK, None)?;
        let mut leaf = wave.node("leaf", "smoke.mjs", SMOKE_CHECK, None)?;
        leaf["after"] = json!(["math"]);
        let plan = wave.plan(vec![math, other, leaf], SMOKE_CHECK)?;
        let id = wave.start(&plan, &mut cleanup)?;
        let (code, _) = wave.wait(&id, 4)?;
        wave.check("wait returns 2 for the escalated wave", code == 2)?;
        let quiet = wave.wait_until_escalated(&id)?;
        wave.check(
            "the independent node integrated before the stop",
            node_states(&quiet)
                == json!({"math":"waiting", "other":"integrated", "leaf":"pending"}),
        )?;
        let escalation = &quiet["escalations"][0];
        let package = run_id(&escalation["runId"])?.to_owned();
        wave.check(
            "one escalation carries the round limit question and package reply command",
            rows(&quiet["escalations"]).len() == 1
                && escalation["node"] == "math"
                && escalation["kind"] == "review round limit"
                && contains(&escalation["question"], "F1")
                && contains(&escalation["question"], "expert")
                && escalation["reply"] == format!("zodchi flow reply {package} --file <text>"),
        )?;
        let (code, status) = wave.flow.status(wave.w, exe, &package, &[])?;
        let status = status.unwrap_or(Value::Null);
        wave.check(
            "the package reports the reason and expert answer form",
            code == 0
                && status["reason"] == "review round limit"
                && contains(
                    &status["answerForm"]["template"],
                    "model: <provider model effort>",
                )
                && contains(
                    &status["answerForm"]["template"],
                    "direction: <one sentence>",
                ),
        )?;
        let escalated = wave
            .events(&id)?
            .iter()
            .any(|event| event["kind"] == "wave-escalated");
        wave.observe("escalatedStopInJournal", json!(escalated));
        wave.check("the stop is journaled", escalated)?;

        let (code, closed) = wave.flow.command(
            wave.w,
            exe,
            &[
                "close".into(),
                package.clone(),
                "--reason".into(),
                "Stop this attempt".into(),
            ],
            &[],
        )?;
        wave.check(
            "the owner closes the waiting package",
            code == 0 && closed.unwrap_or(Value::Null)["status"] == "closed",
        )?;
        let (code, failed) = wave.command(&["status", &id, "--json"])?;
        wave.check(
            "closure fails the node and blocks its leaf",
            code == 0
                && node_states(&failed)
                    == json!({"math":"failed", "other":"integrated", "leaf":"blocked-by"})
                && failed["nodes"][2]["cause"] == "math"
                && field_rows(
                    rows(&failed["escalations"]),
                    &["node", "kind", "cause", "reply"],
                ) == vec![json!([
                    "math",
                    "failed",
                    "package closed",
                    owner_commands(&id)
                ])],
        )?;

        let (code, refused) = wave.command(&["retry", &id, "other", "--reason", "not failed"])?;
        wave.check(
            "an integrated node cannot be retried",
            code == 2 && refused["status"] == "refused",
        )?;
        let (code, _) = wave.command(&["skip", &id, "other", "--reason", "integrated"])?;
        wave.check("an integrated node cannot be skipped", code == 2)?;
        let (code, skipped) =
            wave.command(&["skip", &id, "leaf", "--reason", "not needed in this wave"])?;
        wave.check(
            "the owner skips the blocked leaf",
            code == 0 && node_states(&skipped)["leaf"] == "skipped",
        )?;
        wave.answer_by_marker("review 1", [("WAVE-NODE-math", approved())])?;
        let (code, retried) = wave.command(&["retry", &id, "math", "--reason", RETRY_REASON])?;
        wave.check(
            "the owner retries the failed node",
            code == 0
                && node_states(&retried)["math"] == "rework"
                && retried["next"] == format!("zodchi flow wave resume {id} --detach"),
        )?;
        wave.resume(&id)?;
        let (code, waited) = wave.wait(&id, 4)?;
        wave.check(
            "the wave finishes after the owner's decisions",
            code == 0 && waited["reconciler"] == "finished",
        )?;
        wave.check(
            "the retried node integrates; the skipped one stays out",
            node_states(&waited)
                == json!({"math":"integrated", "other":"integrated", "leaf":"skipped"}),
        )?;
        wave.check(
            "the retry is charged, never reset",
            field_rows(rows(&waited["nodes"]), &["id", "attempts", "workUsed"])
                == vec![
                    json!(["math", 2, 1]),
                    json!(["other", 1, 0]),
                    json!(["leaf", 0, 0]),
                ],
        )?;
        let packages = wave.packages()?;
        wave.observe("packagesAfterRetry", json!(packages));
        wave.check(
            "two attempts of math and one of other; the skipped leaf never starts",
            packages.len() == 3,
        )?;
        let retry = wave
            .packages()?
            .into_iter()
            .find(|run| contains(&run["label"], "-math-a2-"));
        let brief = retry.as_ref().map(|run| wave.read_brief(run)).transpose()?;
        wave.observe("retryBrief", json!(brief));
        wave.check(
            "the retry's brief carries the owner's reason",
            brief.is_some_and(|text| text.contains(RETRY_REASON)),
        )
    })
}

struct Wave<'a> {
    w: &'a mut World,
    exe: &'a Path,
    observations: &'a mut Observations,
    flow: FlowWorld,
}

impl<'a> Wave<'a> {
    fn create(
        w: &'a mut World,
        exe: &'a Path,
        observations: &'a mut Observations,
        project_check: Option<&str>,
    ) -> io::Result<Self> {
        let mut flow = FlowWorld::create(w)?;
        if let Some(check) = project_check {
            git(&flow.repo, &["config", "core.autocrlf", "false"])?;
            fs::create_dir_all(flow.repo.join(".zodchi"))?;
            write_json(
                &flow.repo.join(".zodchi/verify.json"),
                &json!({"checks":[check]}),
            )?;
            git(&flow.repo, &["add", "--", ".zodchi/verify.json"])?;
            fixture_commit(&flow.repo, &["-qm", "project verification plan"])?;
            flow.base = git(&flow.repo, &["rev-parse", "HEAD"])?;
        }
        Ok(Self {
            w,
            exe,
            observations,
            flow,
        })
    }

    fn node(&self, id: &str, file: &str, check: &str, rounds: Option<u32>) -> io::Result<Value> {
        let brief = self.w.dir.join(format!("brief-{id}.md"));
        fs::write(
            &brief,
            format!("# Brief: {id}\n\nMarker WAVE-NODE-{id}. Change {file} only.\n"),
        )?;
        let args = self.w.dir.join(format!("args-{id}.json"));
        let mut value = json!({
            "label":format!("wave-{id}"), "brief":brief, "repo":self.flow.repo,
            "files":[file], "checks":[check], "verify":[SMOKE_CHECK],
        });
        if let Some(rounds) = rounds {
            value["rounds"] = json!(rounds);
        }
        write_json(&args, &value)?;
        Ok(json!({"id":id, "args":args}))
    }

    fn plan(&self, packages: Vec<Value>, check: &str) -> io::Result<PathBuf> {
        let plan = self.w.dir.join("wave.json");
        let label = self
            .w
            .dir
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| io::Error::other("missing wave fixture name"))?;
        write_json(
            &plan,
            &json!({"label":label, "repo":self.flow.repo, "packages":packages, "check":[check]}),
        )?;
        Ok(plan)
    }

    fn math_patch(&self, content: &str, summary: &str) -> io::Result<Value> {
        Ok(FlowWorld::patch(
            vec![self.flow.modify_from(MATH, STUB, content)?],
            summary,
        ))
    }

    fn answer_math_write(&self) -> io::Result<()> {
        self.answer_by_marker(
            "write",
            [(
                "WAVE-NODE-math",
                self.math_patch(FIXED, "clamp keeps x in range")?,
            )],
        )
    }

    fn answer_by_marker(
        &self,
        step: &str,
        answers: impl IntoIterator<Item = (&'static str, Value)>,
    ) -> io::Result<()> {
        let answers: serde_json::Map<_, _> = answers
            .into_iter()
            .map(|(marker, answer)| (marker.to_owned(), answer))
            .collect();
        self.flow.answer(step, &json!({"flowByPrompt":answers}))
    }

    fn command(&mut self, args: &[&str]) -> io::Result<(i32, Value)> {
        let argv: Vec<_> = std::iter::once("wave")
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        let (code, value) = self.flow.command(self.w, self.exe, &argv, &[])?;
        Ok((code, value.unwrap_or(Value::Null)))
    }

    fn start(&mut self, plan: &Path, cleanup: &mut ReconcilerCleanup) -> io::Result<String> {
        let (code, submitted) = self.command(&["run", path_text(plan)?, "--detach"])?;
        if let Some(id) = submitted["runId"].as_str().filter(|id| is_run_id(id)) {
            cleanup.watch(self, id)?;
        }
        self.check(
            "the wave starts detached",
            code == 0 && submitted["status"] == "submitted",
        )?;
        Ok(run_id(&submitted["runId"])?.to_owned())
    }

    fn cut(&mut self, plan: &Path, point: &str) -> io::Result<i32> {
        let (code, _) = self.flow.command(
            self.w,
            self.exe,
            &["wave".into(), "run".into(), path_text(plan)?.into()],
            &[("ZODCHI_FLOW_CUT", point)],
        )?;
        Ok(code)
    }

    fn resume(&mut self, id: &str) -> io::Result<()> {
        let (code, _) = self.command(&["resume", id, "--detach"])?;
        self.check("the wave resumes detached", code == 0)
    }

    fn wait(&mut self, id: &str, minutes: u64) -> io::Result<(i32, Value)> {
        let (code, result) = wave_wait_command(self.w, self.exe, &self.flow.repo, id, minutes)?;
        for node in rows(&result["nodes"]) {
            if matches!(node["state"].as_str(), Some("failed" | "unknown")) {
                if let Some(id) = node["runId"].as_str().filter(|id| !id.is_empty()) {
                    self.flow.status(self.w, self.exe, id, &[])?;
                }
            }
        }
        if code == 3 {
            self.dump_unfinished(id, &result)?;
        }
        Ok((code, result))
    }

    fn dump_unfinished(&mut self, id: &str, result: &Value) -> io::Result<()> {
        self.flow.status(self.w, self.exe, id, &[])?;
        for node in rows(&result["nodes"]) {
            if matches!(node["state"].as_str(), Some("integrated" | "skipped")) {
                continue;
            }
            let Some(id) = node["runId"].as_str().filter(|id| !id.is_empty()) else {
                continue;
            };
            let dir = self.run_dir(id)?;
            self.flow.status(self.w, self.exe, id, &[])?;
            let tail = optional_text(&dir.join("events.jsonl"))?.map(|text| {
                let mut lines: Vec<_> = text
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect();
                lines.drain(..lines.len().saturating_sub(8));
                lines
            });
            let worker = optional_text(&dir.join("worker.json"))?;
            let diagnostic = json!({
                "node":node["id"], "runId":id, "eventsTail":tail, "worker":worker,
                "lockOwner":optional_text(&dir.join("lock/owner.json"))?,
                "workerResult":optional_text(&dir.join("worker-result.json"))?,
                "result":optional_text(&dir.join("result.json"))?,
            });
            #[cfg(unix)]
            let diagnostic = {
                let mut diagnostic = diagnostic;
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
                        .current_dir(&self.flow.repo)
                        .output()?;
                    diagnostic["workerProcess"] = json!({"code":process.status.code(), "output":String::from_utf8_lossy(&process.stdout).trim()});
                }
                diagnostic
            };
            self.observe("unfinishedNodeOnTimeout", diagnostic);
        }
        Ok(())
    }

    fn wait_until_escalated(&mut self, id: &str) -> io::Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let (_, result) = self.command(&["status", id, "--json"])?;
            if result["reconciler"] == "escalated" {
                return Ok(result);
            }
            if Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for the reconciler to stop as escalated",
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn flow_entries(&self) -> io::Result<Vec<String>> {
        let entries = match fs::read_dir(self.w.zhome.join("flows")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error),
        };
        let mut names = Vec::new();
        for entry in entries {
            names.push(
                entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| io::Error::other("non-UTF-8 flow journal name"))?,
            );
        }
        names.sort();
        Ok(names)
    }

    fn run_dir(&self, id: &str) -> io::Result<PathBuf> {
        if !is_run_id(id) {
            return Err(io::Error::other(format!("invalid fixture run id {id:?}")));
        }
        Ok(self.w.zhome.join("flows").join(id))
    }

    fn packages(&self) -> io::Result<Vec<Value>> {
        let mut packages = Vec::new();
        for id in self.flow_entries()? {
            let Some(text) = optional_text(&self.run_dir(&id)?.join("run.json"))? else {
                continue;
            };
            let run: Value = serde_json::from_str(&text)?;
            if run["workflow"] == "code-package" {
                packages.push(json!({
                    "id":id, "label":run["inputs"]["args"]["label"],
                    "base":run["base"], "brief":run["inputs"]["brief"],
                }));
            }
        }
        Ok(packages)
    }

    fn read_brief(&self, package: &Value) -> io::Result<String> {
        let brief = package["brief"]
            .as_str()
            .ok_or_else(|| io::Error::other("package is missing its frozen brief path"))?;
        let path = real_path(&self.w.dir.join(brief))?;
        if !path.starts_with(&self.w.dir) {
            return Err(io::Error::other("package brief is outside its fixture"));
        }
        fs::read_to_string(path)
    }

    fn events(&self, id: &str) -> io::Result<Vec<Value>> {
        let path = self.run_dir(id)?.join("events.jsonl");
        fs::metadata(&path)?;
        FlowWorld::journal(&path)
    }

    fn check(&mut self, name: &str, passed: bool) -> io::Result<()> {
        // The raw assertion names use the same prefix as the Node recorder.
        self.w.assertion(
            name.split_once(": ")
                .map_or(name, |(prefix, _)| prefix)
                .into(),
            passed,
        )
    }

    fn observe(&mut self, name: &str, value: Value) {
        observe(self.w, self.observations, name, value);
    }
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other(format!("non-UTF-8 fixture path {}", path.display())))
}

fn run_id(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .filter(|id| is_run_id(id))
        .ok_or_else(|| io::Error::other("missing valid fixture run id"))
}

fn optional_text(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn approved() -> Value {
    FlowWorld::review("approved", vec![])
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn field_rows(items: &[Value], fields: &[&str]) -> Vec<Value> {
    items
        .iter()
        .map(|item| {
            fields
                .iter()
                .map(|field| item[*field].clone())
                .collect::<Value>()
        })
        .collect()
}

fn event_rows(events: &[Value], kind: &str, fields: &[&str]) -> Vec<Value> {
    let matching: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == kind)
        .cloned()
        .collect();
    field_rows(&matching, fields)
}

fn node_states(result: &Value) -> Value {
    Value::Object(
        rows(&result["nodes"])
            .iter()
            .map(|node| {
                let id = node["id"].as_str().unwrap_or("undefined");
                (id.to_owned(), node["state"].clone())
            })
            .collect(),
    )
}

fn contains(value: &Value, text: &str) -> bool {
    value.as_str().is_some_and(|actual| actual.contains(text))
}

fn owner_commands(id: &str) -> String {
    format!("zodchi flow wave retry {id} math --reason <text> or zodchi flow wave skip {id} math --reason <text>")
}

// World::command has a fixed two-minute deadline. Wave waits need the
// original outer deadline, including its 30-second margin over the CLI limit.
fn wave_wait_command(
    w: &mut World,
    exe: &Path,
    repo: &Path,
    id: &str,
    minutes: u64,
) -> io::Result<(i32, Value)> {
    let limit = minutes.to_string();
    let argv = ["flow", "wave", "wait", id, "--timeout-min", &limit];
    let mut entry = json!({
        "program":exe, "argv":argv, "cwd":repo, "code":null,
        "stdout":null, "stderr":null, "timedOut":false,
    });
    let result = (|| -> io::Result<(i32, Value)> {
        let checkout = w.checkout()?;
        let stdout = w.dir.join(format!("wave-wait-{}.stdout", w.commands.len()));
        let stderr = stdout.with_extension("stderr");
        let mut command = hidden_command(exe);
        let mut child = command
            .args(argv)
            .current_dir(repo)
            .env("HOME", &w.home)
            .env("USERPROFILE", &w.home)
            .env("ZODCHI_HOME", &w.zhome)
            .env("CODEX_HOME", &w.codex)
            .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
            .env("ZODCHI_CODEX_BIN", selected_codex_fixture(true)?)
            .env("ZODCHI_ROLES", checkout.join("roles"))
            .env_remove("OPENAI_API_KEY")
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("ZODCHI_FLOW_CUT")
            .stdin(Stdio::null())
            .stdout(fs::File::create(&stdout)?)
            .stderr(fs::File::create(&stderr)?)
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(minutes * 60 + 30);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                entry["timedOut"] = json!(true);
                child.kill()?;
                break child.wait()?;
            }
            thread::sleep(Duration::from_millis(25));
        };
        entry["code"] = json!(status.code());
        let stdout = fs::read(&stdout)?;
        let stderr = fs::read(&stderr)?;
        entry["stdoutBytes"] = json!(stdout);
        entry["stderrBytes"] = json!(stderr);
        entry["stdout"] = json!(String::from_utf8_lossy(&stdout));
        entry["stderr"] = json!(String::from_utf8_lossy(&stderr));
        let code = status.code().unwrap_or(-1);
        if code == -1073741502 {
            return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
        }
        if entry["timedOut"] == true {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "wave wait process timed out",
            ));
        }
        Ok((code, serde_json::from_slice(&stdout).unwrap_or(Value::Null)))
    })();
    if let Err(error) = &result {
        entry["error"] = json!(error.to_string());
    }
    w.commands.push(entry);
    result
}

fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let command = Command::new(program);
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        let mut command = command;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        command
    };
    command
}

#[derive(Default)]
struct ReconcilerCleanup(Vec<PathBuf>);

impl ReconcilerCleanup {
    fn watch(&mut self, wave: &Wave<'_>, id: &str) -> io::Result<()> {
        self.0.push(wave.run_dir(id)?.join("worker.json"));
        Ok(())
    }
}

impl Drop for ReconcilerCleanup {
    fn drop(&mut self) {
        for receipt in self.0.iter().rev() {
            if let Err(error) = stop_reconciler(receipt) {
                eprintln!("wave cleanup {}: {error}", receipt.display());
            }
        }
    }
}

fn stop_reconciler(path: &Path) -> io::Result<()> {
    let Some(text) = optional_text(path)? else {
        return Ok(());
    };
    let receipt: Value = serde_json::from_str(&text)?;
    let Some(pid) = live_pid(&receipt) else {
        return Ok(());
    };
    let pid_arg = pid.to_string();
    let (program, args) = if cfg!(windows) {
        ("taskkill", ["/F", "/PID", pid_arg.as_str()])
    } else {
        ("kill", ["-TERM", "--", pid_arg.as_str()])
    };
    let output = hidden_command(program).args(args).output()?;
    if !output.status.success() && live_pid(&receipt).is_some() {
        return Err(io::Error::other(format!(
            "{program} failed for worker {pid}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}
