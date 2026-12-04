use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{FlowWorld, FIXED},
    harness::World,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const MATH: &str = "src/math.mjs";
const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";

pub fn flow_review_ledger_deferred(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-deferred";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let original = fs::read_to_string(f.repo.join(MATH))?;
        let first = format!("// first fix\n{FIXED}");
        let second = format!("// second fix\n{FIXED}");
        let first_finding = FlowWorld::finding("F1");
        let mut deferred = FlowWorld::finding("F2");
        deferred["location"] = json!("src/other.mjs:1");

        answer_patch(&f, "write", &original, FIXED)?;
        answer_findings(&f, "review 1", vec![first_finding.clone()])?;
        answer_patch(&f, "close 1", FIXED, &first)?;
        answer_findings(&f, "review 2", vec![first_finding, deferred.clone()])?;
        answer_patch(&f, "close 2", &first, &second)?;
        answer_findings(&f, "review 3", vec![deferred])?;

        let args = w.dir.join(ARGS_FILE);
        f.args(&args, &json!({"isolated": true, "rounds": 4}))?;
        let (code, _) = f.run(w, exe, &args, &[("ZODCHI_FLOW_CUT", "commit 2")])?;
        w.assertion("interrupt after the first review".into(), code == 75)?;
        let run = claim_run(w, observations, &f, "claimAfterCut")?;
        let (code, result) = f.resume(w, exe, &run, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "closing the original finding approves the candidate".into(),
            code == 0 && result["approved"] == true,
        )?;

        let ledger = result["findings"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let f1 = ledger.iter().find(|entry| entry["id"] == "F1");
        let f2 = ledger.iter().find(|entry| entry["id"] == "F2");
        w.assertion(
            "the resumed ledger retains the original and deferred finding".into(),
            f1.is_some_and(|entry| entry["firstRound"].as_f64() == Some(1.0))
                && f2.is_some_and(|entry| {
                    entry["firstRound"].as_f64() == Some(2.0) && entry["deferred"] == true
                }),
        )?;
        w.assertion(
            "the ledger records closure".into(),
            f1.is_some_and(|entry| entry["history"].to_string().contains("closed")),
        )?;
        w.assertion(
            "a deferred important finding is not an actionable open finding".into(),
            result["openFindings"] == json!([]),
        )?;
        w.assertion(
            "the approved result names the deferred finding and its follow-up".into(),
            result["deferredFindings"]
                == json!([{
                    "id": "F2", "severity": "important", "firstRound": 2,
                    "finding": "F2 important src/other.mjs:1: no comment says what clamp keeps"
                }])
                && result["next"].as_str().is_some_and(|next| {
                    next.contains("not fixed")
                        && next.contains("new package")
                        && next.contains("owner's acceptance")
                }),
        )?;
        w.assertion(
            "the deferred finding remains visible in the ledger".into(),
            f2.and_then(|entry| entry["history"].as_array())
                .is_some_and(|history| {
                    history.iter().any(|entry| {
                        entry["round"].as_f64() == Some(3.0) && entry["state"] == "open"
                    })
                }),
        )?;
        let (_, status) = f.status(w, exe, &run, &[])?;
        w.assertion(
            "status exposes the retained finding".into(),
            status.is_some_and(|value| value.to_string().contains(r#""F2""#)),
        )?;
        let (code, short, _) = w.command_with_env(
            exe,
            &["flow".into(), "status".into(), run, "--short".into()],
            &f.repo,
            &[("ZODCHI_AGENT", "0")],
        )?;
        w.assertion(
            "short status reports the number of deferred findings".into(),
            code == 0 && short.contains("approved · 1 deferred"),
        )
    })
}

pub fn flow_review_ledger_continue_once(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-continue-once";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        answer_convergence_rounds(&f, &["F1", "F2"])?;
        answer_findings(&f, "review 4", vec![FlowWorld::finding("F1")])?;

        let args = w.dir.join(ARGS_FILE);
        f.args(&args, &json!({"isolated": true, "rounds": 6}))?;
        let (_, stopped) = f.run(w, exe, &args, &[])?;
        w.assertion(
            "the first convergence decision is requested".into(),
            stopped.unwrap_or(Value::Null)["status"] == "waiting",
        )?;
        let run = claim_run(w, observations, &f, "claimWhileWaiting")?;
        let reply_file = w.dir.join("continue-answer.txt");
        fs::write(&reply_file, "continue")?;
        let (code, _) = f.command(
            w,
            exe,
            &[
                "reply".into(),
                run.clone(),
                "--file".into(),
                reply_file.to_string_lossy().into_owned(),
            ],
            &[],
        )?;
        w.assertion("continue is recorded".into(), code == 0)?;

        let (_, resumed) = f.resume(w, exe, &run, &[])?;
        let resumed = resumed.unwrap_or(Value::Null);
        w.assertion(
            "the owner is asked again after one round".into(),
            resumed["status"] == "waiting",
        )?;
        w.assertion(
            "the remaining finding is shown".into(),
            resumed.to_string().contains("F1"),
        )?;
        assert_no_close_four(w, observations, &f)
    })
}

