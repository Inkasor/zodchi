use super::{observe, record_flow, Observations};
use crate::{
    flow_world::FlowWorld,
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use zodchi_flow_engine::video_media::stamp;

const FAKE_FLOW: &str = "scripts/e2e/fake-codex-flow.mjs";
const WORKFLOW: &str = "incident-triage";
const CLASSIFIER: &str = "classify";

fn incident_fixture(checkout: &Path) -> PathBuf {
    checkout
        .join("scripts")
        .join("e2e")
        .join("fixtures")
        .join(WORKFLOW)
}

fn node_path() -> io::Result<PathBuf> {
    let filename = if cfg!(windows) { "node.exe" } else { "node" };
    for dir in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        let path = dir.join(filename);
        if path.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if path.metadata()?.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return real_path(&path);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("{filename} is required on PATH"),
    ))
}

fn models(model: &str) -> Value {
    json!({"architect": {"candidates": [{"provider": "codex", "model": model, "effort": "high"}]}})
}

fn write_json(path: &Path, value: Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(&value)?)
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn read_answer(fixture: &Path) -> io::Result<Value> {
    read_json(&fixture.join("cases/plain-wait/classification.json"))
}

fn required_text<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value.as_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected text for {field}"),
        )
    })
}

fn output_file(w: &World, result: &Value, key: &str) -> io::Result<PathBuf> {
    let file = real_path(Path::new(required_text(&result["files"][key], key)?))?;
    if !file.starts_with(&w.root) {
        return Err(io::Error::other(format!(
            "{key} is outside the scratch root"
        )));
    }
    Ok(file)
}

fn cli(w: &mut World, exe: &Path, args: &[&str], fake: Option<&Path>) -> io::Result<(i32, Value)> {
    let argv = std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let cwd = w.dir.clone();
    let fake = fake.map(Path::to_string_lossy);
    let override_bin = fake.as_deref().map(|path| ("ZODCHI_CODEX_BIN", path));
    let (code, stdout, _) = w.command_with_env(exe, &argv, &cwd, override_bin.as_slice())?;
    Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
}

fn status_adapter(path: &Path, argv: Value) -> io::Result<()> {
    write_json(
        path,
        json!({
            "adapterVersion": 1, "product": "Catalog", "owner": "owner",
            "operations": {"status": {"description": "read status", "argv": argv}},
        }),
    )
}

fn observe_steps(
    w: &World,
    f: &FlowWorld,
    observations: &mut Observations,
    checkpoint: &str,
) -> io::Result<Vec<String>> {
    let steps = f.steps()?;
    observe(w, observations, checkpoint, json!(steps));
    Ok(steps)
}

fn assert_no_reads(
    w: &mut World,
    f: &FlowWorld,
    observations: &mut Observations,
    tmp: &Path,
    checkpoint: &str,
    assertion: &str,
) -> io::Result<()> {
    let tmp_exists = tmp.try_exists()?;
    let steps = f.steps()?;
    observe(
        w,
        observations,
        checkpoint,
        json!({"tmpExists": tmp_exists, "steps": steps}),
    );
    w.assertion(assertion.into(), !tmp_exists && steps.is_empty())
}

fn assert_lock_released(
    w: &mut World,
    observations: &mut Observations,
    tmp: &Path,
    assertion: &str,
) -> io::Result<()> {
    let exists = tmp.join(".lock").try_exists()?;
    observe(w, observations, "finalLockExists", json!(exists));
    w.assertion(assertion.into(), !exists)
}

