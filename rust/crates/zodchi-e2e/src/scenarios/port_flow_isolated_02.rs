use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED},
    harness::World,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const SMOKE: &str = "smoke.mjs";

pub fn flow_isolated_integration(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-isolated-integration";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let original = fs::read_to_string(f.repo.join(MATH))?;
        let other_original = fs::read_to_string(f.repo.join(OTHER))?;
        let approve = |w: &mut World, sequence, file, before: &str, after, label| {
            answer_patch(&f, file, before, after)?;
            answer_approval(&f)?;
            // Only the math candidate fixes the failing math test on the common base.
            let check = if file == MATH {
                "node test/math.test.mjs"
            } else {
                "node smoke.mjs"
            };
            start(
                w,
                exe,
                &f,
                sequence,
                &json!({"isolated": true, "label": label, "files": [file], "checks": [check]}),
            )
        };
        let first = approve(w, 1, MATH, &original, FIXED, "integration-first")?;
        let second = approve(
            w,
            2,
            OTHER,
            &other_original,
            "// second candidate\n",
            "integration-second",
        )?;
        let overlap = approve(
            w,
            3,
            OTHER,
            &other_original,
            "// overlapping candidate\n",
            "integration-overlap",
        )?;
        let smoke_original = fs::read_to_string(f.repo.join(SMOKE))?;
        let red_candidate = approve(
            w,
            4,
            SMOKE,
            &smoke_original,
            "// disjoint red candidate\n",
            "integration-red",
        )?;
        w.assertion(
            "isolated candidates are approved on the same base".into(),
            [first.0, second.0, overlap.0, red_candidate.0] == [0, 0, 0, 0],
        )?;
        let first_run = run_id(&first.1)?;
        let second_run = run_id(&second.1)?;
        let reference = "refs/zodchi/integration/wave";
        let cli = |w: &mut World, args: &[&str], overrides: &[(&str, &str)]| {
            command(w, exe, &f, args, overrides)
        };
        let initial = [
            "integrate",
            first_run,
            "--onto",
            reference,
            "--from",
            &f.base,
            "--check",
            "true",
        ];
        let check_cut = [("ZODCHI_FLOW_CUT", "integration check")];
        let (code, _) = cli(w, &initial, &check_cut)?;
        w.assertion("creating command cuts after its check".into(), code == 75)?;
        let (code, _) = cli(w, &initial, &[])?;
        w.assertion("first candidate integrates green".into(), code == 0)?;
        let first_tip = revision(w, &f, observations, "firstTip", reference)?;
        let first_tree = revision(
            w,
            &f,
            observations,
            "firstTree",
            &format!("{first_tip}^{{tree}}"),
        )?;
        w.assertion(
            "the first checked commit contains the approved tree".into(),
            first.1["candidate"]["tree"] == first_tree,
        )?;
        cli(
            w,
            &[
                "integrate",
                first_run,
                "--onto",
                reference,
                "--check",
                "true",
            ],
            &[],
        )?;
        let repeated_tip = revision(w, &f, observations, "tipAfterFirstRetry", reference)?;
        w.assertion(
            "repeating an integrated candidate never moves the ref twice".into(),
            repeated_tip == first_tip,
        )?;

        let combined_check = format!(
            r#"node -e 'const f=require("node:fs"), r=(p)=>f.readFileSync(p,"utf8").replace(/\r\n/g,"\n"); if(r("{MATH}")!=={} || r("{OTHER}")!=="// second candidate\n") process.exit(7)'"#,
            json!(FIXED),
        );
        let combined = [
            "integrate",
            second_run,
            "--onto",
            reference,
            "--check",
            &combined_check,
        ];
        let (code, _) = cli(w, &combined, &check_cut)?;
        w.assertion(
            "cut after checking before updating the ref".into(),
            code == 75,
        )?;
        let before_resume = revision(w, &f, observations, "tipAfterCheckCut", reference)?;
        let (code, _) = cli(w, &combined, &[("ZODCHI_FLOW_CUT", "integration ref")])?;
        w.assertion(
            "cut after updating the ref before finalization".into(),
            code == 75,
        )?;
        let pending_tip = revision(w, &f, observations, "tipAfterRefCut", reference)?;
        let status_args = ["integrate", "--status", reference];
        let (code, pending) = cli(w, &status_args, &[])?;
        w.assertion(
            "status reports the checked ref awaiting finalization".into(),
            code == 0
                && pending["status"] == "pending"
                && pending["tip"] == pending_tip
                && pending["checkedTip"] == pending_tip
                && pending["pending"]["commit"] == pending_tip
                && pending["pending"]["receipt"]["ok"] == true,
        )?;
        w.assertion(
            "status explains the pending finalization".into(),
            reason_contains(&pending, "finalization"),
        )?;
        let (code, _) = cli(w, &combined, &[])?;
        let tip = revision(w, &f, observations, "tipAfterResume", reference)?;
        let parent = revision(w, &f, observations, "parentAfterResume", &format!("{tip}^"))?;
        w.assertion(
            "resume advances exactly once from the checked parent".into(),
            code == 0 && tip == pending_tip && parent == before_resume,
        )?;
        let (code, finalized) = cli(w, &combined, &[])?;
        let integration_count = finalized["integrated"].as_array().map(|integrations| {
            integrations
                .iter()
                .filter(|item| item["runId"] == second_run)
                .count()
        });
        w.assertion(
            "recovery records the checked integration once".into(),
            code == 0
                && finalized.get("pending") == Some(&Value::Null)
                && integration_count == Some(1),
        )?;
        for (file, candidate, combined_name, candidate_name, assertion) in [
            (
                MATH,
                &first.1,
                "combinedMathBlob",
                "firstCandidateMathBlob",
                "the combined tree retains the first candidate's blob",
            ),
            (
                OTHER,
                &second.1,
                "combinedOtherBlob",
                "secondCandidateOtherBlob",
                "the combined tree contains the second candidate's blob",
            ),
        ] {
            let combined_blob =
                revision(w, &f, observations, combined_name, &format!("{tip}:{file}"))?;
            let commit = required_string(&candidate["candidate"]["commit"], "candidate.commit")?;
            let candidate_blob = revision(
                w,
                &f,
                observations,
                candidate_name,
                &format!("{commit}:{file}"),
            )?;
            w.assertion(assertion.into(), combined_blob == candidate_blob)?;
        }

        let (code, _) = cli(
            w,
            &[
                "integrate",
                run_id(&overlap.1)?,
                "--onto",
                reference,
                "--check",
                "true",
            ],
            &[],
        )?;
        w.assertion("overlapping candidate is refused".into(), code == 2)?;
        let red_run = run_id(&red_candidate.1)?;
        let (code, red) = cli(
            w,
            &[
                "integrate",
                red_run,
                "--onto",
                reference,
                "--check",
                "false",
            ],
            &[],
        )?;
        let red_tip = revision(w, &f, observations, "tipAfterRed", reference)?;
        w.assertion(
            "a failed disjoint candidate leaves the checked tip unchanged".into(),
            code == 2 && red_tip == tip,
        )?;
        let (_, red_status) = cli(w, &status_args, &[])?;
        let attempt = &red_status["lastRed"];
        let receipt = &attempt["receipt"];
        let evidence = &receipt["evidence"][0];
        w.assertion(
            "status records the attempted tree and failed command receipt".into(),
            attempt["runId"] == red_run
                && receipt["tree"] == attempt["tree"]
                && receipt["ok"] == false
                && evidence["command"] == "false"
                && evidence["exitCode"] == 1,
        )?;
        w.assertion(
            "the failed tree is recorded".into(),
            attempt["tree"]
                .as_str()
                .is_some_and(|tree| !tree.is_empty()),
        )?;
        let (code, _) = cli(w, &["land", reference], &[])?;
        w.assertion("a red integration cannot land".into(), code == 2)?;
        let (code, retry) = cli(w, &initial, &[])?;
        w.assertion(
            "retry reports the green candidate and preserves the red queue outcome".into(),
            code == 0
                && retry["status"] == "red"
                && red.is_object()
                && retry.get("reason") == red.get("reason")
                && retry["candidateOutcome"] == "green"
                && retry["result"]["runId"] == first_run,
        )?;
        let (code, _) = cli(
            w,
            &["integrate", red_run, "--onto", reference, "--check", "true"],
            &[],
        )?;
        w.assertion("a later green attempt restores the queue".into(), code == 0)?;
        let final_tip = revision(w, &f, observations, "finalTip", reference)?;
        git(&f.repo, &["update-ref", reference, &f.base, &final_tip])?;
        let (code, _) = cli(w, &["integrate", first_run, "--onto", reference], &[])?;
        w.assertion(
            "retry refuses a ref that differs from recorded history".into(),
            code == 2,
        )?;
        let (_, drift) = cli(w, &status_args, &[])?;
        w.assertion(
            "status distinguishes a moved ref from the last checked tip".into(),
            drift["status"] == "drift"
                && drift["tip"] == f.base
                && drift["checkedTip"] == final_tip,
        )?;
        w.assertion(
            "status explains ref drift".into(),
            reason_contains(&drift, "differs"),
        )?;
        git(&f.repo, &["update-ref", reference, &final_tip, &f.base])?;
        let (_, status) = cli(w, &status_args, &[])?;
        let status = status.to_string();
        w.assertion(
            "status records both integrations".into(),
            status.contains(first_run) && status.contains(second_run),
        )?;
        let (code, _) = cli(w, &["land", reference, "--expect", &f.base], &[])?;
        w.assertion(
            "green integration lands on the unchanged branch".into(),
            code == 0,
        )?;
        let head = revision(w, &f, observations, "landedHead", "HEAD")?;
        w.assertion(
            "landing advances the branch to the checked tip".into(),
            head == final_tip,
        )?;
        fixture_commit(&f.repo, &["-qm", "branch moved", "--allow-empty"])?;
        let (code, _) = cli(w, &["land", reference], &[])?;
        w.assertion(
            "landing refuses a branch that moved beyond the integration tip".into(),
            code == 2,
        )
    })
}

