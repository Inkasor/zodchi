use super::{observe, record_flow};
use crate::{
    flow_world::{FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const ARGS: &str = "args-00000000-0000-4000-8000-000000000001.json";
const FIXTURE_DATE: &str = "2026-01-01T00:00:00Z";

fn fixture_git(world: &mut World, repo: &Path, args: &[&str]) -> io::Result<String> {
    let mut argv = vec!["-C".to_owned(), repo.to_string_lossy().into_owned()];
    argv.extend(args.iter().map(|arg| (*arg).to_owned()));
    let dates = [
        ("GIT_AUTHOR_DATE", FIXTURE_DATE),
        ("GIT_COMMITTER_DATE", FIXTURE_DATE),
    ];
    let env = if args.first() == Some(&"commit") {
        &dates[..]
    } else {
        &[]
    };
    let (code, stdout, stderr) = world.command_with_env(Path::new("git"), &argv, repo, env)?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "git {args:?} failed ({code}): {stderr}"
        )));
    }
    Ok(stdout.trim().to_owned())
}

fn check_log(world: &World, result: &Value, row: usize, name: &str) -> io::Result<Vec<u8>> {
    let run = result["runId"].as_str().unwrap_or_default();
    let valid_run = run.len() == 22
        && run.bytes().enumerate().all(|(i, byte)| match i {
            8 | 15 => byte == b'-',
            0..=14 => byte.is_ascii_digit(),
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        });
    if !valid_run {
        return Err(io::Error::other("invalid check run ID"));
    }
    let journal = world.zhome.join("flows").join(run);
    let expected = journal.join("logs/checks-1").join(name);
    let log = result["rounds"][0]["checks"]["evidence"][row]["log"]
        .as_str()
        .unwrap_or_default();
    if result["journal"].as_str().map(Path::new) != Some(journal.as_path())
        || Path::new(log) != expected
    {
        return Err(io::Error::other(
            "check log is outside its expected run and command",
        ));
    }
    fs::read(expected)
}

