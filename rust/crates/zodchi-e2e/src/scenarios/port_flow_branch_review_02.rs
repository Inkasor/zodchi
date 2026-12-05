use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const AUTHOR: &str = "codex/fake-writer";
const CUT_REVIEW: &[(&str, &str)] = &[("ZODCHI_FLOW_CUT", "submit review")];

pub fn flow_branch_review_resume(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-branch-review-resume";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let cwd = w.dir.clone();
        fs::write(f.repo.join(MATH), FIXED)?;
        let original_head = commit(w, &f, MATH, "fix clamp for review")?;
        fs::write(f.repo.join(OTHER), "local worktree marker outside review\n")?;
        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        f.answer("architecture", &FlowWorld::review("approved", vec![]))?;

        let args = cwd.join("branch.json");
        let claude = json!({"provider": "claude", "model": "opus", "effort": "high"});
        write_args(
            &args,
            &json!({
                "label": "review", "repo": f.repo, "base": f.base, "author": [AUTHOR],
                "architecture": true,
                "models": {
                    "reviewer": {"candidates": [
                        claude,
                        {"provider": "codex", "model": "fake-writer", "effort": "medium"},
                        {"provider": "codex", "model": "fake-reviewer", "effort": "high"},
                    ]},
                    "architect": {"candidates": [
                        claude,
                        {"provider": "codex", "model": "fake-architect", "effort": "high"},
                    ]},
                },
                "context": [MATH],
            }),
        )?;
        let (code, _) = start_review(w, exe, &cwd, &args, CUT_REVIEW)?;
        check(
            w,
            "the model job was submitted before the engine was cut",
            code == 75,
        )?;

        let run = cut_run(w, observations)?;
        let journal = w.zhome.join("flows").join(&run);
        let has_workflow_script = journal.join("workflow.js").try_exists()?;
        observe(
            w,
            observations,
            "workflowScriptExistsAtCut",
            json!(has_workflow_script),
        );
        check(
            w,
            "the native review journal contains data only",
            !has_workflow_script,
        )?;

        commit(w, &f, OTHER, "move the checkout after pinning")?;
        let (code, done) = flow(w, exe, &cwd, &["branch-review", "--resume", &run], &[])?;
        equal(
            w,
            "the pinned range was reviewed under the original run ID",
            json!([
                code,
                done["runId"],
                done["version"],
                done["head"],
                done["files"],
                done["approved"]
            ]),
            json!([0, run, "2", original_head, [MATH], true]),
        )?;
        let models = &done["models"];
        equal(
            w,
            "reviewer and architect are distinct from the authors and each other",
            json!([models["reviewer"]["model"], models["architect"]["model"]]),
            json!(["fake-reviewer", "fake-architect"]),
        )?;
        equal(
            w,
            "both review roles use the Codex fallback when Claude is disabled",
            json!([
                models["reviewer"]["provider"],
                models["architect"]["provider"]
            ]),
            json!(["codex", "codex"]),
        )?;
        for role in ["reviewer", "architect"] {
            let reason =
                format!("{role} claude/opus: Claude is not an executor of this run: not enabled");
            check(
                w,
                &format!("the pinned picks explain why the {role} skipped Claude"),
                models["skipped"]
                    .as_array()
                    .is_some_and(|reasons| reasons.iter().any(|item| contains(item, &reason))),
            )?;
        }
        let (_, status) = flow(w, exe, &cwd, &["status", &run], &[])?;
        equal(
            w,
            "any CLI reads the same result",
            json!([
                status["workflow"],
                status["status"],
                status["result"]["head"]
            ]),
            json!(["branch-review", "finished", original_head]),
        )?;
        let steps = observed_steps(w, observations, &f, "stepsAfterResume")?;
        equal(
            w,
            "the recovery spent no duplicate model turn",
            steps,
            json!(["review", "architecture"]),
        )?;
        let log = observed_text(
            w,
            observations,
            "turnLogAfterResume",
            &f.codex.join("fake-turns.jsonl"),
        )?;
        check(
            w,
            "only pinned material reaches the model",
            !log.contains("local worktree marker") && log.contains(&original_head),
        )
    })
}