pub fn flow_incident_triage_refusals(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-incident-triage-refusals";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let adapter = w.dir.join("adapter.json");
        let input = w.dir.join("args.json");
        let tmp = w.dir.join("incident");
        let checkout = w.checkout()?;
        let program = incident_fixture(&checkout).join("product.mjs");
        let node = node_path()?;
        write_json(
            &input,
            json!({
                "repo": f.repo, "incident": "case", "adapter": adapter, "tmp": tmp,
                "report": "a report", "models": models("unsupported-model"),
            }),
        )?;
        let input_arg = input.to_string_lossy();
        let args = [WORKFLOW, "--args", input_arg.as_ref()];

        status_adapter(&adapter, json!([node, "-e", "process.exit(0)"]))?;
        let (code, _) = cli(w, exe, &args, None)?;
        w.assertion("an adapter with a code flag is refused".into(), code == 2)?;
        assert_no_reads(
            w,
            &f,
            observations,
            &tmp,
            "afterCodeFlagRefusal",
            "no incident read or model call ran",
        )?;

        for ext in ["cmd", "bat"] {
            let batch = w.dir.join(format!("read.{ext}"));
            fs::write(&batch, "@exit /b 0\r\n")?;
            status_adapter(&adapter, json!([batch]))?;
            let (code, _) = cli(w, exe, &args, None)?;
            w.assertion(
                format!("an existing .{ext} entry point is refused"),
                code == 2,
            )?;
            assert_no_reads(
                w,
                &f,
                observations,
                &tmp,
                &format!("afterBatchRefusal.{ext}"),
                "batch refusal precedes all reads",
            )?;
        }

        let source = fs::read_to_string(checkout.join(FAKE_FLOW))?;
        let marker = r#"case "thread/start":"#;
        let handler_exists = source.contains(marker);
        observe(
            w,
            observations,
            "fakeThreadHandlerExists",
            json!(handler_exists),
        );
        w.assertion(
            "the fake gateway thread handler is available".into(),
            handler_exists,
        )?;
        let fake = w.dir.join("reject-model.mjs");
        let reject = r#"if (p.model === "unsupported-model") return send({ id: msg.id, error: { code: -32602, message: "unsupported model" } });"#;
        fs::write(
            &fake,
            source.replacen(marker, &format!("{marker}\n      {reject}"), 1),
        )?;
        status_adapter(&adapter, json!([node, program, "status"]))?;
        let (code, _) = cli(w, exe, &args, Some(&fake))?;
        w.assertion(
            "an unavailable model is refused by preflight".into(),
            code == 2,
        )?;
        assert_no_reads(
            w,
            &f,
            observations,
            &tmp,
            "afterModelRefusal",
            "model preflight precedes external incident reads",
        )
    })
}