pub fn flow_fork_publish_guard(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-fork-publish-guard";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        for source in [
            "src/math.mjs",
            "src/other.mjs",
            "test/math.test.mjs",
            "smoke.mjs",
        ] {
            let destination = format!("scripts/e2e/fixtures/{source}");
            fs::create_dir_all(f.repo.join(&destination).parent().unwrap())?;
            fixture_git(w, &f.repo, &["mv", "--", source, &destination])?;
        }
        let math = "src/clamp.rs";
        let script = fs::read(w.checkout()?.join("scripts/check.mjs"))?;
        let skill = b"---\nname: zodchi-flow\ndescription: Fixture for the guard.\n---\n";
        let sizes = fs::read(w.checkout()?.join("scripts/file-size-ceilings.json"))?;
        let native_baseline = br#"{"version":1,"files":{}}"#;
        let support: [(&str, &[u8]); 11] = [
            (
                math,
                b"pub fn clamp(x: i32, _lo: i32, _hi: i32) -> i32 { x }\n",
            ),
            ("models.json", b"{}\n"),
            ("roles/.keep", b""),
            (".claude-plugin/marketplace.json", b"{\"plugins\":[]}\n"),
            (".zodchi/allowed-words.txt", b"publish-guard-fixture\n"),
            ("scripts/check.mjs", &script),
            ("scripts/file-size-ceilings.json", &sizes),
            ("scripts/native-test-path-ceilings.json", native_baseline),
            ("skills/zodchi-flow/SKILL.md", skill),
            ("plugins/codex/skills/zodchi-flow/SKILL.md", skill),
            (
                "plugins/claude-code/core/skills/zodchi-flow/SKILL.md",
                skill,
            ),
        ];
        for (file, data) in support {
            let target = f.repo.join(file);
            fs::create_dir_all(target.parent().unwrap())?;
            fs::write(target, data)?;
        }
        let mut add = vec!["add", "--"];
        add.extend(support.iter().map(|(file, _)| *file));
        fixture_git(w, &f.repo, &add)?;
        fixture_git(w, &f.repo, &["commit", "-qm", "fixture publish guard"])?;
        fixture_git(
            w,
            &f.repo,
            &[
                "remote",
                "add",
                "upstream",
                "https://upstream.example.test/fixture.git",
            ],
        )?;
        fixture_git(
            w,
            &f.repo,
            &[
                "remote",
                "add",
                "origin",
                "https://origin.example.test/fixture.git",
            ],
        )?;
        f.answer("write", &json!({
            "status": "done", "summary": "Fixed clamp.", "criteria": [], "questions": [],
            "changedFiles": [], "checks": [],
            "flowWrites": { (math): "pub fn clamp(x: i32, lo: i32, hi: i32) -> i32 { x.clamp(lo, hi) }\n" }
        }))?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let boundary = r#"test "$(git remote)" = upstream && ! git config --local --get remote.upstream.url && ! git config --local --get remote.upstream.fetch"#;
        let args = w.dir.join(ARGS);
        f.args(&args, &json!({
            "mode": "agent", "isolated": true, "files": [math],
            "checks": ["node scripts/check.mjs", boundary], "verify": ["git diff --quiet HEAD --"],
        }))?;
        observe(w, observations, "args", json!(fs::read(&args)?));
        let (code, result) = f.run(w, exe, &args, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the real publish guard approves the isolated candidate copy".into(),
            code == 0 && result["verdict"] == "approved",
        )?;
        let evidence = &result["rounds"][0]["checks"]["evidence"];
        w.assertion(
            "the snapshot has the fork marker without either remote connection".into(),
            evidence[0]["exitCode"] == 0 && evidence[1]["exitCode"] == 0,
        )?;
        let log = check_log(w, &result, 0, "checks-1.log")?;
        observe(w, observations, "allowListLog", json!(log));
        w.assertion(
            "the committed allow-list actually took effect".into(),
            String::from_utf8_lossy(&log).contains("word(s) allowed"),
        )
    })
}