pub fn flow_branch_review_omit_data(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-branch-review-omit-data";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        const FILE: &str = "test/frozen.json";
        const CONTEXT: &str = "review-context.md";
        const MARKER: &str = "FROZEN_DATA_VALUE_";
        const READ_FIXTURE: &str = r#"node -e 'const f = require("node:fs").readFileSync("test/frozen.json", "utf8"); if (!f.includes("FROZEN_DATA_VALUE_")) process.exit(5); console.log("frozen fixture checked");'"#;

        let f = FlowWorld::create(w)?;
        let payload = format!(
            "{}\n",
            json!({"expected": format!("{MARKER}{}", "x".repeat(396 * 1024))})
        );
        fs::write(f.repo.join(CONTEXT), "a".repeat(140 * 1024))?;
        let base = commit(w, &f, CONTEXT, "add review context")?;
        fs::write(f.repo.join(MATH), FIXED)?;
        fs::write(f.repo.join(FILE), &payload)?;
        git(&f.repo, &["add", "--", MATH, FILE])?;
        fixture_commit(&f.repo, &["-qm", "fix clamp with a frozen fixture"])?;
        let head = git_probe(w, &f, &["rev-parse", "HEAD"])?;
        let blob = git_probe(w, &f, &["rev-parse", &format!("{head}:{FILE}")])?;

        let args = w.dir.join("branch.json");
        let plan = json!({
            "label": "review-data", "repo": f.repo, "base": base, "head": head,
            "author": [AUTHOR], "context": [CONTEXT],
        });
        let start = |w: &mut World, extra: &[(&str, Value)], env: &[(&str, &str)]| {
            let mut input = plan.clone();
            for (key, value) in extra {
                input[*key] = value.clone();
            }
            write_args(&args, &input)?;
            start_review(w, exe, &f.repo, &args, env)
        };

        let (code, overflow) = start(w, &[], &[])?;
        check(
            w,
            "a size refusal names the largest file and the actual gateway limit",
            code == 2
                && contains(&overflow["refused"], FILE)
                && contains(&overflow["refused"], "524288"),
        )?;
        let (code, outside) = start(w, &[("exclude", json!([OTHER]))], &[])?;
        check(
            w,
            "an exclusion must name a changed path",
            code == 2 && contains(&outside["refused"], OTHER),
        )?;
        let (code, conflict) = start(
            w,
            &[("exclude", json!([FILE])), ("context", json!([FILE]))],
            &[],
        )?;
        check(
            w,
            "the same path cannot supply context and be excluded",
            code == 2 && contains(&conflict["refused"], FILE),
        )?;
        let steps = observed_steps(w, observations, &f, "stepsAfterRefusals")?;
        equal(w, "refused arguments spend no turns", steps, json!([]))?;

        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        fs::write(f.repo.join(FILE), "{\"not\":\"the committed fixture\"}\n")?;
        let (code, _) = start(
            w,
            &[
                ("exclude", json!([FILE])),
                ("checks", json!(["node --check src/math.mjs"])),
                ("verify", json!([READ_FIXTURE, "git rev-parse HEAD"])),
            ],
            CUT_REVIEW,
        )?;
        check(
            w,
            "the review was submitted before a simulated interruption",
            code == 75,
        )?;

        let run = cut_run(w, observations)?;
        let (code, result) = flow(w, exe, &f.repo, &["branch-review", "--resume", &run], &[])?;
        let omitted = &result["excludedDiff"][0];
        let includes_file = result["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file.as_str() == Some(FILE)));
        equal(
            w,
            "the final review names the same commit and exact omitted blob",
            json!([
                code,
                result["head"],
                includes_file,
                omitted["path"],
                omitted["after"]["blob"],
                omitted["after"]["bytes"]
            ]),
            json!([0, head, true, FILE, blob, payload.len()]),
        )?;
        let verification = &result["verification"];
        let tree = git_probe(w, &f, &["rev-parse", &format!("{head}^{{tree}}")])?;
        equal(
            w,
            "branch-review verifies the exact pinned head, including the omitted file",
            json!([
                verification["ok"],
                verification["tree"],
                verification["head"],
                exit_codes(verification)
            ]),
            json!([true, tree, head, [0, 0, 0]]),
        )?;

        let journal = w.zhome.join("flows").join(&run).join("events.jsonl");
        let events = fs::read_to_string(journal)?;
        let events: Vec<Value> = events
            .trim()
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let verify_starts: Vec<_> = events
            .iter()
            .filter(|event| event["kind"] == "check started" && event["step"] == "verify")
            .collect();
        observe(
            w,
            observations,
            "verificationStartsAfterResume",
            json!(verify_starts),
        );
        check(
            w,
            "resuming does not execute completed checks again",
            verify_starts.len() == 3,
        )?;
        let steps = observed_steps(w, observations, &f, "stepsAfterResume")?;
        equal(w, "resume reuses the review turn", steps, json!(["review"]))?;
        let log = observed_text(
            w,
            observations,
            "turnLogAfterResume",
            &f.codex.join("fake-turns.jsonl"),
        )?;
        check(
            w,
            "the reviewer receives the fixture manifest and full code diff",
            log.contains("excluded-diff.json")
                && log.contains(FILE)
                && log.contains(&blob)
                && log.contains(MATH)
                && !log.contains(&format!("{MARKER}{}", "x".repeat(32))),
        )?;
        check(
            w,
            "the reviewer sees real check output",
            log.contains("verification.json") && log.contains("frozen fixture checked"),
        )?;
        let turn: Value = serde_json::from_str(log.trim())?;
        let prompt = turn["prompt"]
            .as_str()
            .ok_or_else(|| invalid("missing fake turn prompt"))?;
        let evidence = prompt
            .split_once("<attachment path=\"verification.json\">\n")
            .and_then(|(_, text)| text.split_once("\n</attachment>"))
            .map(|(data, _)| data)
            .ok_or_else(|| invalid("missing verification attachment in review prompt"))?;
        let review_evidence: Value = serde_json::from_str(evidence)?;
        // The excerpt starts with its log header line; the command's own output follows.
        let output = review_evidence["commands"][2]["output"]
            .as_str()
            .map(|text| text.split_once("]\n").map_or(text, |(_, body)| body));
        observe(w, observations, "pinnedCommitCheckOutput", json!(output));
        check(
            w,
            "the check's own Git output identifies the original commit",
            output.map(str::trim) == Some(head.as_str()),
        )?;

        let (code, failed) = start(
            w,
            &[
                ("exclude", json!([FILE])),
                ("checks", json!(["node -e 'process.exit(7)'"])),
                ("verify", json!(["git rev-parse HEAD"])),
            ],
            &[],
        )?;
        let steps = observed_steps(w, observations, &f, "stepsAfterFailedCheck")?;
        equal(
            w,
            "a failed check stops before the next command and reviewer",
            json!([
                code,
                failed["stoppedAt"],
                exit_codes(&failed["verification"]),
                steps
            ]),
            json!([2, "checks failed at verify", [7], ["review"]]),
        )
    })
}