pub fn flow_incident_triage_answer_refused(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-incident-triage-answer-refused";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let checkout = w.checkout()?;
        let fixture = incident_fixture(&checkout);
        let fake = w.dir.join("incident-fake-codex.mjs");
        let source = fs::read_to_string(checkout.join(FAKE_FLOW))?;
        fs::write(
            &fake,
            source.replacen(
                "(?:code-package|branch-review|design-brief)",
                "(?:code-package|branch-review|design-brief|incident-triage)",
                1,
            ),
        )?;
        let mut answer = read_answer(&fixture)?;
        answer["findings"][0]["evidence"] = json!(["E999"]);
        answer["gaps"] = json!([]);
        f.answer(CLASSIFIER, &answer)?;

        let adapter_dir = w.dir.join("adapter");
        fs::create_dir_all(adapter_dir.join("data"))?;
        fs::write(adapter_dir.join("data/status.txt"), "waiting\n")?;
        let adapter = adapter_dir.join("adapter.json");
        status_adapter(
            &adapter,
            json!([node_path()?, fixture.join("product.mjs"), "status"]),
        )?;
        let tmp = w.dir.join("incident");
        let input = w.dir.join("args.json");
        write_json(
            &input,
            json!({
                "repo": f.repo, "incident": "case", "adapter": adapter, "tmp": tmp,
                "report": "waiting", "models": models("fake-architect"),
            }),
        )?;
        let input_arg = input.to_string_lossy();
        let args = [WORKFLOW, "--args", input_arg.as_ref()];
        let (code, result) = cli(w, exe, &args, Some(&fake))?;
        w.assertion(
            "the answer is refused and the revision is failed".into(),
            code == 2 && result["state"] == "failed" && result["accepted"] == false,
        )?;
        let classification = read_json(&tmp.join("rev-1/classification.json"))?;
        let refused = &classification["refused"];
        observe(w, observations, "unknownEvidenceRefusals", refused.clone());
        w.assertion(
            "the refusal identifies the unknown evidence in the finding".into(),
            refused.as_array().is_some_and(|reasons| {
                reasons.iter().any(|reason| {
                    reason
                        .as_str()
                        .is_some_and(|text| text.contains("finding 1 cites an unknown evidence ID"))
                })
            }),
        )?;
        let steps = observe_steps(w, &f, observations, "stepsAfterUnknownEvidence")?;
        w.assertion(
            "the refusal starts no further model or workflow".into(),
            steps == [CLASSIFIER],
        )?;
        assert_lock_released(
            w,
            observations,
            &tmp,
            "the failed final revision released its lock",
        )?;

        answer["findings"][0]["evidence"] = json!(["E2"]);
        answer["reply"] = json!("The log contains password=hunter2xyz.");
        f.answer(CLASSIFIER, &answer)?;
        let (code, secret) = cli(w, exe, &args, Some(&fake))?;
        let stopped_at = "invalid answer at classify";
        w.assertion(
            "a real credential stops classification".into(),
            code == 2 && secret["stoppedAt"] == stopped_at && secret["lockLeft"] == true,
        )?;
        let rev = tmp.join("rev-2");
        let raw_exists = rev.join("classification.raw.json").try_exists()?;
        let draft_exists = rev.join("draft.md").try_exists()?;
        observe(
            w,
            observations,
            "privateRevisionArtifacts",
            json!({
                "rawClassificationExists": raw_exists, "draftExists": draft_exists,
            }),
        );
        w.assertion(
            "the private answer is not published".into(),
            !raw_exists && !draft_exists,
        )?;
        let run_id = required_text(&secret["runId"], "runId")?;
        let (code, resumed) = cli(w, exe, &[WORKFLOW, "--resume", run_id], Some(&fake))?;
        w.assertion(
            "resume rechecks the same private answer".into(),
            code == 2
                && resumed["stoppedAt"] == stopped_at
                && resumed["jobKey"] == secret["jobKey"],
        )?;
        let steps = observe_steps(w, &f, observations, "stepsAfterPrivateAnswerResume")?;
        w.assertion(
            "each run submits one classifier".into(),
            steps == [CLASSIFIER, CLASSIFIER],
        )
    })
}

