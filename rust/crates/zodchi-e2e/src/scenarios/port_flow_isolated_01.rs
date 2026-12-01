use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED},
    harness::World,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const PATCH_SUMMARY: &str = "clamp keeps x in range";

pub fn flow_isolated_stops(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-isolated-stops";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let math_file = f.repo.join(MATH);
        let original = fs::read_to_string(&math_file)?;
        let before = checkout(w, &f, observations, "checkoutBefore")?;

        f.answer(
            "write",
            &FlowWorld::patch(
                vec![f.modify_from(MATH, &original, "export const clamp = () => 9;\n")?],
                PATCH_SUMMARY,
            ),
        )?;
        let (code, failed) = run_package(w, &f, exe, 1, json!({"isolated": true, "fixes": 0}))?;
        let after_failure = checkout(w, &f, observations, "checkoutAfterFailedChecks")?;
        w.assertion(
            "failed checks never publish the candidate".into(),
            code == 2 && after_failure == before,
        )?;
        assert_limit(w, &f, exe, &failed, "check fix limit", "fix <1..3>")?;
        close_package(w, &f, exe, &failed)?;

        f.answer(
            "write",
            &FlowWorld::patch(vec![f.modify_from(MATH, &original, FIXED)?], PATCH_SUMMARY),
        )?;
        f.answer(
            "review 1",
            &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
        )?;
        let (code, rejected) = run_package(w, &f, exe, 2, json!({"isolated": true, "rounds": 1}))?;
        let after_rejection = checkout(w, &f, observations, "checkoutAfterRejection")?;
        w.assertion(
            "rejected candidate stays private".into(),
            code == 2 && rejected["verdict"] == "changes_requested" && after_rejection == before,
        )?;
        let (code, _) = apply_package(w, &f, exe, &rejected)?;
        w.assertion("application requires approval".into(), code == 2)?;
        assert_limit(w, &f, exe, &rejected, "review round limit", "expert")?;
        close_package(w, &f, exe, &rejected)?;

        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let (code, ready) = run_package(w, &f, exe, 3, json!({"isolated": true}))?;
        w.assertion(
            "another candidate is approved on the same base".into(),
            code == 0,
        )?;
        fs::write(
            &math_file,
            format!("// Committed on the target after review.\n{original}"),
        )?;
        git(&f.repo, &["add", "--", MATH])?;
        fixture_commit(&f.repo, &["-qm", "move the target after review"])?;
        let moved = checkout(w, &f, observations, "checkoutAfterTargetMove")?;

        let (code, drift) = apply_package(w, &f, exe, &ready)?;
        let reason = drift["reason"].as_str().unwrap_or_default();
        w.assertion(
            "application identifies the changed target".into(),
            reason.contains("target branch moved"),
        )?;
        w.assertion(
            "application refuses and names the overlapping file".into(),
            code == 2 && reason.contains(MATH),
        )?;
        let after_drift = checkout(w, &f, observations, "checkoutAfterDriftRefusal")?;
        w.assertion(
            "application after branch drift changes neither files nor the index".into(),
            after_drift == moved,
        )
    })
}