pub fn flow_review_check_records(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-review-check-records";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let neighbor = "export const other = 'staged elsewhere';\n";
        let other = f.repo.join("src").join("other.mjs");
        let staged = ["diff", "--cached", "--name-only"];
        fs::write(&other, neighbor)?;
        fixture_git(w, &f.repo, &["add", "--", "src/other.mjs"])?;
        let before = fixture_git(w, &f.repo, &staged)?;
        w.assertion(
            "a neighboring change is staged".into(),
            before == "src/other.mjs",
        )?;

        let private_word = "review-fixture-private-word";
        let pem_body = "fixture-body-must-stay-local";
        let key_type = ["PRIVATE", "KEY"].join(" ");
        fs::write(
            w.zhome.join("private-words.txt"),
            format!("{private_word}\n"),
        )?;
        let git_check = "git diff --quiet HEAD -- && git ls-files --error-unmatch src/math.mjs && git rev-parse --show-toplevel 'HEAD^{tree}'";
        let private_check = format!(
            "printf '%s\\n' '{private_word}' '-----BEGIN {key_type}-----' '{pem_body}' '-----END {key_type}-----' 'end of check'"
        );
        let change = f.modify_from("src/math.mjs", STUB, FIXED)?;
        observe(w, observations, "writerChange", change.clone());
        f.answer(
            "write",
            &FlowWorld::patch(vec![change], "clamp keeps x in range"),
        )?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let args = w.dir.join(ARGS);
        f.args(
            &args,
            &json!({ "checks": [git_check], "verify": ["node smoke.mjs", private_check] }),
        )?;
        observe(w, observations, "args", json!(fs::read(&args)?));
        let (code, result) = f.run(w, exe, &args, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the Git-dependent check and both verification commands pass".into(),
            code == 0 && result["verdict"] == "approved",
        )?;
        let round = &result["rounds"][0];
        let checks = &round["checks"];
        let commit = &round["commit"];
        let turns_text = fs::read_to_string(f.codex.join("fake-turns.jsonl"))?;
        let turns: Vec<Value> = turns_text
            .trim()
            .split('\n')
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let turn = turns
            .iter()
            .find(|row| row["step"] == "review 1")
            .ok_or_else(|| io::Error::other("missing review 1 turn"))?;
        let steps: Vec<_> = turns.iter().map(|row| &row["step"]).collect();
        observe(
            w,
            observations,
            "reviewTurn",
            json!({ "steps": steps, "turn": turn }),
        );
        let prompt = turn["prompt"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing review prompt"))?;
        let attachment = prompt
            .split_once("<attachment path=\"verification.json\">\n")
            .and_then(|(_, rest)| rest.split_once("\n</attachment>"))
            .map(|(body, _)| body);
        w.assertion(
            "the review has a separate JSON attachment with the engine records".into(),
            attachment.is_some(),
        )?;
        let proof: Value = serde_json::from_str(attachment.unwrap())?;
        w.assertion(
            "the attachment names the checked commit and tree".into(),
            proof["commit"] == commit["commit"] && proof["tree"] == checks["tree"],
        )?;
        let actual_tree = fixture_git(w, &f.repo, &["rev-parse", "HEAD^{tree}"])?;
        w.assertion(
            "the real commit has the checked tree".into(),
            proof["tree"] == actual_tree,
        )?;
        let commands = proof["commands"]
            .as_array()
            .ok_or_else(|| io::Error::other("missing review commands"))?;
        let exits: Vec<_> = commands
            .iter()
            .map(|row| json!([row["check"], row["exitCode"]]))
            .collect();
        w.assertion(
            "the receipt records a code for each command".into(),
            json!(exits)
                == json!([
                    ["checks #1", 0],
                    ["args.verify #1", 0],
                    ["args.verify #2", 0]
                ]),
        )?;
        w.assertion(
            "the receipt names the Git check".into(),
            commands[0]["command"] == git_check,
        )?;
        let git_output = format!(
            "src/math.mjs\n<candidate>\n{}",
            checks["tree"].as_str().unwrap_or_default()
        );
        w.assertion(
            "Git sees the candidate index and tree".into(),
            excerpt(&commands[0]) == git_output,
        )?;
        w.assertion(
            "the receipt names verify and preserves its output".into(),
            commands[1]["command"] == "node smoke.mjs" && excerpt(&commands[1]) == "smoke 4",
        )?;
        let sanitized = commands[2]["output"].as_str().unwrap_or_default();
        w.assertion(
            "sanitized output preserves public lines".into(),
            sanitized.contains("end of check") && sanitized.contains("[private text removed]"),
        )?;
        w.assertion(
            "neither the command nor output exposes private text".into(),
            !prompt.contains(private_word) && !prompt.contains(pem_body),
        )?;
        let log = check_log(w, &result, 2, "args-verify-2.log")?;
        observe(w, observations, "rawPrivateLog", json!(log));
        w.assertion(
            "the raw local log is retained".into(),
            String::from_utf8_lossy(&log).contains(pem_body),
        )?;
        let after = fixture_git(w, &f.repo, &staged)?;
        w.assertion(
            "the neighboring staged change is preserved".into(),
            after == "src/other.mjs",
        )?;
        let file = fs::read(other)?;
        observe(w, observations, "neighborWorktree", json!(file));
        w.assertion(
            "the neighboring worktree file is preserved".into(),
            String::from_utf8_lossy(&file) == neighbor,
        )
    })
}

/// A receipt's output excerpt without its log header line and trailing newline.
fn excerpt(command: &Value) -> &str {
    let output = command["output"].as_str().unwrap_or_default();
    output
        .strip_prefix("[log sha256: ")
        .and_then(|rest| rest.split_once("]\n"))
        .map_or(output, |(_, body)| body)
        .trim_end_matches('\n')
}
