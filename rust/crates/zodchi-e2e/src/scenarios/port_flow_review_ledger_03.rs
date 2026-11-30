use super::{observe, record_flow};
use crate::{
    flow_world::{FlowWorld, FIXED},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const MATH: &str = "src/math.mjs";
const PATCH_SUMMARY: &str = "clamp keeps x in range";

fn start(w: &mut World, f: &FlowWorld, exe: &Path, extra: &Value) -> io::Result<(i32, Value)> {
    let args = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
    f.args(&args, extra)?;
    let (code, result) = f.run(w, exe, &args, &[])?;
    Ok((code, result.unwrap_or(Value::Null)))
}

fn reply(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    id: &str,
    file: &str,
    answer: &str,
    env: &[(&str, &str)],
) -> io::Result<(i32, String, String)> {
    let file = w.dir.join(file);
    fs::write(&file, answer)?;
    let argv = [
        "flow".into(),
        "reply".into(),
        id.into(),
        "--file".into(),
        file.to_string_lossy().into_owned(),
    ];
    w.command_with_env(exe, &argv, &f.repo, env)
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("missing Flow {key}")))
}

fn journal_file(w: &World, status: &Value) -> io::Result<PathBuf> {
    let file = fs::canonicalize(Path::new(field(status, "journal")?).join("events.jsonl"))?;
    if !file.starts_with(fs::canonicalize(&w.dir)?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Flow journal is outside the fixture",
        ));
    }
    Ok(file)
}

fn answer_patch(f: &FlowWorld, step: &str, before: &str, after: &str) -> io::Result<()> {
    let edit = f.modify_from(MATH, before, after)?;
    f.answer(step, &FlowWorld::patch(vec![edit], PATCH_SUMMARY))
}

pub fn flow_review_ledger_not_converging(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-not-converging";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let first = format!("// first fix\n{FIXED}");
        let second = format!("// second fix\n{FIXED}");
        let original = fs::read_to_string(f.repo.join(MATH))?;
        let review = FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]);
        answer_patch(&f, "write", &original, FIXED)?;
        f.answer("review 1", &review)?;
        answer_patch(&f, "close 1", FIXED, &first)?;
        f.answer("review 2", &review)?;
        answer_patch(&f, "close 2", &first, &second)?;
        f.answer("review 3", &review)?;

        let (_, stopped) = start(w, &f, exe, &json!({"isolated": true, "rounds": 5}))?;
        let text = stopped.to_string();
        w.assertion(
            "the owner can decide before the round limit".into(),
            stopped["status"] == "waiting",
        )?;
        for word in ["not-converging", "F1", "accept", "continue", "close"] {
            w.assertion(format!("the question includes {word}"), text.contains(word))?;
        }
        w.assertion(
            "the question includes finding history".into(),
            text.contains("history"),
        )?;

        let claim = f.claim()?.unwrap_or(Value::Null);
        observe(w, observations, "claimRun", claim["run"].clone());
        let run = field(&claim, "run")?;
        let (code, _, _) = reply(w, &f, exe, run, "convergence-answer.txt", "accept", &[])?;
        w.assertion("the isolated candidate can be accepted".into(), code == 0)?;

        let (_, resumed) = f.resume(w, exe, run, &[])?;
        let resumed = resumed.unwrap_or(Value::Null);
        w.assertion(
            "the decision survives resume".into(),
            resumed["approved"] == true && resumed["ownerDecision"] == "accept",
        )?;
        w.assertion(
            "accepted findings remain in the result".into(),
            resumed["findings"]
                .as_array()
                .is_some_and(|findings| findings.iter().any(|finding| finding["id"] == "F1")),
        )
    })
}