pub fn flow_incident_triage_ordinary_words(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-incident-triage-ordinary-words";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let fixture = incident_fixture(&w.checkout()?);
        let mut answer = read_answer(&fixture)?;
        answer["gaps"] = json!([]);
        answer["facts"] = json!("The API token expired during a disk-full incident.");
        answer["findings"][0]["summary"] =
            json!("The report says the API token expired while the disk was full.");
        answer["reply"] = json!("Run a basic check and never paste credentials.\r\n");
        f.answer(CLASSIFIER, &answer)?;

        let adapter_dir = w.dir.join("adapter");
        fs::create_dir_all(adapter_dir.join("data"))?;
        fs::write(
            adapter_dir.join("data/status-task-123.txt"),
            "status for task-123\n",
        )?;
        let adapter = adapter_dir.join("adapter.json");
        write_json(
            &adapter,
            json!({
                "adapterVersion": 1, "product": "Catalog", "owner": "owner",
                "operations": {"status": {
                    "description": "read status",
                    "argv": [node_path()?, fixture.join("product.mjs"), "status", "{id}"],
                    "args": {"id": "task-[0-9]+"},
                }},
            }),
        )?;
        let tmp = w.dir.join("token-service").join("task-7");
        let repo = w.dir.join("task-7-repo");
        fs::rename(&f.repo, &repo)?;
        let input = w.dir.join("args.json");
        write_json(
            &input,
            json!({
                "repo": repo, "incident": "disk-full-2026", "adapter": adapter, "tmp": tmp,
                "report": "Disk full. The API token expired.", "params": {"id": "task-123"},
                "models": models("fake-architect"),
            }),
        )?;
        let (code, result) = cli(
            w,
            exe,
            &[WORKFLOW, "--args", &input.to_string_lossy()],
            None,
        )?;
        w.assertion(
            "ordinary words and paths do not stop the run".into(),
            code == 0 && result["incident"] == "disk-full-2026" && result["state"] == "drafted",
        )?;
        let evidence = read_json(&output_file(w, &result, "evidence")?)?;
        let outcome = &evidence["items"][1]["outcome"];
        observe(w, observations, "substitutedReadOutcome", outcome.clone());
        w.assertion(
            "a task identifier fills the operation's placeholder".into(),
            outcome == "ok",
        )?;
        let excerpt = required_text(&evidence["items"][0]["excerpt"], "report excerpt")?;
        observe(w, observations, "reportExcerpt", json!(excerpt));
        w.assertion(
            "the inbound report is still redacted".into(),
            !excerpt.contains("API token expired"),
        )?;

        let saved = read_json(&tmp.join("rev-1/classification.raw.json"))?;
        observe(
            w,
            observations,
            "savedClassifierWording",
            json!([saved["facts"], saved["reply"]]),
        );
        w.assertion(
            "classifier wording and trailing line ending are retained".into(),
            saved["facts"] == answer["facts"] && saved["reply"] == answer["reply"],
        )?;
        let draft = fs::read_to_string(output_file(w, &result, "draft")?)?;
        let mut sections = draft.split("## Model's wording");
        let actionable = sections.next().unwrap_or_default();
        let wording = sections.next();
        let summary = required_text(&answer["findings"][0]["summary"], "finding summary")?;
        let model_text = [
            required_text(&answer["facts"], "facts")?,
            required_text(&answer["reply"], "reply")?.trim(),
            required_text(&answer["leadLine"], "leadLine")?,
            required_text(&answer["next"]["reason"], "next.reason")?,
            summary,
        ];
        observe(
            w,
            observations,
            "draftSections",
            json!({"actionable": actionable, "wording": wording}),
        );
        w.assertion(
            "the actionable draft excludes model wording".into(),
            model_text.iter().all(|text| !actionable.contains(*text)),
        )?;
        w.assertion(
            "the unchecked section retains the model summary".into(),
            wording.is_some_and(|text| text.contains(summary)),
        )?;
        let steps = observe_steps(w, &f, observations, "stepsAfterDraft")?;
        w.assertion(
            "the classifier is called once".into(),
            steps == [CLASSIFIER],
        )?;
        assert_lock_released(
            w,
            observations,
            &tmp,
            "completion releases the incident lock",
        )
    })
}

