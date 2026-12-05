use super::{observe, record_flow, Observations};
use crate::flow_world::{FlowWorld, FIXED, STUB};
use crate::harness::World;
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";
const MATH: &str = "src/math.mjs";
const CHECK: &str = "test/math.test.mjs";
const REPLACEMENT_CHECK: &str = "console.log(\"clamp ok\");\n";

pub fn flow_protected(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-protected";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let check = f.repo.join(CHECK);
        let math = f.repo.join(MATH);
        let original = read_observed(w, observations, &check, "checkBeforeWrite")?;
        let check_text = std::str::from_utf8(&original).map_err(io::Error::other)?;
        f.answer(
            "write",
            &FlowWorld::patch(
                vec![
                    f.modify_from(MATH, STUB, FIXED)?,
                    f.modify_from(CHECK, check_text, REPLACEMENT_CHECK)?,
                ],
                "clamp keeps x in range",
            ),
        )?;
        let args = w.dir.join(ARGS_FILE);
        f.args(&args, &json!({"files": [MATH]}))?;
        let (code, waiting) = f.run(w, exe, &args, &[])?;
        let waiting = waiting.unwrap_or(Value::Null);
        w.assertion(
            "stopped before review with the protected file".into(),
            code == 2
                && waiting["stoppedAt"] == "protected checks changed at apply write"
                && waiting["protectedChanged"] == json!([CHECK]),
        )?;
        w.assertion(
            "the refused patch waits for a decision".into(),
            waiting["status"] == "waiting",
        )?;
        let current = read_observed(w, observations, &check, "checkWhileWaiting")?;
        w.assertion("the test is unchanged".into(), current == original)?;
        let current = read_observed(w, observations, &math, "mathWhileWaiting")?;
        w.assertion(
            "the source change is not applied either".into(),
            current == STUB.as_bytes(),
        )?;
        no_commit_or_review(w, observations, &f, "WhileWaiting")?;

        let approved = w.dir.join("approve-protected.json");
        fs::write(&approved, serde_json::to_vec(&[CHECK])?)?;
        let run_id = waiting["runId"]
            .as_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing Flow runId"))?;
        let reply_cwd = w.dir.clone();
        let (code, _, _) = w.command(
            exe,
            &[
                "flow".into(),
                "reply".into(),
                run_id.into(),
                "--allow-files".into(),
                approved.to_string_lossy().into_owned(),
            ],
            &reply_cwd,
        )?;
        w.assertion("the owner approves the protected change".into(), code == 0)?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let (code, finished) = f.resume(w, exe, run_id, &[])?;
        let finished = finished.unwrap_or(Value::Null);
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterResume", json!(steps));
        w.assertion(
            "the kept patch resumes without another writer call".into(),
            code == 0 && finished["runId"] == run_id && steps == ["write", "review 1"],
        )?;
        let math = read_observed(w, observations, &math, "mathAfterResume")?;
        let check = read_observed(w, observations, &check, "checkAfterResume")?;
        w.assertion(
            "the original refused changes were retained".into(),
            math == FIXED.as_bytes() && check == REPLACEMENT_CHECK.as_bytes(),
        )
    })
}

pub fn flow_protected_worktree(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-protected-worktree";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        answer_math_patch(&f)?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let run_id = cut_after_write_submission(w, &f, exe, &json!({"files": [MATH]}))?;
        fs::write(f.repo.join(CHECK), REPLACEMENT_CHECK)?;
        let (code, resumed) = f.resume(w, exe, &run_id, &[])?;
        let resumed = resumed.unwrap_or(Value::Null);
        // A protected file outside the write claim never enters the candidate tree: the checks
        // judge the original test, and the owner's edit stays in the work tree, uncommitted.
        let round = &resumed["rounds"][0];
        w.assertion(
            "the unclaimed edited test stays out of the checked and committed tree".into(),
            code == 0
                && resumed["approved"] == json!(true)
                && round["checks"]["ok"] == json!(true)
                && round["commit"]["files"] == json!([MATH]),
        )?;
        w.assertion(
            "the owner's edit of the test is left in the work tree".into(),
            fs::read_to_string(f.repo.join(CHECK))? == REPLACEMENT_CHECK,
        )?;
        observe(
            w,
            observations,
            "commitsAfterResume",
            json!(f.commits()?.len()),
        );
        Ok(())
    })
}

pub fn flow_cleaned_job(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-cleaned-job";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        answer_math_patch(&f)?;
        let run_id = cut_after_write_submission(w, &f, exe, &json!({}))?;
        let (code, _, _) = w.command(
            exe,
            &[
                "wait".into(),
                "--key".into(),
                format!("flow-{run_id}-write"),
                "--wait-sec".into(),
                "60".into(),
            ],
            &f.repo,
        )?;
        w.assertion("the submitted job ran to its end".into(), code == 0)?;
        match fs::remove_dir_all(f.repo.join(".agent-tmp/gateway")) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let (code, resumed) = f.resume(w, exe, &run_id, &[])?;
        let resumed = resumed.unwrap_or(Value::Null);
        w.assertion(
            "an unknown outcome, not a second submission".into(),
            code == 2 && resumed["stoppedAt"] == "unknown outcome at write",
        )?;
        w.assertion(
            "next says how to run the step again after looking".into(),
            resumed["next"]
                .as_str()
                .is_some_and(|next| next.contains("--rerun \"write\"")),
        )?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterResume", json!(steps));
        w.assertion("the model was asked once".into(), steps == ["write"])?;
        let claim = f.claim()?.unwrap_or(Value::Null);
        observe(w, observations, "claimAfterResume", claim["status"].clone());
        w.assertion("the claim stays open".into(), claim["status"] == "open")
    })
}

fn answer_math_patch(f: &FlowWorld) -> io::Result<()> {
    f.answer(
        "write",
        &FlowWorld::patch(
            vec![f.modify_from(MATH, STUB, FIXED)?],
            "clamp keeps x in range",
        ),
    )
}

fn cut_after_write_submission(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    extra: &Value,
) -> io::Result<String> {
    let args = w.dir.join(ARGS_FILE);
    f.args(&args, extra)?;
    let (code, _) = f.run(w, exe, &args, &[("ZODCHI_FLOW_CUT", "submit write")])?;
    w.assertion(
        "cut after the submission of the write turn".into(),
        code == 75,
    )?;

    let flows = w.zhome.join("flows");
    fs::read_dir(&flows)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .min()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing saved Flow run"))?
        .into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 Flow run ID"))
}

fn no_commit_or_review(
    w: &mut World,
    observations: &mut Observations,
    f: &FlowWorld,
    checkpoint: &str,
) -> io::Result<()> {
    let commits = f.commits()?.len();
    observe(
        w,
        observations,
        &format!("commitCount{checkpoint}"),
        json!(commits),
    );
    let steps = f.steps()?;
    observe(w, observations, &format!("steps{checkpoint}"), json!(steps));
    w.assertion(
        "no commit, no review".into(),
        commits == 0 && steps == ["write"],
    )
}

fn read_observed(
    w: &World,
    observations: &mut Observations,
    path: &Path,
    name: &str,
) -> io::Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    observe(w, observations, name, json!(bytes));
    Ok(bytes)
}