pub fn flow_review_ledger_apply_refusal_reply(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-apply-refusal-reply";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let stale = format!("// This patch expects the fix already applied.\n{FIXED}");
        answer_patch(&f, "write", FIXED, &stale)?;

        let (code, stopped) = start(w, &f, exe, &json!({}))?;
        w.assertion(
            "the stale patch parks the run".into(),
            code == 2 && stopped["status"] == "waiting",
        )?;
        let run = field(&stopped, "runId")?;
        let (_, status) = f.status(w, exe, run, &[])?;
        let status = status.unwrap_or(Value::Null);
        let command = format!("zodchi flow code-package --resume {run} --detach");
        w.assertion(
            "status directs the owner to resolve the patch and resume".into(),
            status["reason"] == "stale patch"
                && status["answerForm"]["kind"] == "resolve-and-resume"
                && status["answerForm"]["command"].as_str() == Some(command.as_str()),
        )?;

        let before = fs::read(journal_file(w, &status)?)?;
        observe(w, observations, "journalBeforeReply", json!(before));
        let (code, stdout, stderr) = reply(
            w,
            &f,
            exe,
            run,
            "stale-patch-answer.txt",
            "Please continue.",
            &[("ZODCHI_AGENT", "0")],
        )?;
        w.assertion(
            "text produces no success receipt for an apply refusal".into(),
            code == 1 && stdout.is_empty(),
        )?;
        w.assertion(
            "the refusal explains how to proceed".into(),
            stderr.contains("Resolve the stale patch") && stderr.contains(&command),
        )?;
        let after = fs::read(journal_file(w, &status)?)?;
        observe(w, observations, "journalAfterReply", json!(after));
        w.assertion(
            "the refused text leaves the journal unchanged".into(),
            before == after,
        )?;
        let (_, after) = f.status(w, exe, run, &[])?;
        let after = after.unwrap_or(Value::Null);
        w.assertion(
            "the same apply refusal remains".into(),
            after["status"] == "waiting" && after["question"] == status["question"],
        )
    })
}

pub fn flow_review_ledger_writer_question_receipt(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-review-ledger-writer-question-receipt",
        "flow-review-ledger-writer-questions-1",
        |w, exe, observations| {
            let questions = [
                "Which boundary applies (lower | upper)?",
                "Which numeric inputs should be supported?",
            ];
            for count in [1, 2] {
                if count == 2 {
                    *w = w.next_fixture("flow-review-ledger-writer-questions-2")?;
                }
                let f = FlowWorld::create(w)?;
                let questions = &questions[..count];
                let mut patch = FlowWorld::patch(vec![], PATCH_SUMMARY);
                patch["status"] = json!("blocked");
                patch["questions"] = json!(questions);
                f.answer("write", &patch)?;

                let (code, waiting) = start(w, &f, exe, &json!({}))?;
                let expected_question = questions.join(" | ");
                w.assertion(
                    "the writer's question text is preserved".into(),
                    code == 2 && waiting["question"].as_str() == Some(expected_question.as_str()),
                )?;
                let run = field(&waiting, "runId")?;
                let (_, status) = f.status(w, exe, run, &[])?;
                let status = status.unwrap_or(Value::Null);
                let command = format!("zodchi flow reply {run} --file <answer.txt>");
                w.assertion(
                    "writer questions accept free text".into(),
                    status["answerForm"]["kind"] == "free-text"
                        && status["answerForm"]["command"].as_str() == Some(command.as_str()),
                )?;

                let answer = "Use the limits from the brief.";
                let (code, stdout, _) = reply(w, &f, exe, run, "writer-answer.txt", answer, &[])?;
                let receipt: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
                let answered = if count == 1 { json!([1]) } else { json!([]) };
                w.assertion(
                    "the receipt identifies a question only when its number is known".into(),
                    code == 0
                        && receipt["ready"] == true
                        && receipt["answeredQuestions"] == answered,
                )?;
                if count == 2 {
                    w.assertion(
                        "the compound reply confirms unnumbered free text".into(),
                        receipt["freeTextRecorded"] == true,
                    )?;
                }

                let journal = fs::read_to_string(journal_file(w, &status)?)?;
                let events = journal
                    .trim()
                    .split('\n')
                    .map(serde_json::from_str::<Value>)
                    .collect::<Result<Vec<_>, _>>()?;
                let owner_answer = events
                    .last()
                    .map_or(Value::Null, |event| event["ownerAnswer"].clone());
                observe(w, observations, "journalOwnerAnswer", owner_answer.clone());
                w.assertion(
                    "the full reply is recorded as the writer's answer".into(),
                    owner_answer == answer,
                )?;
            }
            Ok(())
        },
    )
}
