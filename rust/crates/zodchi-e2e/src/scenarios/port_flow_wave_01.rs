use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{selected_codex_fixture, World},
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
use zodchi_flow_engine::journal::live_pid;

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const SMOKE: &str = "smoke.mjs";
const MATH_CHECK: &str = "node test/math.test.mjs";
const SMOKE_CHECK: &str = "node smoke.mjs";
const OTHER_BEFORE: &str = "export const other = 1;\n";
const OTHER_AFTER: &str = "export const other = 2;\n";
const PATCH_SUMMARY: &str = "clamp keeps x in range";
const POLL: Duration = Duration::from_millis(25);

struct Wave {
    flow: FlowWorld,
    dir: PathBuf,
    flows: PathBuf,
    base: String,
}

impl Wave {
    fn create(w: &mut World) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        git(&flow.repo, &["config", "core.autocrlf", "false"])?;
        fs::create_dir_all(flow.repo.join(".zodchi"))?;
        fs::write(
            flow.repo.join(".zodchi/verify.json"),
            serde_json::to_vec(&json!({"checks": [SMOKE_CHECK]}))?,
        )?;
        git(&flow.repo, &["add", "--", ".zodchi/verify.json"])?;
        fixture_commit(&flow.repo, &["-qm", "project verification plan"])?;
        let base = git(&flow.repo, &["rev-parse", "HEAD"])?;
        Ok(Self {
            flow,
            dir: w.dir.clone(),
            flows: w.zhome.join("flows"),
            base,
        })
    }

    fn node(
        &self,
        id: &str,
        file: &str,
        check: &str,
        after: &[&str],
        rounds: Option<u32>,
    ) -> io::Result<Value> {
        let brief = self.dir.join(format!("brief-{id}.md"));
        fs::write(
            &brief,
            format!("# Brief: {id}\n\nMarker WAVE-NODE-{id}. Change {file} only.\n"),
        )?;
        let args = self.dir.join(format!("args-{id}.json"));
        let mut spec = json!({
            "label": format!("wave-{id}"), "brief": brief, "repo": self.flow.repo,
            "files": [file], "checks": [check], "verify": [SMOKE_CHECK],
        });
        if let Some(rounds) = rounds {
            spec["rounds"] = json!(rounds);
        }
        fs::write(&args, serde_json::to_vec(&spec)?)?;
        let mut node = json!({"id": id, "args": args});
        if !after.is_empty() {
            node["after"] = json!(after);
        }
        Ok(node)
    }

    fn plan(
        &self,
        label: &str,
        packages: Vec<Value>,
        max_parallel: Option<u32>,
    ) -> io::Result<PathBuf> {
        let mut plan = json!({
            "label": label, "repo": self.flow.repo, "packages": packages, "check": [SMOKE_CHECK],
        });
        if let Some(max_parallel) = max_parallel {
            plan["maxParallel"] = json!(max_parallel);
        }
        let file = self.dir.join("wave.json");
        fs::write(&file, serde_json::to_vec(&plan)?)?;
        Ok(file)
    }

    fn write(&self, answers: Vec<(&str, Value)>) -> io::Result<()> {
        let by_marker: serde_json::Map<String, Value> = answers
            .into_iter()
            .map(|(node, answer)| (format!("WAVE-NODE-{node}"), answer))
            .collect();
        self.flow
            .answer("write", &json!({"flowByPrompt": by_marker}))
    }

    fn math_patch(&self) -> io::Result<Value> {
        Ok(FlowWorld::patch(
            vec![self.flow.modify_from(MATH, STUB, FIXED)?],
            PATCH_SUMMARY,
        ))
    }

    fn command(&self, w: &mut World, exe: &Path, args: &[&str]) -> io::Result<(i32, Value)> {
        self.flow_command(
            w,
            exe,
            &["wave"]
                .into_iter()
                .chain(args.iter().copied())
                .collect::<Vec<_>>(),
        )
    }

    fn flow_command(&self, w: &mut World, exe: &Path, args: &[&str]) -> io::Result<(i32, Value)> {
        let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let (code, result) = self.flow.command(w, exe, &args, &[])?;
        Ok((code, result.unwrap_or(Value::Null)))
    }

    fn run_detached(
        &self,
        w: &mut World,
        exe: &Path,
        observations: &mut Observations,
        plan: &Path,
        run: impl FnOnce(&mut World, &mut Observations, &str) -> io::Result<()>,
    ) -> io::Result<()> {
        let plan_text = fs::read_to_string(plan)?;
        let spec: Value = serde_json::from_str(&plan_text)?;
        let packages = items(&spec["packages"])
            .iter()
            .map(|node| {
                let id = run_id(&node["id"])?;
                Ok(json!({
                    "id": id,
                    "args": fs::read_to_string(self.dir.join(format!("args-{id}.json")))?,
                    "brief": fs::read_to_string(self.dir.join(format!("brief-{id}.md")))?,
                }))
            })
            .collect::<io::Result<Vec<_>>>()?;
        observe(
            w,
            observations,
            "waveInputs",
            json!({
                "base": self.base, "plan": plan_text, "packages": packages,
                "verify": fs::read_to_string(self.flow.repo.join(".zodchi/verify.json"))?,
            }),
        );
        let (code, submitted) =
            self.command(w, exe, &["run", &plan.to_string_lossy(), "--detach"])?;
        w.assertion(
            "the wave starts detached".into(),
            code == 0 && submitted["status"] == "submitted",
        )?;
        let id = run_id(&submitted["runId"])?;
        let result = run(w, observations, id);
        let cleanup = self.stop_reconciler(id);
        if let Err(error) = &cleanup {
            observe(
                w,
                observations,
                "reconcilerCleanupError",
                json!(error.to_string()),
            );
        }
        result.and(cleanup)
    }

    fn stop_reconciler(&self, id: &str) -> io::Result<()> {
        let Some(receipt) = read_optional(&self.flows.join(id).join("worker.json"))? else {
            return Ok(());
        };
        let receipt: Value = serde_json::from_str(&receipt)?;
        let Some(pid) = live_pid(&receipt) else {
            return Ok(());
        };
        let pid = pid.to_string();
        #[cfg(windows)]
        let output = Command::new("taskkill")
            .args(["/F", "/PID", &pid])
            .output()?;
        #[cfg(not(windows))]
        let output = Command::new("kill").args(["-TERM", &pid]).output()?;
        if !output.status.success() && live_pid(&receipt).is_some() {
            return Err(io::Error::other(format!(
                "could not stop wave reconciler {pid}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    fn wait(
        &self,
        w: &mut World,
        exe: &Path,
        observations: &mut Observations,
        id: &str,
        minutes: u64,
    ) -> io::Result<(i32, Value)> {
        let args = [
            "flow",
            "wave",
            "wait",
            id,
            "--timeout-min",
            &minutes.to_string(),
        ];
        let (code, result) = wait_command(w, exe, &args, Duration::from_secs(minutes * 60 + 30))?;
        for node in items(&result["nodes"]) {
            if (node["state"] == "failed" || node["state"] == "unknown")
                && node["runId"].is_string()
            {
                let package = run_id(&node["runId"])?;
                let (_, own) = self.flow_command(w, exe, &["status", package])?;
                let last = &own["lastResult"];
                let detail = |key: &str| {
                    if own[key].is_null() {
                        last[key].clone()
                    } else {
                        own[key].clone()
                    }
                };
                observe(
                    w,
                    observations,
                    "packageDiagnosis",
                    json!({
                        "node": node["id"], "state": node["state"], "runId": package,
                        "status": own["status"], "step": own["step"], "stoppedAt": detail("stoppedAt"),
                        "infra": detail("infra"), "what": detail("what"), "verdict": detail("verdict"),
                    }),
                );
            }
        }
        if code == 3 {
            self.dump_unfinished(w, exe, observations, id, &result)?;
        }
        Ok((code, result))
    }

    fn dump_unfinished(
        &self,
        w: &mut World,
        exe: &Path,
        observations: &mut Observations,
        id: &str,
        result: &Value,
    ) -> io::Result<()> {
        let (code, own) = self.flow_command(w, exe, &["status", id])?;
        observe(
            w,
            observations,
            "unfinishedWaveStatus",
            json!({"code": code, "status": own}),
        );
        for node in items(&result["nodes"]) {
            if node["state"] == "integrated"
                || node["state"] == "skipped"
                || !node["runId"].is_string()
            {
                continue;
            }
            let package = run_id(&node["runId"])?;
            let dir = self.flows.join(package);
            let (code, status) = self.flow_command(w, exe, &["status", package])?;
            let events = read_optional(&dir.join("events.jsonl"))?.map(|text| {
                let lines: Vec<_> = text.lines().filter(|line| !line.is_empty()).collect();
                json!(lines[lines.len().saturating_sub(8)..])
            });
            let mut receipts = serde_json::Map::new();
            for file in [
                "worker.json",
                "lock/owner.json",
                "worker-result.json",
                "result.json",
            ] {
                let content = read_optional(&dir.join(file))?;
                receipts.insert(file.to_owned(), json!(content.as_deref().map(str::trim)));
            }
            observe(
                w,
                observations,
                "unfinishedPackage",
                json!({
                    "node": node["id"], "state": node["state"], "runId": package,
                    "code": code, "status": status, "eventsTail": events, "receipts": receipts,
                }),
            );
            #[cfg(not(windows))]
            if let Some(pid) = receipts["worker.json"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .and_then(|receipt| receipt["pid"].as_u64())
                .filter(|pid| *pid > 0)
            {
                let (code, stdout, _) = w.command(
                    Path::new("ps"),
                    &[
                        "-o".into(),
                        "pid=,ppid=,stat=,lstart=,command=".into(),
                        "-p".into(),
                        pid.to_string(),
                    ],
                    &self.flow.repo,
                )?;
                observe(
                    w,
                    observations,
                    "unfinishedWorkerProcess",
                    json!({"pid": pid, "code": code, "stdout": stdout.trim()}),
                );
            }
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
                if run.get("id").is_none() {
                    run["id"] = json!(entry.file_name().to_str());
                }
                runs.push(run);
            }
        }
        Ok(runs)
    }

    fn events(&self, id: &str) -> io::Result<Vec<Value>> {
        fs::read_to_string(self.flows.join(id).join("events.jsonl"))?
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_str(line).map_err(io::Error::other))
            .collect()
    }

    fn git(&self, args: &[&str]) -> io::Result<String> {
        git(&self.flow.repo, args)
    }

    fn show(&self, rev: &str, file: &str) -> io::Result<String> {
        Ok(self.git(&["show", &format!("{rev}:{file}")])? + "\n")
    }
}

// The shared command helper limits its child to 120 seconds. A wave observer
// needs the CLI's full 3 or 4 minutes plus the original 30-second watchdog margin.
fn wait_command(
    w: &mut World,
    exe: &Path,
    args: &[&str],
    timeout: Duration,
) -> io::Result<(i32, Value)> {
    let mut entry = json!({
        "program": exe, "argv": args, "cwd": w.repo, "code": null,
        "stdout": null, "stderr": null, "timedOut": false,
    });
    let result = (|| {
        let stdout = w.dir.join("wave-wait.stdout");
        let stderr = w.dir.join("wave-wait.stderr");
        let checkout = w.checkout()?;
        let mut command = Command::new(exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        let mut child = command
            .args(args)
            .current_dir(&w.repo)
            .env("HOME", &w.home)
            .env("USERPROFILE", &w.home)
            .env("CODEX_HOME", &w.codex)
            .env("ZODCHI_HOME", &w.zhome)
            .env("ZODCHI_ROLES", checkout.join("roles"))
            .env("ZODCHI_CODEX_BIN", selected_codex_fixture(true)?)
            .env("ZODCHI_CHECK_SLOT_DIR", w.dir.join("check-slot"))
            .env_remove("OPENAI_API_KEY")
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("ZODCHI_FLOW_CUT")
            .stdin(Stdio::null())
            .stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?)
            .spawn()?;
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if started.elapsed() >= timeout {
                entry["timedOut"] = json!(true);
                child.kill()?;
                break child.wait()?;
            }
            thread::sleep(POLL);
        };
        let code = status.code().unwrap_or(-1);
        entry["code"] = json!(code);
        let out = fs::read(stdout)?;
        let err = fs::read(stderr)?;
        entry["stdoutBytes"] = json!(out);
        entry["stderrBytes"] = json!(err);
        entry["stdout"] = json!(String::from_utf8_lossy(&out));
        entry["stderr"] = json!(String::from_utf8_lossy(&err));
        if entry["timedOut"] == true {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "wave wait command timed out",
            ));
        }
        if code == -1073741502 {
            return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
        }
        Ok((code, serde_json::from_slice(&out).unwrap_or(Value::Null)))
    })();
    if let Err(error) = &result {
        entry["error"] = json!(error.to_string());
    }
    w.commands.push(entry);
    result
}

fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn items(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn run_id(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or_else(|| io::Error::other(format!("invalid fixture run id: {value}")))
}

fn node_states(result: &Value) -> Value {
    let states: serde_json::Map<String, Value> = items(&result["nodes"])
        .iter()
        .filter_map(|node| Some((node["id"].as_str()?.to_owned(), node["state"].clone())))
        .collect();
    Value::Object(states)
}

fn node_run<'a>(result: &'a Value, id: &str) -> &'a Value {
    &items(&result["nodes"])
        .iter()
        .find(|node| node["id"] == id)
        .unwrap_or(&Value::Null)["runId"]
}

fn keys(value: &Value) -> Vec<&str> {
    let Some(object) = value.as_object() else {
        return vec![];
    };
    let mut keys: Vec<_> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

// Journals write fixed-width millisecond UTC timestamps. On that format
// lexicographic order is chronological, including across day boundaries.
fn event_span(events: &[Value]) -> Option<(&str, &str)> {
    let stamps = events
        .iter()
        .filter_map(|event| event["at"].as_str())
        .filter(|stamp| {
            stamp.len() == 24
                && stamp
                    .bytes()
                    .zip(b"0000-00-00T00:00:00.000Z")
                    .all(|(actual, expected)| {
                        if *expected == b'0' {
                            actual.is_ascii_digit()
                        } else {
                            actual == *expected
                        }
                    })
        });
    Some((stamps.clone().min()?, stamps.max()?))
}

pub fn flow_wave_parallel(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-wave-parallel";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let wave = Wave::create(w)?;
            let smoke = fs::read_to_string(wave.flow.repo.join(SMOKE))?;
            let after = format!("// after both\n{smoke}");
            wave.write(vec![
                ("math", wave.math_patch()?),
                (
                    "other",
                    FlowWorld::patch(
                        vec![wave.flow.modify_from(OTHER, OTHER_BEFORE, OTHER_AFTER)?],
                        "other is 2",
                    ),
                ),
                (
                    "after",
                    FlowWorld::patch(
                        vec![wave.flow.modify_from(SMOKE, &smoke, &after)?],
                        "smoke notes the dependency",
                    ),
                ),
            ])?;
            let approved = FlowWorld::review("approved", vec![]);
            wave.flow.answer("review 1", &approved)?;
            wave.flow.answer("review", &approved)?;
            let plan = wave.plan(
                scenario,
                vec![
                    wave.node("math", MATH, MATH_CHECK, &[], None)?,
                    wave.node("other", OTHER, SMOKE_CHECK, &[], None)?,
                    wave.node("after", SMOKE, SMOKE_CHECK, &["math", "other"], None)?,
                ],
                Some(2),
            )?;
            wave.run_detached(w, exe, observations, &plan, |w, observations, id| {
            let (code, waited) = wave.wait(w, exe, observations, id, 4)?;
            w.assertion("the wave finishes without escalations".into(),
                code == 0 && waited["reconciler"] == "finished" && waited["escalations"] == json!([]))?;
            w.assertion(
                "every node is integrated".into(),
                serde_json::to_vec(&node_states(&waited))?
                    == serde_json::to_vec(&json!({
                        "math": "integrated", "other": "integrated", "after": "integrated",
                    }))?,
            )?;

            let runs = wave.runs("code-package")?;
            observe(w, observations, "packageRuns", json!(runs.iter().map(|run| json!({
                "id": run["id"], "label": run["inputs"]["args"]["label"],
                "isolated": run["inputs"]["args"]["isolated"], "base": run["base"],
            })).collect::<Vec<_>>()));
            w.assertion("one package run per node".into(), runs.len() == 3)?;
            let mut package_ids = runs.iter().map(|run| run_id(&run["id"])).collect::<io::Result<Vec<_>>>()?;
            let mut linked_ids = items(&waited["nodes"]).iter()
                .map(|node| run_id(&node["runId"])).collect::<io::Result<Vec<_>>>()?;
            package_ids.sort_unstable();
            linked_ids.sort_unstable();
            w.assertion("the linked runs are the package runs".into(), package_ids == linked_ids)?;
            for run in &runs {
                let package = run_id(&run["id"])?;
                w.assertion(format!("package {package} runs isolated"), run["inputs"]["args"]["isolated"] == true)?;
            }
            let math_run = run_id(node_run(&waited, "math"))?;
            let other_run = run_id(node_run(&waited, "other"))?;
            let after_run = run_id(node_run(&waited, "after"))?;
            let package = |id: &str| runs.iter().find(|run| run["id"] == id).unwrap_or(&Value::Null);
            let wave_suffix = &id[id.len().saturating_sub(6)..];
            for (node, run) in [("math", math_run), ("other", other_run), ("after", after_run)] {
                let label = package(run)["inputs"]["args"]["label"].as_str().unwrap_or_default();
                let prefix = format!("w{wave_suffix}-{node}-a1-");
                w.assertion(format!("the label keeps the node readable ({label})"),
                    label.len() <= 40 && label.strip_prefix(&prefix).is_some_and(|suffix| {
                        suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    }))?;
            }
            let math_events = wave.events(math_run)?;
            let other_events = wave.events(other_run)?;
            let math_span = event_span(&math_events);
            let other_span = event_span(&other_events);
            let overlap = math_span.zip(other_span).is_some_and(|((a_start, a_end), (b_start, b_end))| {
                a_start < b_end && b_start < a_end
            });
            observe(w, observations, "rootPackageSpans", json!({"math": math_span, "other": other_span}));
            w.assertion(format!("the two package runs overlap in time ({math_span:?} / {other_span:?})"), overlap)?;

            let reference = format!("refs/zodchi/integration/{id}");
            let tip = wave.git(&["rev-parse", &reference])?;
            let integrations: Vec<_> = wave.events(id)?.into_iter()
                .filter(|event| event["kind"] == "wave-integrate-done").collect();
            let receipts: Vec<_> = integrations.iter().map(|event| {
                json!([event["outcome"], event["receipt"]["ok"], event["receipt"].get("tree") == event.get("tree")])
            }).collect();
            observe(w, observations, "integrationReceipts", json!(integrations.iter().map(|event| json!({
                "node": event["node"], "outcome": event["outcome"], "commit": event["commit"],
                "tree": event["tree"], "receiptOk": event["receipt"]["ok"], "receiptTree": event["receipt"]["tree"],
            })).collect::<Vec<_>>()));
            w.assertion("each node integrates with a green receipt on its exact tree".into(),
                json!(receipts) == json!([["green", true, true], ["green", true, true], ["green", true, true]]))?;
            let last = integrations.last().unwrap_or(&Value::Null);
            w.assertion("the dependent integrates last".into(), last["node"] == "after")?;
            let tree = wave.git(&["rev-parse", &format!("{tip}^{{tree}}")])?;
            observe(w, observations, "integrationRef", json!({"reference": reference, "tip": tip, "tree": tree}));
            w.assertion("the tip is the dependent's checked commit".into(), last["commit"] == tip && last["tree"] == tree)?;
            let dependency_tip = wave.git(&["rev-parse", &format!("{reference}^")])?;
            let after_base = package(after_run)["base"].as_str().unwrap_or_default();
            observe(w, observations, "dependencyTip", json!(dependency_tip));
            w.assertion("the dependent's package started from the integration tip of its dependencies".into(),
                after_base == dependency_tip)?;
            let dependency_files = [wave.show(after_base, MATH)?, wave.show(after_base, OTHER)?];
            observe(w, observations, "dependencyFiles", json!(dependency_files));
            w.assertion("that base contains both dependencies".into(), dependency_files == [FIXED, OTHER_AFTER])?;
            let roots: Vec<_> = runs.iter().filter(|run| run["id"] != after_run).map(|run| &run["base"]).collect();
            w.assertion("the roots started from the frozen base".into(), json!(roots) == json!([wave.base, wave.base]))?;
            let tip_files = [wave.show(&tip, MATH)?, wave.show(&tip, OTHER)?, wave.show(&tip, SMOKE)?];
            observe(w, observations, "tipFiles", json!(tip_files));
            w.assertion("the tip combines the three candidates".into(), tip_files == [FIXED, OTHER_AFTER, after.as_str()])?;

            w.assertion("the tip passed the full verification and the branch-review".into(),
                waited["final"]["verify"]["verdict"] == "passed" && waited["final"]["review"]["verdict"] == "approved")?;
            let reviews = wave.runs("branch-review")?;
            let review = reviews.first().unwrap_or(&Value::Null);
            observe(w, observations, "branchReview", json!({
                "base": review["base"], "head": review["head"], "authors": review["authors"], "reviewer": review["pair"]["reviewer"],
            }));
            w.assertion("the review compares the tip with the base and names the package writers".into(),
                review["base"] == wave.base && review["head"] == tip && review["authors"] == json!(["codex/fake-writer"]))?;
            w.assertion("the final reviewer differs from the package writers".into(),
                review["pair"]["reviewer"]["model"] != "fake-writer")?;
            let verified: Vec<_> = wave.runs("verify")?.into_iter().map(|run| run["commit"].clone()).collect();
            observe(w, observations, "verifiedCommits", json!(verified));
            w.assertion("the full verification ran on the tip".into(), json!(verified) == json!([tip]))?;
            let head = wave.git(&["rev-parse", "HEAD"])?;
            observe(w, observations, "headBeforeLand", json!(head));
            w.assertion("the wave leaves the target branch unchanged until it lands".into(), head == wave.base)?;

            let (code, shape) = wave.command(w, exe, &["status", id, "--json"])?;
            w.assertion("status of a finished wave".into(), code == 0)?;
            w.assertion("status has the documented top-level fields".into(),
                keys(&shape) == ["escalations", "final", "frontier", "integration", "landed", "nodes", "reconciler", "runId"])?;
            w.assertion("status names the wave, its reconciler and the frontier".into(),
                shape["runId"] == id && shape["reconciler"] == "finished" &&
                    shape["frontier"] == json!([]) && shape["landed"] == false)?;
            let integration = &shape["integration"];
            w.assertion("status names the integration ref".into(),
                integration["reference"] == reference && integration["base"] == wave.base && integration["tip"] == tip)?;
            for node in items(&shape["nodes"]) {
                w.assertion(format!("node {} has the documented fields", node["id"].as_str().unwrap_or_default()),
                    keys(node) == ["attempts", "cause", "id", "infrastructureUsed", "runId", "state", "workUsed"])?;
            }
            let attempts: Vec<_> = items(&shape["nodes"]).iter()
                .map(|node| json!([node["id"], node["attempts"], node["infrastructureUsed"], node["workUsed"]])).collect();
            w.assertion("attempts and both budgets are counted per node".into(),
                json!(attempts) == json!([["math", 1, 0, 0], ["other", 1, 0, 0], ["after", 1, 0, 0]]))?;
            let (_, plain) = wave.command(w, exe, &["status", id])?;
            w.assertion(
                "status without --json prints the same JSON".into(),
                serde_json::to_vec(&plain)? == serde_json::to_vec(&shape)?,
            )?;

            let (_, attention) = wave.flow_command(w, exe, &["attention", "--json"])?;
            let rows: Vec<_> = items(&attention).iter()
                .filter(|row| row["runId"].as_str().is_some_and(|run| linked_ids.contains(&run))).collect();
            let wave_status = json!([format!("zodchi flow wave status {id}")]);
            w.assertion("attention points a wave package to the wave, never to flow apply".into(),
                !rows.is_empty() && rows.iter().all(|row| row["commands"] == wave_status))?;

            let (code, _) = wave.command(w, exe, &["resume", id])?;
            let package_count = wave.runs("code-package")?.len();
            observe(w, observations, "packageCountAfterResume", json!(package_count));
            w.assertion("resuming a finished wave starts nothing".into(), code == 0 && package_count == 3)?;
            let (code, landed) = wave.command(w, exe, &["land", id])?;
            w.assertion("wave land fast-forwards the target".into(), code == 0 && landed["status"] == "landed" && landed["commit"] == tip)?;
            let head = wave.git(&["rev-parse", "HEAD"])?;
            let status = wave.git(&["status", "--porcelain"])?;
            observe(w, observations, "landedCheckout", json!({"head": head, "porcelain": status}));
            w.assertion("the branch is at the reviewed tip with a clean checkout".into(), head == tip && status.is_empty())?;
            let (code, _) = wave.command(w, exe, &["land", id])?;
            w.assertion("landing again is a no-op".into(), code == 0)?;
            let (_, status) = wave.command(w, exe, &["status", id, "--json"])?;
            w.assertion("status reports the landing".into(), status["landed"] == true)
        })
        },
    )
}