pub fn flow_branch_review_ignore_gate(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-branch-review-ignore-gate";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        fs::write(
            f.repo.join(".gitignore"),
            "!.agent-tmp/\n!.agent-tmp/gateway/\n",
        )?;
        fs::write(f.repo.join(MATH), FIXED)?;
        fixture_commit(&f.repo, &["-qm", "fix clamp", "--", MATH])?;
        let args = w.dir.join("branch.json");
        write_args(
            &args,
            &json!({
                "label": "review-ignore", "repo": f.repo, "base": f.base, "author": [AUTHOR],
            }),
        )?;
        let (code, result) = start_review(w, exe, &f.repo, &args, &[])?;
        let steps = observed_steps(w, observations, &f, "stepsAfterIgnoreRefusal")?;
        equal(
            w,
            "the missing ignore rule leaves no run",
            json!([code, result["runId"], steps]),
            json!([2, null, []]),
        )?;
        check(
            w,
            "the local Git prerequisite is reported in the gate",
            contains(&result["refused"], "does not ignore .agent-tmp/"),
        )
    })
}

pub fn flow_branch_review_source(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-branch-review-source";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let change = f.modify_from(MATH, STUB, FIXED)?;
        f.answer(
            "write",
            &FlowWorld::patch(vec![change], "clamp keeps x in range"),
        )?;
        f.answer(
            "review 1",
            &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F35")]),
        )?;
        let args = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
        f.args(&args, &json!({"rounds": 1}))?;
        let (code, waiting) = f.run(w, exe, &args, &[])?;
        let waiting = waiting.unwrap_or(Value::Null);
        let source_run = waiting["runId"]
            .as_str()
            .ok_or_else(|| invalid("missing source run ID"))?
            .to_owned();
        let (status_code, status) = f.status(w, exe, &source_run, &[])?;
        let status = status.unwrap_or(Value::Null);
        check(
            w,
            "the source waits at the review limit with an expert answer form",
            code == 2
                && status_code == 0
                && waiting["status"] == "waiting"
                && waiting["stoppedAt"] == "review round limit"
                && status["reason"] == "review round limit"
                && contains(&status["question"], "F35")
                && contains(
                    &status["answerForm"]["template"],
                    "model: <provider model effort>",
                )
                && contains(
                    &status["answerForm"]["template"],
                    "direction: <one sentence>",
                ),
        )?;
        f.answer(
            "expert round",
            &FlowWorld::patch(
                vec![f.modify_from(MATH, FIXED, &format!("// Reviewed.\n{FIXED}"))?],
                "add a review comment",
            ),
        )?;
        f.answer(
            "review 2",
            &FlowWorld::review("blocked", vec![FlowWorld::finding("F35")]),
        )?;
        let reply = w.dir.join("round-limit-answer.txt");
        fs::write(
            &reply,
            "expert\nmodel: codex fake-expert high\ndirection: Review the finding.",
        )?;
        let (code, answer) = flow(
            w,
            exe,
            &f.repo,
            &["reply", &source_run, "--file", &reply.to_string_lossy()],
            &[],
        )?;
        check(
            w,
            "the expert round answer is recorded",
            code == 0 && answer["status"] == "ready",
        )?;
        let (code, original) = f.resume(w, exe, &source_run, &[])?;
        let original = original.unwrap_or(Value::Null);
        let (status_code, status) = f.status(w, exe, &source_run, &[])?;
        let status = status.unwrap_or(Value::Null);
        check(
            w,
            "the blocked expert review waits for the owner at the round limit",
            code == 2
                && original["verdict"] == "blocked"
                && original["status"] == "waiting"
                && original["stoppedAt"] == "review round limit"
                && status_code == 0
                && status["reason"] == "review round limit"
                && contains(&status["question"], "blocked")
                && contains(&status["question"], "expert round was used")
                && contains(&status["question"], "F35")
                && status["answerForm"]["options"] == json!([])
                && status["answerForm"]["closeCommand"].is_array(),
        )?;
        equal(
            w,
            "the expert package records screening and has no agent workspace",
            original["screening"].clone(),
            json!({"brief": "screened", "files": "screened", "agentWorkspace": null}),
        )?;
        let (close_code, closed) = flow(
            w,
            exe,
            &f.repo,
            &[
                "close",
                &source_run,
                "--reason",
                "Owner stopped after review",
            ],
            &[],
        )?;
        check(
            w,
            "the owner closes the unapproved package before successor review",
            close_code == 0
                && closed["status"] == "closed"
                && closed["verdict"] == "closed"
                && closed["approved"] == false
                && closed["stoppedAt"] == "stop rule: 1 review rounds without approval",
        )?;
        let args = w.dir.join("rereview.json");
        let review_only = |w: &mut World, head: &str, verification_run: Option<&str>| {
            let mut input = json!({
                "label": "rereview", "repo": f.repo, "sourceRun": source_run, "head": head,
            });
            if let Some(run) = verification_run {
                input["verificationRun"] = json!(run);
            }
            write_args(&args, &input)?;
            start_review(w, exe, &f.repo, &args, &[])
        };
        fs::write(
            f.repo.join(MATH),
            format!("// Keeps each value in range.\n{FIXED}"),
        )?;
        let corrected = commit(w, &f, MATH, "follow-up")?;
        fs::write(f.repo.join(OTHER), "// outside package\n")?;
        let unrelated = commit(w, &f, OTHER, "follow-up")?;

        let corrected_tree = git_probe(w, &f, &["rev-parse", &format!("{corrected}^{{tree}}")])?;
        let last_checked_tree = original["rounds"]
            .as_array()
            .and_then(|rounds| rounds.last())
            .and_then(|round| round["checks"]["tree"].as_str())
            .ok_or_else(|| invalid("missing last source round checked tree"))?;
        let (code, stale) = review_only(w, &corrected, Some(&source_run))?;
        check(
            w,
            "checks from a different tree are refused",
            original["rounds"].as_array().is_some_and(|rounds| {
                rounds.len() == 2
                    && rounds.iter().all(|round| {
                        round["checks"]["ok"] == true
                            && round["checks"]["tree"]
                                .as_str()
                                .is_some_and(|tree| tree != corrected_tree)
                    })
            }) && code == 2
                && contains(&stale["refused"], "no passing checks for tree")
                && contains(&stale["refused"], last_checked_tree)
                && contains(&stale["refused"], &corrected_tree),
        )?;
        let (_, outside) = review_only(w, &unrelated, None)?;
        check(
            w,
            "diffs containing another package are refused before review",
            contains(&outside["refused"], "src/other.mjs is outside"),
        )?;
        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        let (code, review) = review_only(w, &corrected, None)?;
        equal(
            w,
            "the original base and exact correction are fixed, with an independent reviewer",
            json!([
                code,
                review["sourceRun"],
                review["base"],
                review["head"],
                review["models"]["reviewer"]["model"]
            ]),
            json!([0, source_run, f.base, corrected, "fake-reviewer"]),
        )?;
        let review_run = review["runId"]
            .as_str()
            .ok_or_else(|| invalid("missing successor review run ID"))?;
        let material_path = w.zhome.join("flows").join(review_run).join("material.md");
        let material = observed_text(w, observations, "successorReviewMaterial", &material_path)?;
        check(
            w,
            "the reviewer sees the original change, correction, brief and findings",
            material.contains("F35 important")
                && material.contains("Make clamp(x, lo, hi)")
                && material.contains(STUB.trim_end())
                && material.contains("Keeps each value in range")
                && !material.contains("outside package"),
        )?;
        let steps = observed_steps(w, observations, &f, "stepsAfterSuccessorReview")?;
        equal(
            w,
            "the successor review starts no writer and rejected inputs spend no calls",
            steps,
            json!(["write", "review 1", "expert round", "review 2", "review"]),
        )
    })
}

