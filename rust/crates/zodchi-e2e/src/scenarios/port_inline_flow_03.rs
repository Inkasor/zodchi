use super::{observe, record_flow};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{env, fs, io, path::Path};

const MATH: &str = "src/math.mjs";
const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";

pub fn flow_no_review_md(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-no-review-md";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        git(&f.repo, &["rm", "-q", "REVIEW.md"])?;
        fixture_commit(&f.repo, &["-q", "-m", "no review focus"])?;

        answer_patch(&f, "write", STUB, FIXED, "clamp keeps x in range")?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let args = w.dir.join(ARGS_FILE);
        f.args(&args, &json!({"verify": []}))?;
        let (code, result) = f.run(w, exe, &args, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the gate passes and the run ends approved".into(),
            code == 0 && result["verdict"] == "approved" && result.get("refused").is_none(),
        )?;

        let turns = FlowWorld::journal(&f.codex.join("fake-turns.jsonl"))?;
        let review = turns.iter().find(|turn| turn["step"] == "review 1");
        let review_prompt = review.and_then(|turn| turn["prompt"].as_str());
        let mentions_missing_review =
            review_prompt.is_some_and(|prompt| prompt.contains("has no REVIEW.md"));
        let mentions_base_attachment =
            review_prompt.is_some_and(|prompt| prompt.contains("REVIEW.base.md"));
        observe(
            w,
            observations,
            "reviewFocus",
            json!({
                "mentionsMissingReview": mentions_missing_review,
                "mentionsBaseAttachment": mentions_base_attachment,
            }),
        );
        w.assertion(
            "the review says the base has no REVIEW.md".into(),
            mentions_missing_review && !mentions_base_attachment,
        )
    })
}

pub fn flow_staged_after_commit(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-staged-after-commit";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        answer_patch(&f, "write", STUB, FIXED, "clamp keeps x in range")?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let args = w.dir.join(ARGS_FILE);
        f.args(&args, &json!({}))?;
        let (code, _) = f.run(w, exe, &args, &[("ZODCHI_FLOW_CUT", "commit 1")])?;
        w.assertion("cut after the commit of round 1".into(), code == 75)?;

        let index_diff = ["diff", "--cached", "--name-only", "HEAD"];
        let staged = git_probe(w, &f, &index_diff)?;
        w.assertion(
            "the index already follows the commit at the cut".into(),
            staged.is_empty(),
        )?;
        git_probe(w, &f, &["reset", "-q", &f.base, "--", MATH])?;
        let staged = git_probe(w, &f, &index_diff)?;
        w.assertion(
            "the parent's version is staged by hand".into(),
            staged == MATH,
        )?;

        let run_id = fs::read_dir(w.zhome.join("flows"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .min()
            .and_then(|name| name.into_string().ok())
            .ok_or_else(|| io::Error::other("missing UTF-8 Flow run directory after the cut"))?;
        observe(w, observations, "runIdAfterCut", json!(run_id));
        let (code, result) = f.resume(w, exe, &run_id, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the resumed run ends approved".into(),
            code == 0 && result["verdict"] == "approved",
        )?;
        w.assertion(
            "the receipt names the staging it left alone".into(),
            result["rounds"][0]["commit"]["indexLeft"] == json!([MATH]),
        )?;
        let staged = git_probe(w, &f, &index_diff)?;
        w.assertion(
            "the hand-made staging is still there".into(),
            staged == MATH,
        )?;
        let staged_content = git_probe(w, &f, &["show", ":src/math.mjs"])?;
        w.assertion(
            "the staged entry is the parent's version".into(),
            staged_content + "\n" == STUB,
        )?;

        let commits = f.commits()?;
        let steps = f.steps()?;
        observe(w, observations, "commitsAfterResume", json!(commits.len()));
        observe(w, observations, "stepsAfterResume", json!(steps));
        w.assertion(
            "one commit, each model turn once".into(),
            commits.len() == 1 && steps == ["write", "review 1"],
        )
    })
}