pub fn flow_wave_escalation(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-wave-escalation";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let wave = Wave::create(w)?;
            let smoke = fs::read_to_string(wave.flow.repo.join(SMOKE))?;
            wave.write(vec![
                ("math", wave.math_patch()?),
                (
                    "other",
                    FlowWorld::patch(
                        vec![
                            wave.flow.modify_from(OTHER, OTHER_BEFORE, OTHER_AFTER)?,
                            wave.flow.modify_from(SMOKE, &smoke, "// smoke\n")?,
                        ],
                        "other and smoke",
                    ),
                ),
            ])?;
            wave.flow
                .answer("review 1", &FlowWorld::review("approved", vec![]))?;
            let plan = wave.plan(
                scenario,
                vec![
                    wave.node("math", MATH, MATH_CHECK, &[], None)?,
                    wave.node("other", OTHER, SMOKE_CHECK, &[], None)?,
                ],
                None,
            )?;
            wave.run_detached(w, exe, observations, &plan, |w, observations, id| {
            let (code, waited) = wave.wait(w, exe, observations, id, 3)?;
            w.assertion("wait returns 2 when the wave needs the lead".into(), code == 2)?;
            let escalations = items(&waited["escalations"]);
            let nodes: Vec<_> = escalations.iter().map(|event| &event["node"]).collect();
            w.assertion("one escalation, for the waiting node".into(), json!(nodes) == json!(["other"]))?;
            let other = node_run(&waited, "other");
            let escalation = &escalations[0];
            w.assertion("the escalation names the waiting package run".into(), other.is_string() && escalation["runId"] == *other)?;
            let other = run_id(other)?;
            w.assertion("the escalation carries the exact scope reply command".into(),
                escalation["kind"] == "scope" && escalation["reply"] == format!("zodchi flow reply {other} --allow-files <file.json>"))?;
            w.assertion("the node is waiting".into(), node_states(&waited)["other"] == "waiting")?;

            let started = Instant::now();
            let done = loop {
                let (_, status) = wave.command(w, exe, &["status", id, "--json"])?;
                let math_integrated = items(&status["nodes"]).iter()
                    .find(|node| node["id"] == "math").is_some_and(|node| node["state"] == "integrated");
                if math_integrated && status["reconciler"] == "escalated" {
                    break status;
                }
                if started.elapsed() > Duration::from_secs(120) {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out waiting for the independent node to integrate and the reconciler to stop"));
                }
                thread::sleep(POLL);
            };
            w.assertion("still one escalation".into(),
                node_states(&done)["other"] == "waiting" && items(&done["escalations"]).len() == 1)?;
            let (_, package) = wave.flow_command(w, exe, &["status", other])?;
            w.assertion("the package itself waits for the owner".into(), package["status"] == "waiting")?;
            let packages = wave.runs("code-package")?;
            observe(w, observations, "packageIds", json!(packages.iter().map(|run| &run["id"]).collect::<Vec<_>>()));
            w.assertion("no extra package run for either node".into(), packages.len() == 2)?;
            let (code, _) = wave.flow_command(w, exe, &["runs"])?;
            w.assertion("flow runs reads a home with a wave".into(), code == 0)?;
            let (code, attention) = wave.flow_command(w, exe, &["attention", "--json"])?;
            let row = items(&attention).iter().find(|row| row["runId"] == other).unwrap_or(&Value::Null);
            w.assertion("flow attention lists the waiting package with its reply command".into(),
                code == 2 && row["kind"] == "waiting" && row["commands"][0] == format!("zodchi flow reply {other} --file <text>"))
        })
        },
    )
}