pub fn flow_integration_empty_check_plan(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-integration-empty-check-plan";
    record_flow(bin, out, scratch, id, id, |w, exe, _| {
        let f = FlowWorld::create(w)?;
        fs::create_dir_all(f.repo.join(".zodchi"))?;
        fs::write(f.repo.join(".zodchi/verify.json"), br#"{"checks":[]}"#)?;
        git(&f.repo, &["add", "--", ".zodchi/verify.json"])?;
        fixture_commit(&f.repo, &["-qm", "empty integration check plan"])?;
        let original = fs::read_to_string(f.repo.join(MATH))?;
        answer_patch(&f, MATH, &original, FIXED)?;
        answer_approval(&f)?;
        let (code, ready) = start(w, exe, &f, 1, &json!({"isolated": true}))?;
        w.assertion(
            "candidate is approved with its own checks".into(),
            code == 0,
        )?;
        let run = run_id(&ready)?;
        let reference = "refs/zodchi/integration/no-checks";
        let (code, missing) = command(w, exe, &f, &["integrate", run, "--onto", reference], &[])?;
        w.assertion(
            "empty integration plan is refused".into(),
            code == 2 && reason_contains(&missing, "No integration checks"),
        )?;
        let (code, _) = command(
            w,
            exe,
            &f,
            &["integrate", run, "--onto", reference, "--check", "true"],
            &[],
        )?;
        w.assertion(
            "an explicit check can correct the plan on the same ref".into(),
            code == 0,
        )
    })
}

pub fn flow_isolated_line_endings(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-isolated-line-endings";
    record_flow(bin, out, scratch, id, id, |w, exe, _| {
        let f = FlowWorld::create(w)?;
        let global_config = f.home.join(".gitconfig");
        fs::write(&global_config, "[core]\n autocrlf = true\n")?;
        let original = fs::read_to_string(f.repo.join(MATH))?;
        answer_patch(&f, MATH, &original, FIXED)?;
        answer_approval(&f)?;
        let check = |expected: &str| {
            format!(
                r#"node -e 'const s=require("node:fs").readFileSync("{MATH}","utf8"); if (s !== {}) process.exit(7)'"#,
                json!(expected),
            )
        };
        let lf_check = check(FIXED);
        let crlf_check = check(&FIXED.replace('\n', "\r\n"));
        let (code, _) = start(
            w,
            exe,
            &f,
            1,
            &json!({"isolated": true, "checks": [&lf_check]}),
        )?;
        w.assertion(
            "global autocrlf does not change LF checkout or prevent patches".into(),
            code == 0,
        )?;

        let run_agent = |w: &mut World, sequence, check: &str| {
            f.answer(
                "write",
                &json!({
                    "status": "done", "flowWrites": { (MATH): FIXED }, "summary": "update",
                    "criteria": [], "questions": [], "changedFiles": [], "checks": [],
                }),
            )?;
            answer_approval(&f)?;
            start(
                w,
                exe,
                &f,
                sequence,
                &json!({"mode": "agent", "isolated": true, "checks": [check]}),
            )
        };
        fs::write(global_config, "[core]\n autocrlf = false\n")?;
        git(&f.repo, &["config", "--local", "core.autocrlf", "true"])?;
        let (code, _) = run_agent(w, 2, &crlf_check)?;
        w.assertion(
            "repository autocrlf produces CRLF in the check checkout".into(),
            code == 0,
        )?;

        git(&f.repo, &["config", "--local", "core.autocrlf", "false"])?;
        fs::write(f.repo.join("local-attributes"), "*.mjs text eol=crlf\n")?;
        git(
            &f.repo,
            &[
                "config",
                "--local",
                "core.attributesFile",
                "local-attributes",
            ],
        )?;
        let (code, _) = run_agent(w, 3, &crlf_check)?;
        w.assertion(
            "relative repository attributes produce CRLF in the check checkout".into(),
            code == 0,
        )?;

        fs::write(f.repo.join(".git/info/attributes"), "*.mjs text eol=lf\n")?;
        let (code, _) = run_agent(w, 4, &lf_check)?;
        w.assertion(
            "info attributes take precedence in the check checkout".into(),
            code == 0,
        )
    })
}

fn answer_patch(f: &FlowWorld, file: &str, before: &str, after: &str) -> io::Result<()> {
    let change = f.modify_from(file, before, after)?;
    f.answer(
        "write",
        &FlowWorld::patch(vec![change], "clamp keeps x in range"),
    )
}

fn answer_approval(f: &FlowWorld) -> io::Result<()> {
    f.answer("review 1", &FlowWorld::review("approved", vec![]))
}

fn start(
    w: &mut World,
    exe: &Path,
    f: &FlowWorld,
    sequence: usize,
    extra: &Value,
) -> io::Result<(i32, Value)> {
    let file = w
        .dir
        .join(format!("args-00000000-0000-4000-8000-{sequence:012}.json"));
    f.args(&file, extra)?;
    let (code, value) = f.run(w, exe, &file, &[])?;
    Ok((code, value.unwrap_or(Value::Null)))
}

fn command(
    w: &mut World,
    exe: &Path,
    f: &FlowWorld,
    args: &[&str],
    overrides: &[(&str, &str)],
) -> io::Result<(i32, Value)> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    let (code, value) = f.command(w, exe, &args, overrides)?;
    Ok((code, value.unwrap_or(Value::Null)))
}

fn run_id(result: &Value) -> io::Result<&str> {
    required_string(&result["runId"], "runId")
}

fn required_string<'a>(value: &'a Value, field: &str) -> io::Result<&'a str> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("missing Flow {field}")))
}

fn reason_contains(result: &Value, text: &str) -> bool {
    result["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains(text))
}

fn revision(
    w: &World,
    f: &FlowWorld,
    observations: &mut Observations,
    name: &str,
    rev: &str,
) -> io::Result<String> {
    let value = git(&f.repo, &["rev-parse", rev])?;
    observe(w, observations, name, json!(value));
    Ok(value)
}