pub fn flow_isolated_successor(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-isolated-successor";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let math_file = f.repo.join(MATH);
        let original = fs::read_to_string(&math_file)?;
        let other_original = fs::read_to_string(f.repo.join(OTHER))?;
        observe(w, observations, "mathBeforeCorrection", json!(original));
        f.answer(
            "write",
            &FlowWorld::patch(
                vec![
                    f.modify_from(MATH, &original, FIXED)?,
                    f.modify_from(OTHER, &other_original, "// inherited change\n")?,
                ],
                PATCH_SUMMARY,
            ),
        )?;
        f.answer(
            "review 1",
            &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F17")]),
        )?;
        let (_, first) = run_package(
            w,
            &f,
            exe,
            1,
            json!({"isolated": true, "rounds": 1, "files": [MATH, OTHER]}),
        )?;
        w.assertion(
            "the original findings and candidate are retained".into(),
            first["verdict"] == "changes_requested",
        )?;
        assert_limit(w, &f, exe, &first, "review round limit", "expert")?;
        let source_run = run_id(&first)?;
        let closed = close_package(w, &f, exe, &first)?;
        w.assertion(
            "closing retains the candidate and the original finding".into(),
            closed["candidate"] == first["candidate"]
                && closed["openFindings"].as_array().is_some_and(|findings| {
                    findings.iter().any(|finding| {
                        finding
                            .as_str()
                            .is_some_and(|text| text.contains("F17 important"))
                    })
                }),
        )?;
        let correction = format!("// clarify the clamping contract\n{FIXED}");
        f.answer(
            "write",
            &json!({
                "status": "done",
                "flowWrites": { (MATH): correction },
                "summary": "close the prior finding",
                "criteria": [],
                "questions": [],
                "changedFiles": [],
                "checks": [],
            }),
        )?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let (_, refused) = run_package(
            w,
            &f,
            exe,
            2,
            json!({
                "label": "correction", "isolated": true, "sourceRun": source_run, "files": [OTHER],
            }),
        )?;
        w.assertion(
            "the next package claims all inherited edits".into(),
            refused["refused"]
                .as_str()
                .is_some_and(|reason| reason.contains(&format!("Claim {MATH}"))),
        )?;
        let (code, fixed) = run_package(
            w,
            &f,
            exe,
            3,
            json!({"label": "correction", "mode": "agent", "isolated": true,
                "sourceRun": source_run, "files": [MATH, OTHER]}),
        )?;
        let retained_commit = first["candidate"]["commit"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing retained candidate commit"))?;
        let math_after = fs::read_to_string(math_file)?;
        observe(w, observations, "mathAfterCorrection", json!(math_after));
        w.assertion(
            "the correction uses the retained commit and preserves the live checkout".into(),
            code == 0
                && fixed["sourceRun"] == source_run
                && fixed["seed"] == retained_commit
                && math_after == original,
        )?;

        let turns = fs::read_to_string(f.codex.join("fake-turns.jsonl"))?;
        let turns = turns
            .trim()
            .split('\n')
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()?;
        let review = turns
            .last()
            .and_then(|turn| turn["prompt"].as_str())
            .ok_or_else(|| io::Error::other("missing final review prompt"))?;
        observe(w, observations, "reviewPrompt", json!(review));
        w.assertion(
            "the reviewer sees the earlier finding and cumulative diff".into(),
            review.contains("F17 important")
                && review.contains("previous-package.json")
                && review.contains(original.trim())
                && review.contains("clarify the clamping contract"),
        )?;
        let delta = review
            .split_once("<attachment path=\"source-delta.json\">\n")
            .and_then(|(_, rest)| rest.split_once("\n</attachment>"))
            .map(|(body, _)| body)
            .ok_or_else(|| io::Error::other("missing source-delta.json review attachment"))?;
        let delta: Value = serde_json::from_str(delta)?;
        observe(w, observations, "sourceDelta", delta.clone());
        let changed_entries = delta["changedSinceSeed"].as_array().map(Vec::as_slice);
        w.assertion(
            "the reviewer can distinguish exact inherited paths from the correction".into(),
            delta["seed"] == retained_commit
                && matches!(changed_entries, Some([entry]) if entry["path"] == MATH)
                && delta["inheritedUnchanged"] == json!([OTHER]),
        )?;
        let (code, _) = apply_package(w, &f, exe, &fixed)?;
        w.assertion("the cumulative correction can be applied".into(), code == 0)
    })
}