fn write_args(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn start_review(
    w: &mut World,
    exe: &Path,
    cwd: &Path,
    args: &Path,
    env: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    flow(
        w,
        exe,
        cwd,
        &["branch-review", "--args", &args.to_string_lossy()],
        env,
    )
}

fn flow(
    w: &mut World,
    exe: &Path,
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    let argv = std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let (code, stdout, _) = w.command_with_env(exe, &argv, cwd, env)?;
    // The interrupted process may have no JSON result. Assertions inspect the results that require it.
    Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
}

fn commit(w: &mut World, f: &FlowWorld, path: &str, message: &str) -> io::Result<String> {
    git(&f.repo, &["add", "--", path])?;
    fixture_commit(&f.repo, &["-qm", message])?;
    git_probe(w, f, &["rev-parse", "HEAD"])
}

fn git_probe(w: &mut World, f: &FlowWorld, args: &[&str]) -> io::Result<String> {
    let mut argv = vec!["-C".into(), f.repo.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    let (code, stdout, stderr) = w.command(Path::new("git"), &argv, &f.repo)?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "git {} failed ({code}): {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(stdout.trim().to_owned())
}

fn cut_run(w: &World, observations: &mut Observations) -> io::Result<String> {
    let directory = w.zhome.join("flows");
    let entries = fs::read_dir(&directory)?.collect::<io::Result<Vec<_>>>()?;
    let run = entries
        .into_iter()
        .map(|entry| entry.file_name())
        .min()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no review journal after the cut"))?
        .into_string()
        .map_err(|_| invalid("non-UTF-8 review journal name"))?;
    observe(w, observations, "runIdAtCut", json!(run));
    Ok(run)
}

fn observed_steps(
    w: &World,
    observations: &mut Observations,
    f: &FlowWorld,
    name: &str,
) -> io::Result<Value> {
    let steps = json!(f.steps()?);
    observe(w, observations, name, steps.clone());
    Ok(steps)
}

fn observed_text(
    w: &World,
    observations: &mut Observations,
    name: &str,
    path: &Path,
) -> io::Result<String> {
    let text = fs::read_to_string(path)?;
    observe(w, observations, name, json!(text));
    Ok(text)
}

fn exit_codes(verification: &Value) -> Option<Vec<&Value>> {
    verification["evidence"]
        .as_array()
        .map(|evidence| evidence.iter().map(|check| &check["exitCode"]).collect())
}

fn contains(value: &Value, needle: &str) -> bool {
    value.as_str().is_some_and(|text| text.contains(needle))
}

fn invalid(detail: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, detail)
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    w.assertion(name.into(), passed)
}

fn equal(w: &mut World, name: &str, actual: Value, expected: Value) -> io::Result<()> {
    check(w, name, actual == expected)
}
