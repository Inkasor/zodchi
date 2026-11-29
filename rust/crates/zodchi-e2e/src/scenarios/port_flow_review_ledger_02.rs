use super::{observe, record_flow};
use crate::flow_world::{FlowWorld, FIXED};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const MATH: &str = "src/math.mjs";
const PATCH_SUMMARY: &str = "clamp keeps x in range";
const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";

pub fn flow_review_ledger_continue_writer_gap(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-continue-writer-gap";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let flow = FlowWorld::create(w)?;
        let original = fs::read_to_string(flow.repo.join(MATH))?;
        let versions = [
            FIXED.to_owned(),
            format!("// fix 1\n{FIXED}"),
            format!("// fix 2\n{FIXED}"),
            format!("// fix 3\n{FIXED}"),
            format!("// fix 4\n{FIXED}"),
        ];
        answer_patch(&flow, "write", &original, &versions[0])?;
        for round in 1..=3 {
            flow.answer(&format!("review {round}"), &review_findings(&["F1"]))?;
            answer_patch(
                &flow,
                &format!("close {round}"),
                &versions[round - 1],
                &versions[round],
            )?;
        }
        flow.answer("review 4", &writer_gap())?;
        answer_patch(&flow, "close 4", &versions[3], &versions[4])?;
        flow.answer("review 5", &FlowWorld::review("approved", vec![]))?;

        let args = w.dir.join(ARGS_FILE);
        flow.args(&args, &json!({"isolated": true, "rounds": 6}))?;
        let (_, stopped) = flow.run(w, exe, &args, &[])?;
        let stopped = stopped.unwrap_or(Value::Null);
        w.assertion(
            "the first convergence decision is requested".into(),
            stopped["status"] == "waiting" && stopped["stoppedAt"] == "not-converging",
        )?;

        let claim = flow.claim()?.unwrap_or(Value::Null);
        observe(w, observations, "claimRunId", claim["run"].clone());
        let run_id = claim["run"].as_str().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the package claim has no run ID",
            )
        })?;
        let reply_file = w.dir.join("continue-writer-gap-answer.txt");
        fs::write(&reply_file, "continue")?;
        observe(
            w,
            observations,
            "continueReplyBytes",
            json!(fs::read(&reply_file)?),
        );
        let (code, _) = flow.command(
            w,
            exe,
            &[
                "reply".into(),
                run_id.into(),
                "--file".into(),
                reply_file.to_string_lossy().into_owned(),
            ],
            &[],
        )?;
        w.assertion("continue is recorded".into(), code == 0)?;

        let (code, resumed) = flow.resume(w, exe, run_id, &[])?;
        let steps = flow.steps()?;
        observe(w, observations, "stepsAfterResume", json!(steps));
        w.assertion(
            "the writer is asked to close the gap before another convergence decision".into(),
            steps.iter().any(|step| step == "close 4"),
        )?;
        w.assertion(
            "the candidate is approved after the writer closes the gap and review succeeds".into(),
            code == 0 && resumed.unwrap_or(Value::Null)["approved"] == true,
        )
    })
}