pub fn flow_provider_safety_block(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-provider-safety-block";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        f.answer(
            "write",
            &json!({"flowError": {
                "message": "This content was flagged for possible cybersecurity risk. Fixture provider reply."
            }}),
        )?;
        let (code, end) = run_package(w, &f, exe, 1, json!({"isolated": true}))?;
        w.assertion("a provider refusal stops the flow".into(), code == 2)?;
        let run = run_id(&end);
        w.assertion("the stopped run has a journal ID".into(), run.is_ok())?;
        let run = run?;

        let (_, status) = f.status(w, exe, run, &[])?;
        let status = status.unwrap_or(Value::Null);
        w.assertion(
            "the transport refusal has distinct evidence".into(),
            status["safetyBlock"]["step"] == "write",
        )?;
        w.assertion(
            "the code package settles and releases its claim".into(),
            status["status"] == "finished" && status["result"]["verdict"] == "blocked",
        )?;

        let (code, handoff) = f.status(w, exe, run, &["--handoff".into()])?;
        let handoff = handoff.unwrap_or(Value::Null);
        w.assertion(
            "surface the precise provider refusal in the handoff".into(),
            code == 0
                && handoff["safetyBlock"]["step"] == "write"
                && handoff["safetyBlock"]["provider"] == "codex",
        )?;
        w.assertion(
            "handoff has no raw provider prose".into(),
            !handoff.to_string().contains("Fixture provider reply"),
        )?;

        let (code, resume) = f.command(
            w,
            exe,
            &[
                "code-package".into(),
                "--resume".into(),
                run.into(),
                "--rerun".into(),
                "write".into(),
                "--detach".into(),
            ],
            &[],
        )?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterRerun", json!(steps));
        w.assertion(
            "the same pinned request is never reissued through a workflow rerun".into(),
            code == 2
                && resume.unwrap_or(Value::Null)["safetyBlock"]["step"] == "write"
                && steps == ["write"],
        )
    })
}

fn checkout(
    w: &World,
    f: &FlowWorld,
    observations: &mut Observations,
    name: &str,
) -> io::Result<Value> {
    let head = git(&f.repo, &["rev-parse", "HEAD"])?;
    let math = fs::read_to_string(f.repo.join(MATH))?;
    let status = git(&f.repo, &["status", "--porcelain"])?;
    let snapshot = json!([head, math, status]);
    observe(w, observations, name, snapshot.clone());
    Ok(snapshot)
}

fn run_package(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    attempt: u8,
    args: Value,
) -> io::Result<(i32, Value)> {
    let file = w
        .dir
        .join(format!("args-00000000-0000-4000-8000-{attempt:012}.json"));
    f.args(&file, &args)?;
    let (code, result) = f.run(w, exe, &file, &[])?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn run_id(result: &Value) -> io::Result<&str> {
    result["runId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| io::Error::other("missing flow run ID"))
}

fn assert_limit(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    result: &Value,
    reason: &str,
    answer: &str,
) -> io::Result<()> {
    let (code, status) = f.status(w, exe, run_id(result)?, &[])?;
    let status = status.unwrap_or(Value::Null);
    let question = status["question"].as_str().unwrap_or_default();
    let form = status["answerForm"]["template"]
        .as_str()
        .unwrap_or_default();
    w.assertion(
        format!("{reason} waits for an owner decision"),
        code == 0
            && result["status"] == "waiting"
            && status["status"] == "waiting"
            && status["reason"] == reason
            && question.contains("close")
            && (if reason == "check fix limit" {
                result["stoppedAt"] == "check fix limit at checks 1"
                    && question.contains("fix 1")
                    && question.contains("fix 3")
            } else {
                result["stoppedAt"] == "review round limit"
                    && question.contains("After 1 review rounds")
                    && question.contains("accept")
            })
            && form.contains(answer)
            && form.contains("direction: <one sentence>")
            && f.claim()?.is_some_and(|claim| claim["status"] == "open"),
    )
}

fn close_package(w: &mut World, f: &FlowWorld, exe: &Path, result: &Value) -> io::Result<Value> {
    let (code, closed) = f.command(
        w,
        exe,
        &[
            "close".into(),
            run_id(result)?.into(),
            "--reason".into(),
            "Owner stopped this candidate".into(),
        ],
        &[],
    )?;
    let closed = closed.unwrap_or(Value::Null);
    w.assertion(
        "the owner closes the waiting candidate and releases its claim".into(),
        code == 0
            && closed["status"] == "closed"
            && f.claim()?.is_some_and(|claim| claim["status"] == "closed"),
    )?;
    Ok(closed)
}

fn apply_package(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    result: &Value,
) -> io::Result<(i32, Value)> {
    let (code, result) = f.command(w, exe, &["apply".into(), run_id(result)?.into()], &[])?;
    Ok((code, result.unwrap_or(Value::Null)))
}