pub fn flow_wave_failure(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let scenario = "flow-wave-failure";
    record_flow(
        bin,
        out,
        scratch,
        scenario,
        scenario,
        |w, exe, observations| {
            let wave = Wave::create(w)?;
            wave.write(vec![("math", wave.math_patch()?)])?;
            let requested = FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]);
            wave.flow.answer("review 1", &requested)?;
            wave.flow.answer(
                "close 1",
                &FlowWorld::patch(
                    vec![wave
                        .flow
                        .modify_from(MATH, FIXED, &format!("// clamp\n{FIXED}"))?],
                    "comment added",
                ),
            )?;
            wave.flow.answer("review 2", &requested)?;
            let plan = wave.plan(
                scenario,
                vec![
                    wave.node("math", MATH, MATH_CHECK, &[], Some(2))?,
                    wave.node("dep", OTHER, SMOKE_CHECK, &["math"], None)?,
                    wave.node("leaf", SMOKE, SMOKE_CHECK, &["dep"], None)?,
                ],
                None,
            )?;
            wave.run_detached(w, exe, observations, &plan, |w, observations, id| {
                let (code, waited) = wave.wait(w, exe, observations, id, 3)?;
                w.assertion("wait returns 2 for the waiting node".into(), code == 2)?;
                w.assertion(
                    "the round limit leaves dependents pending".into(),
                    node_states(&waited)
                        == json!({
                            "math": "waiting", "dep": "pending", "leaf": "pending",
                        }),
                )?;
                let escalations = items(&waited["escalations"]);
                w.assertion(
                    "the round limit escalates the package question".into(),
                    escalations.len() == 1
                        && escalations[0]["node"] == "math"
                        && escalations[0]["kind"] == "review round limit"
                        && escalations[0]["question"]
                            .as_str()
                            .is_some_and(|q| q.contains("F1") && q.contains("expert")),
                )?;
                let package = run_id(&escalations[0]["runId"])?.to_owned();
                w.assertion(
                    "the escalation gives the package reply command".into(),
                    escalations[0]["reply"] == format!("zodchi flow reply {package} --file <text>"),
                )?;
                let (_, status) = wave.flow_command(w, exe, &["status", &package])?;
                w.assertion(
                    "the package reports the reason and expert answer form".into(),
                    status["reason"] == "review round limit"
                        && status["answerForm"]["template"]
                            .as_str()
                            .is_some_and(|form| {
                                form.contains("model: <provider model effort>")
                                    && form.contains("direction: <one sentence>")
                            }),
                )?;
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    let (_, status) = wave.command(w, exe, &["status", id, "--json"])?;
                    if status["reconciler"] == "escalated" {
                        break;
                    }
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "wave did not stop as escalated",
                        ));
                    }
                    thread::sleep(POLL);
                }
                let (code, closed) = wave.flow_command(
                    w,
                    exe,
                    &["close", &package, "--reason", "Stop this attempt"],
                )?;
                w.assertion(
                    "the owner closes the waiting package".into(),
                    code == 0 && closed["status"] == "closed",
                )?;
                let (code, _) = wave.command(w, exe, &["resume", id, "--detach"])?;
                w.assertion("the wave resumes after closure".into(), code == 0)?;
                let (code, waited) = wave.wait(w, exe, observations, id, 3)?;
                w.assertion("wait returns 2 for the closed node".into(), code == 2)?;
                w.assertion(
                    "failure propagates to every dependent".into(),
                    serde_json::to_vec(&node_states(&waited))?
                        == serde_json::to_vec(&json!({
                            "math": "failed", "dep": "blocked-by", "leaf": "blocked-by",
                        }))?,
                )?;
                let causes: Vec<_> = items(&waited["nodes"])
                    .iter()
                    .filter(|node| node["state"] == "blocked-by")
                    .map(|node| &node["cause"])
                    .collect();
                w.assertion(
                    "dependents name the root cause".into(),
                    json!(causes) == json!(["math", "math"]),
                )?;
                let escalations = items(&waited["escalations"]);
                let reasons: Vec<_> = escalations
                    .iter()
                    .map(|event| json!([event["node"], event["kind"]]))
                    .collect();
                w.assertion(
                    "one escalation for the root cause".into(),
                    json!(reasons) == json!([["math", "failed"]]),
                )?;
                w.assertion(
                    "the escalation identifies the closed package".into(),
                    escalations[0]["cause"] == "package closed",
                )?;
                let packages = wave.runs("code-package")?;
                observe(
                    w,
                    observations,
                    "packageIds",
                    json!(packages.iter().map(|run| &run["id"]).collect::<Vec<_>>()),
                );
                w.assertion("blocked nodes never start".into(), packages.len() == 1)
            })
        },
    )
}