pub fn flow_review_ledger_unused_id(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-unused-id";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let flow = FlowWorld::create(w)?;
        let original = fs::read_to_string(flow.repo.join(MATH))?;
        let first = format!("// first fix\n{FIXED}");
        let second = format!("// second fix\n{FIXED}");
        let third = format!("// third fix\n{FIXED}");
        let mut deferred = FlowWorld::finding("F2");
        deferred["location"] = json!("src/other.mjs:1");
        answer_patch(&flow, "write", &original, FIXED)?;
        flow.answer("review 1", &review_findings(&["F1", "F4"]))?;
        answer_patch(&flow, "close 1", FIXED, &first)?;
        flow.answer(
            "review 2",
            &FlowWorld::review(
                "changes_requested",
                vec![FlowWorld::finding("F1"), deferred],
            ),
        )?;
        answer_patch(&flow, "close 2", &first, &second)?;
        flow.answer("review 3", &review_findings(&["F1"]))?;
        answer_patch(&flow, "close 3", &second, &third)?;
        flow.answer("review 4", &review_findings(&["F3"]))?;

        let args = w.dir.join(ARGS_FILE);
        flow.args(&args, &json!({"isolated": true, "rounds": 4}))?;
        let (_, result) = flow.run(w, exe, &args, &[])?;
        let result = result.unwrap_or(Value::Null);
        let approval_is_falsy = match &result["approved"] {
            Value::Null | Value::Bool(false) => true,
            Value::Number(number) => number.as_f64() == Some(0.0),
            Value::String(text) => text.is_empty(),
            _ => false,
        };
        w.assertion(
            "the new regression blocks approval".into(),
            approval_is_falsy,
        )?;
        let closed_state = finding(&result, "F2")
            .and_then(|row| row["history"].as_array())
            .and_then(|history| history.last())
            .map(|entry| &entry["state"]);
        let new_deferred = finding(&result, "F3").map(|row| &row["deferred"]);
        w.assertion(
            "the closed deferred ID and new regression remain distinct".into(),
            closed_state.and_then(Value::as_str) == Some("closed")
                && new_deferred.and_then(Value::as_bool) == Some(false),
        )?;

        let log = fs::read_to_string(flow.codex.join("fake-turns.jsonl"))?;
        let calls = log
            .trim()
            .split('\n')
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()?;
        let prompt = calls
            .iter()
            .find(|call| call["step"] == "review 4")
            .and_then(|call| call["prompt"].as_str())
            .unwrap_or_default();
        let used_ids: Option<Value> = prompt
            .split_once("<attachment path=\"used-finding-ids.json\">\n")
            .and_then(|(_, tail)| tail.split_once("\n</attachment>"))
            .filter(|(contents, _)| !contents.is_empty())
            .map(|(contents, _)| serde_json::from_str(contents))
            .transpose()?;
        let used_ids = used_ids.unwrap_or(Value::Null);
        observe(w, observations, "usedFindingIdsAtReview4", used_ids.clone());
        let reserves_f2 = match &used_ids {
            Value::Array(ids) => ids.iter().any(|id| id == "F2"),
            Value::String(ids) => ids.contains("F2"),
            _ => false,
        };
        w.assertion(
            "the reviewer sees the closed deferred ID as reserved".into(),
            reserves_f2,
        )
    })
}

pub fn flow_review_ledger_gap_after_flat_count(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-gap-after-flat-count";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let flow = FlowWorld::create(w)?;
        let original = fs::read_to_string(flow.repo.join(MATH))?;
        let first = format!("// first fix\n{FIXED}");
        let second = format!("// second fix\n{FIXED}");
        answer_patch(&flow, "write", &original, FIXED)?;
        flow.answer("review 1", &review_findings(&["F1"]))?;
        answer_patch(&flow, "close 1", FIXED, &first)?;
        flow.answer("review 2", &review_findings(&["F1"]))?;
        answer_patch(&flow, "close 2", &first, &second)?;
        flow.answer("review 3", &writer_gap())?;
        flow.answer(
            "close 3",
            &FlowWorld::patch(vec![], "Supplied the evidence."),
        )?;
        flow.answer("review 4", &FlowWorld::review("approved", vec![]))?;

        let args = w.dir.join(ARGS_FILE);
        flow.args(&args, &json!({"isolated": true, "rounds": 5}))?;
        let (code, result) = flow.run(w, exe, &args, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the writer closes the gap before approval".into(),
            code == 0 && result["approved"] == true,
        )?;
        let steps = flow.steps()?;
        observe(w, observations, "stepsAfterRun", json!(steps));
        w.assertion(
            "the gap is routed to the writer".into(),
            steps.iter().any(|step| step == "close 3"),
        )?;
        w.assertion(
            "the gap does not offer convergence acceptance".into(),
            !result.to_string().contains("not-converging"),
        )?;
        w.assertion(
            "the earlier finding survives the gap review".into(),
            finding(&result, "F1").is_some(),
        )
    })
}

fn answer_patch(flow: &FlowWorld, step: &str, before: &str, after: &str) -> io::Result<()> {
    let change = flow.modify_from(MATH, before, after)?;
    flow.answer(step, &FlowWorld::patch(vec![change], PATCH_SUMMARY))
}

fn review_findings(ids: &[&str]) -> Value {
    FlowWorld::review(
        "changes_requested",
        ids.iter().map(|id| FlowWorld::finding(id)).collect(),
    )
}

fn writer_gap() -> Value {
    let mut review = FlowWorld::review("blocked", vec![]);
    review["gaps"] = json!([{
        "what": "Missing evidence",
        "why": "Supply a check",
        "writerCloseable": true,
    }]);
    review
}

fn finding<'a>(result: &'a Value, id: &str) -> Option<&'a Value> {
    result["findings"]
        .as_array()?
        .iter()
        .find(|row| row["id"] == id)
}