pub fn flow_review_ledger_continue_accepted_gap(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-review-ledger-continue-accepted-gap";
    record_flow(
        bin,
        out,
        scratch,
        id,
        "ledger-gap",
        |w, exe, observations| {
            let f = FlowWorld::create(w)?;
            answer_convergence_rounds(&f, &["F1"])?;
            let mut blocked = FlowWorld::review("blocked", vec![]);
            blocked["gaps"] = json!([{
                "what": "Missing evidence", "why": "Owner decision needed", "writerCloseable": false
            }]);
            f.answer("review 4", &blocked)?;

            let args = w.dir.join(ARGS_FILE);
            f.args(&args, &json!({"isolated": true, "rounds": 6}))?;
            let (_, stopped) = f.run(w, exe, &args, &[])?;
            w.assertion(
                "the first convergence decision is requested".into(),
                stopped.unwrap_or(Value::Null)["status"] == "waiting",
            )?;
            let run = claim_run(w, observations, &f, "claimWhileWaiting")?;
            let reply_file = w.dir.join("continue-gap-answer.txt");
            let reply_args = [
                "flow".into(),
                "reply".into(),
                run.clone(),
                "--file".into(),
                reply_file.to_string_lossy().into_owned(),
            ];
            fs::write(&reply_file, "continue")?;
            let (code, _, _) = w.command(exe, &reply_args, &f.repo)?;
            w.assertion("continue is recorded".into(), code == 0)?;
            let (_, gap) = f.resume(w, exe, &run, &[])?;
            let gap = gap.unwrap_or(Value::Null);
            w.assertion(
                "the owner is asked about the gap".into(),
                gap["status"] == "waiting",
            )?;
            w.assertion(
                "the gap is identified".into(),
                gap.to_string().contains("g4-1"),
            )?;

            let (_, status) = f.status(w, exe, &run, &[])?;
            let status = status.unwrap_or(Value::Null);
            let form = &status["answerForm"];
            let gap_example = "g4-1: accept\n<one or more lines of explanation>";
            let template = format!("For every gap, write <gap id>: <option>, followed by optional explanation lines. Options: accept, attach context or verification, review again.\n{gap_example}\nAnswer file: at most 8000 Unicode characters and 32768 bytes, including whitespace and line endings.");
            let reply_command = format!("zodchi flow reply {run} --file <answer.txt>");
            let resume_command = format!("zodchi flow code-package --resume {run} --detach");
            w.assertion(
                "status shows how to reply to this run".into(),
                form["command"] == reply_command,
            )?;
            w.assertion(
                "status lists the accepted options".into(),
                form["options"]
                    == json!(["accept", "attach context or verification", "review again"]),
            )?;
            w.assertion(
            "status shows the answer template for the open gap".into(),
            form["template"] == template
                && form["kind"] == "review-gaps"
                && form["gapIds"] == json!(["g4-1"])
                && form["maxChars"] == 8000
                && form["maxBytes"] == 32768
                && form["flags"] == json!(["--allow-files <file.json> (optional scope approval)", "--context <path> (repeat for exact repository-relative paths from the checked candidate when choosing attach context or verification)"])
                && form["closeCommand"]
                    == json!(["zodchi", "flow", "close", run, "--reason", "<text>"]),
        )?;

            let short_args = [
                "flow".into(),
                "status".into(),
                run.clone(),
                "--short".into(),
            ];
            let (code, short, _) =
                w.command_with_env(exe, &short_args, &f.repo, &[("ZODCHI_AGENT", "1")])?;
            let unindented = short
                .replace("\r\n", "\n")
                .split('\n')
                .map(|line| line.strip_prefix("    ").unwrap_or(line))
                .collect::<Vec<_>>()
                .join("\n");
            w.assertion(
            "short status prints the full question, answer file template, reply and resume commands in agent mode".into(),
            code == 0
                && short
                    .lines()
                    .find(|line| !line.starts_with("at "))
                    .is_some_and(|line| line.starts_with(&format!("clamp  {run}  code-package  waiting")))
                && status["question"].as_str().is_some_and(|question| unindented.contains(question))
                && unindented.contains(&template)
                && short.contains(&reply_command)
                && short.contains(&resume_command),
        )?;
            let (code, short_json) = f.command(
                w,
                exe,
                &[
                    "status".into(),
                    run.clone(),
                    "--short".into(),
                    "--json".into(),
                ],
                &[("ZODCHI_AGENT", "1")],
            )?;
            let short_json = short_json.unwrap_or(Value::Null);
            let question = &short_json["run"]["questions"][0];
            w.assertion(
            "short JSON exposes the same question and template with an argument array for the reply".into(),
            code == 0
                && question["question"] == status["question"]
                && question["answerForm"]["template"] == template
                && question["answerForm"]["command"]
                    == json!(["zodchi", "flow", "reply", run, "--file", "<answer.txt>"]),
        )?;

            let journal = status["journal"]
                .as_str()
                .ok_or_else(|| io::Error::other("status does not name the run journal"))?;
            let event_file = Path::new(journal).join("events.jsonl");
            let before = fs::read(&event_file)?;
            observe(
                w,
                observations,
                "journalBeforeMalformedAnswer",
                json!(before),
            );
            fs::write(&reply_file, "accept g4-1")?;
            let (code, stdout, stderr) =
                w.command_with_env(exe, &reply_args, &f.repo, &[("ZODCHI_AGENT", "0")])?;
            w.assertion("a malformed gap answer fails".into(), code == 1)?;
            w.assertion(
                "a malformed gap answer has no success receipt".into(),
                stdout.is_empty(),
            )?;
            w.assertion(
                "the error identifies the wrong line and shows the template".into(),
                stderr.contains("Line 1") && stderr.contains(gap_example),
            )?;
            w.assertion(
                "the error lists the open gap and its options".into(),
                stderr.contains("g4-1: accept, attach context or verification, review again"),
            )?;
            let (code, _, stderr) =
                w.command_with_env(exe, &reply_args, &f.repo, &[("ZODCHI_AGENT", "1")])?;
            let error: Value = serde_json::from_str(&stderr)?;
            w.assertion(
                "agent mode reports a wrong call".into(),
                code == 1 && error["error"]["kind"] == "wrong-call",
            )?;
            let after = fs::read(&event_file)?;
            observe(w, observations, "journalAfterMalformedAnswer", json!(after));
            w.assertion(
                "the malformed answer leaves the journal unchanged".into(),
                before == after,
            )?;
            let (_, waiting) = f.status(w, exe, &run, &[])?;
            let waiting = waiting.unwrap_or(Value::Null);
            w.assertion(
                "the same question remains open".into(),
                waiting["status"] == "waiting" && waiting["question"] == status["question"],
            )?;

            fs::write(&reply_file, "g4-1: accept")?;
            let (code, stdout, _) = w.command(exe, &reply_args, &f.repo)?;
            w.assertion("the gap acceptance is recorded".into(), code == 0)?;
            let reply: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
            w.assertion(
                "the receipt confirms the gap and how to resume".into(),
                reply["ready"] == true
                    && reply["answeredGaps"] == json!(["g4-1"])
                    && reply["resumeCommand"] == resume_command,
            )?;
            let (_, resumed) = f.resume(w, exe, &run, &[])?;
            let resumed = resumed.unwrap_or(Value::Null);
            w.assertion(
                "the owner is asked again after the authorized round".into(),
                resumed["status"] == "waiting" && resumed["stoppedAt"] == "not-converging",
            )?;
            w.assertion(
                "the earlier finding remains open".into(),
                resumed.to_string().contains("F1"),
            )?;
            assert_no_close_four(w, observations, &f)?;

            fs::write(&reply_file, "accept")?;
            let (code, _, _) = w.command(exe, &reply_args, &f.repo)?;
            w.assertion(
                "the owner accepts the isolated candidate with its open finding".into(),
                code == 0,
            )?;
            let (code, finished) = f.resume(w, exe, &run, &[])?;
            let finished = finished.unwrap_or(Value::Null);
            let candidate = finished["candidate"]["commit"].as_str();
            w.assertion(
                "accepting the candidate finishes the same run with its full commit hash".into(),
                code == 0
                    && candidate.is_some_and(|hash| {
                        (40..=64).contains(&hash.len())
                            && hash
                                .bytes()
                                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                    }),
            )?;
            let candidate =
                candidate.ok_or_else(|| io::Error::other("missing candidate commit"))?;
            let (code, handoff, _) = w.command(
                exe,
                &[
                    "flow".into(),
                    "status".into(),
                    run,
                    "--handoff".into(),
                    "--text".into(),
                ],
                &f.repo,
            )?;
            w.assertion(
            "the finished handoff names the reviewer who answered, candidate commit and open finding".into(),
            code == 0
                && handoff.contains("reviewer: codex/fake-reviewer high (answered)")
                && handoff.contains(&format!("candidate commit: {candidate}"))
                && handoff.contains("finding: F1 important src/math.mjs:1"),
        )
        },
    )
}