pub fn flow_private_checks(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    const BAD: &str = concat!(
        "console.log(\"at\", process.cwd());\n",
        "console.log(\"api_key=PRIVKEY-1\");\n",
        "export const clamp = (x, lo, hi) => x;\n",
    );
    let id = "flow-private-checks";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        fs::write(w.zhome.join("private-words.txt"), "PRIVMARK\n")?;
        answer_patch(&f, "write", STUB, BAD, "first try")?;
        answer_patch(&f, "fix 1.1", BAD, FIXED, "clamp fixed")?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let args = w.dir.join(ARGS_FILE);
        f.args(
            &args,
            &json!({
                "checks": ["node test/math.test.mjs PRIVMARK-CMD"],
                "verify": ["node smoke.mjs PRIVMARK-VERIFY"],
                "fixes": 1,
            }),
        )?;
        let (code, result) = f.run(w, exe, &args, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the fix makes the checks pass and the run ends approved".into(),
            code == 0 && result["verdict"] == "approved",
        )?;

        let turns = FlowWorld::journal(&f.codex.join("fake-turns.jsonl"))?;
        let steps: Vec<_> = turns.iter().map(|turn| &turn["step"]).collect();
        let steps = json!(steps);
        observe(w, observations, "stepsAfterReview", steps.clone());
        w.assertion(
            "write, one fix, one review".into(),
            steps == json!(["write", "fix 1.1", "review 1"]),
        )?;
        let prompts = turns
            .iter()
            .map(|turn| {
                turn["prompt"].as_str().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "fake turn has no text prompt")
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let private_markers: Vec<_> = prompts.iter().map(|p| p.contains("PRIVMARK")).collect();
        observe(
            w,
            observations,
            "privateCommandsByTurn",
            json!(private_markers),
        );
        w.assertion(
            "raw private commands do not reach a model".into(),
            private_markers.iter().all(|&present| !present),
        )?;
        let writer_names_checks = prompts[0].contains("checks #1, args.verify #1");
        observe(
            w,
            observations,
            "writerNamesChecks",
            json!(writer_names_checks),
        );
        w.assertion(
            "the writer learns the checks by source and number".into(),
            writer_names_checks,
        )?;

        let fix_prompt = prompts[1];
        let failure = enclosed(fix_prompt, "checks #1 exit 1\n```\n", "\n```").unwrap_or_default();
        let reports_clamp_failure = failure.contains("clamp is wrong");
        observe(
            w,
            observations,
            "fixReportsClampFailure",
            json!(reports_clamp_failure),
        );
        w.assertion(
            "the fixing writer gets the failed check and its output".into(),
            reports_clamp_failure,
        )?;
        let contains_key = failure.contains("PRIVKEY");
        let withholds_line = failure.contains("[source line withheld]");
        observe(
            w,
            observations,
            "fixCredentialLine",
            json!({"containsKey": contains_key, "withholdsLine": withholds_line}),
        );
        w.assertion(
            "a line that may hold a credential is left out".into(),
            !contains_key && withholds_line,
        )?;
        let temp_dir = real_path(&env::temp_dir())?
            .to_string_lossy()
            .to_lowercase();
        let log_contains_temp = failure.to_lowercase().contains(temp_dir.as_str());
        let log_uses_placeholder = failure.contains("<tmp>");
        observe(
            w,
            observations,
            "fixExportFolder",
            json!({
                "containsTempDirectory": log_contains_temp,
                "usesPlaceholder": log_uses_placeholder,
            }),
        );
        w.assertion(
            "the export folder is named <tmp>, not by its path".into(),
            !log_contains_temp && log_uses_placeholder,
        )?;
        let prompt_contains_temp = fix_prompt.to_lowercase().contains(temp_dir.as_str());
        observe(
            w,
            observations,
            "fixPromptContainsTempDirectory",
            json!(prompt_contains_temp),
        );
        w.assertion(
            "no private folder anywhere in the fix request".into(),
            !prompt_contains_temp,
        )?;

        let attachment = enclosed(
            prompts[2],
            "<attachment path=\"verification.json\">\n",
            "\n</attachment>",
        )
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing verification.json attachment",
            )
        })?;
        let proof: Value = serde_json::from_str(attachment)?;
        let commands = proof["commands"].as_array().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing verification commands")
        })?;
        let commands: Vec<_> = commands
            .iter()
            .map(|entry| json!([entry["check"], entry["exitCode"], entry["command"]]))
            .collect();
        let commands = json!(commands);
        observe(
            w,
            observations,
            "reviewVerificationCommands",
            commands.clone(),
        );
        w.assertion(
            "the review evidence names the checks and redacts both private commands".into(),
            commands
                == json!([
                    ["checks #1", 0, "[private text removed]"],
                    ["args.verify #1", 0, "[private text removed]"],
                ]),
        )
    })
}

fn answer_patch(f: &FlowWorld, step: &str, from: &str, to: &str, summary: &str) -> io::Result<()> {
    f.answer(
        step,
        &FlowWorld::patch(vec![f.modify_from(MATH, from, to)?], summary),
    )
}

fn git_probe(w: &mut World, f: &FlowWorld, args: &[&str]) -> io::Result<String> {
    let mut argv = vec!["-C".into(), f.repo.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    let (code, stdout, stderr) = w.command(Path::new("git"), &argv, &f.repo)?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "git {} failed ({code}): {}",
            args.join(" "),
            stderr.trim(),
        )));
    }
    Ok(stdout.trim().to_owned())
}

fn enclosed<'a>(text: &'a str, opening: &str, closing: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(opening)?;
    let (body, _) = rest.split_once(closing)?;
    Some(body)
}