pub fn flow_incident_triage_detached(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-incident-triage-detached";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let checkout = w.checkout()?;
        let fake = w.dir.join("incident-fake-codex.mjs");
        fs::copy(checkout.join(FAKE_FLOW), &fake)?;
        let fixture = incident_fixture(&checkout);
        f.answer(CLASSIFIER, &read_answer(&fixture)?)?;

        let adapter_dir = w.dir.join("adapter");
        fs::create_dir_all(adapter_dir.join("data"))?;
        fs::write(
            adapter_dir.join("data/status.txt"),
            "The release is waiting for a process.\n",
        )?;
        fs::write(
            adapter_dir.join("data/processes.refused"),
            "refused by policy\n",
        )?;
        let node = node_path()?;
        let product = fixture.join("product.mjs");
        let adapter = adapter_dir.join("adapter.json");
        write_json(
            &adapter,
            json!({
                "adapterVersion": 1, "product": "Example Catalog", "owner": "product owner", "operator": "operator",
                "operations": {
                    "status": {"description": "read release status", "argv": [node, product, "status"], "provides": ["status"]},
                    "processes": {"description": "read the process", "argv": [node, product, "processes"], "provides": ["other"]},
                },
            }),
        )?;
        let incident = w.dir.join("incident");
        let input = w.dir.join("incident-args.json");
        write_json(
            &input,
            json!({
                "repo": f.repo, "incident": "release-1", "adapter": adapter, "tmp": incident,
                "report": "Release is waiting. password=hunter2-secret", "models": models("fake-architect"),
            }),
        )?;
        let (code, start) = cli(
            w,
            exe,
            &[WORKFLOW, "--args", &input.to_string_lossy(), "--detach"],
            Some(&fake),
        )?;
        w.assertion("the detached run starts".into(), code == 0)?;
        w.assertion(
            "the detached result has a run ID".into(),
            start["runId"].as_str().is_some_and(|id| !id.is_empty()),
        )?;
        let run_id = required_text(&start["runId"], "runId")?;
        let (code, _) = cli(w, exe, &[WORKFLOW, "--resume", run_id], Some(&fake))?;
        w.assertion(
            "another CLI can inspect or resume the same run".into(),
            [0, 2].contains(&code),
        )?;

        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            let (_, status) = cli(w, exe, &["status", run_id], Some(&fake))?;
            match status["status"].as_str() {
                Some("finished") => break status,
                Some("stopped" | "interrupted") => {
                    return Err(io::Error::other(format!("incident stopped: {status}")))
                }
                _ if Instant::now() > deadline => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out after 30000 ms waiting for the incident run to finish",
                    ))
                }
                _ => thread::sleep(Duration::from_millis(25)),
            }
        };
        let result = &status["result"];
        w.assertion(
            "the original run publishes a draft".into(),
            result["runId"] == run_id && result["state"] == "drafted" && result["route"] == "reply",
        )?;

        let evidence_file = output_file(w, result, "evidence")?;
        let evidence = fs::read(&evidence_file)?;
        let bundle: Value = serde_json::from_slice(&evidence)?;
        let classification_file = output_file(w, result, "classification")?;
        let draft_file = output_file(w, result, "draft")?;
        let raw_file = incident.join("rev-1/classification.raw.json");
        let classification = read_json(&classification_file)?;
        let items = bundle["items"]
            .as_array()
            .ok_or_else(|| io::Error::other("missing evidence items"))?;
        let outcomes: Vec<_> = items.iter().map(|item| &item["outcome"]).collect();
        let outcomes = json!(outcomes);
        observe(w, observations, "evidenceOutcomes", outcomes.clone());
        w.assertion(
            "actual product reads and a refusal are recorded".into(),
            outcomes == json!(["ok", "ok", "refused"]),
        )?;

        let mut hashes = Vec::new();
        for path in [&evidence_file, &classification_file, &draft_file, &raw_file] {
            let digest = stamp(path).map_err(|error| io::Error::other(error.to_string()))?;
            hashes.push(digest["sha256"].clone());
        }
        let declared = json!([
            result["evidenceSha256"],
            result["classificationSha256"],
            result["draftSha256"],
            classification["rawSha256"]
        ]);
        let actual = json!(hashes);
        observe(
            w,
            observations,
            "artifactHashes",
            json!({"actual": actual, "declared": declared}),
        );
        w.assertion(
            "the artifact hashes match their bytes".into(),
            actual == declared,
        )?;

        let secret = "hunter2-secret";
        let evidence_has_secret = String::from_utf8_lossy(&evidence).contains(secret);
        observe(
            w,
            observations,
            "evidenceContainsReportSecret",
            json!(evidence_has_secret),
        );
        w.assertion(
            "the report secret is not saved in evidence".into(),
            !evidence_has_secret,
        )?;
        let run_dir = w.zhome.join("flows").join(run_id);
        for (file, assertion) in [
            ("run.json", "the raw report is not saved in run arguments"),
            ("material.json", "material.json contains no report secret"),
            ("events.jsonl", "events.jsonl contains no report secret"),
        ] {
            let has_secret = fs::read_to_string(run_dir.join(file))?.contains(secret);
            observe(
                w,
                observations,
                "runFileContainsReportSecret",
                json!({"file": file, "contains": has_secret}),
            );
            w.assertion(assertion.into(), !has_secret)?;
        }
        let steps = observe_steps(w, &f, observations, "stepsAfterCompletion")?;
        w.assertion(
            "exactly one classifier call ran".into(),
            steps == [CLASSIFIER],
        )?;
        assert_lock_released(
            w,
            observations,
            &incident,
            "the final revision released its own incident lock",
        )
    })
}