fn answer_patch(f: &FlowWorld, step: &str, from: &str, to: &str) -> io::Result<()> {
    let change = f.modify_from(MATH, from, to)?;
    f.answer(
        step,
        &FlowWorld::patch(vec![change], "clamp keeps x in range"),
    )
}

fn answer_findings(f: &FlowWorld, step: &str, findings: Vec<Value>) -> io::Result<()> {
    f.answer(step, &FlowWorld::review("changes_requested", findings))
}

fn answer_convergence_rounds(f: &FlowWorld, ids: &[&str]) -> io::Result<()> {
    let original = fs::read_to_string(f.repo.join(MATH))?;
    answer_patch(f, "write", &original, FIXED)?;
    let mut previous = FIXED.to_owned();
    for round in 1..=3 {
        let findings = ids.iter().map(|id| FlowWorld::finding(id)).collect();
        answer_findings(f, &format!("review {round}"), findings)?;
        let next = format!("// fix {round}\n{FIXED}");
        answer_patch(f, &format!("close {round}"), &previous, &next)?;
        previous = next;
    }
    Ok(())
}

fn claim_run(
    w: &World,
    observations: &mut Observations,
    f: &FlowWorld,
    name: &str,
) -> io::Result<String> {
    let claim = f.claim()?.unwrap_or(Value::Null);
    observe(w, observations, name, claim.clone());
    claim["run"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| io::Error::other("fixture claim does not name a run"))
}

fn assert_no_close_four(
    w: &mut World,
    observations: &mut Observations,
    f: &FlowWorld,
) -> io::Result<()> {
    let steps = f.steps()?;
    observe(w, observations, "stepsAfterResume", json!(steps));
    w.assertion(
        "no further writer turn runs without a decision".into(),
        !steps.iter().any(|step| step == "close 4"),
    )
}
