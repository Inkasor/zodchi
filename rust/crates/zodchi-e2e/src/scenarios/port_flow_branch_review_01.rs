use super::{observe, record_flow};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
};

pub fn flow_branch_review_fork_screening(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-branch-review-fork-screening";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let own_word = ["fixture-", "harbor"].concat();
        let own_word = own_word.as_str();
        let other_word = ["fixture-", "cove"].concat();
        let other_word = other_word.as_str();
        let base_word = ["fixture-", "lagoon"].concat();
        let base_word = base_word.as_str();
        let marked = ["fixture-", "sensitive-value"].concat();
        let marked = marked.as_str();
        let base_marked = ["fixture-", "older-value"].concat();
        let base_marked = base_marked.as_str();
        fs::write(
            w.zhome.join("private-words.txt"),
            format!("{own_word}\n{other_word}\n{base_word}\n"),
        )?;
        git(
            &f.repo,
            &[
                "remote",
                "add",
                "upstream",
                "https://upstream.example.test/branch.git",
            ],
        )?;
        let allow = ".zodchi/allowed-words.txt";
        let current_path = format!("src/{own_word}.mjs");
        let name = ["to", "ken"].concat();
        let base_credential = format!(r#"const {name} = "{base_marked}";"#);
        let base_lines = format!("// {base_word}\n{base_credential}\n");
        fs::create_dir_all(f.repo.join(".zodchi"))?;
        fs::write(f.repo.join(allow), format!("{own_word}\n"))?;
        fs::write(f.repo.join(&current_path), &base_lines)?;
        git(&f.repo, &["add", "--", allow, &current_path])?;
        fixture_commit(&f.repo, &["-qm", "record the fork identity in the base"])?;
        let base = git(&f.repo, &["rev-parse", "HEAD"])?;
        observe(w, observations, "forkBase", json!(base));

        let route = format!("/{own_word}/status");
        let credential = format!(r#"const {name} = "{marked}";"#);
        let env_reference = r#"process.env["SVC_INTERNAL_SECRET"]"#;
        let header_call = r#"request.header("X-Service-Secret", serviceSecret)"#;
        fs::write(
            f.repo.join(&current_path),
            format!(
                "{base_lines}export const route = \"{route}\";\n// {other_word}\n{credential}\n\
                 const serviceSecret = {env_reference};\n{header_call};\n"
            ),
        )?;
        OpenOptions::new()
            .append(true)
            .open(f.repo.join(allow))?
            .write_all(format!("{other_word}\n").as_bytes())?;
        git(&f.repo, &["add", "--", allow, &current_path])?;
        fixture_commit(&f.repo, &["-qm", "add a change with fork terminology"])?;

        let args = w.dir.join("review.json");
        let check_output = format!("{own_word} check");
        let mut plan = json!({
            "repo": f.repo,
            "base": base,
            "label": "fork",
            "author": ["codex/fake-writer"],
            "context": [current_path],
            "checks": [format!("node -e 'console.log(\"{check_output}\")'")],
        });
        write_json(&args, &plan)?;
        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        let (code, waiting) = branch_review(w, exe, &f.repo, &args)?;
        let (code, internal) = allow_review_lines(
            w,
            exe,
            &f,
            code,
            &waiting,
            3,
            &[other_word, marked, base_word, base_marked],
            0,
        )?;
        let screening = &internal["screening"];
        w.assertion(
            "only the base allow-list applies, even when the candidate expands it".into(),
            code == 0
                && screening["forkAllowlistApplied"] == true
                && screening["diffLinesWithheld"] == 5,
        )?;

        let prompt = review_prompt(&internal)?;
        let path_visible = prompt.contains(&current_path);
        let route_visible = prompt.contains(&route);
        let other_word_visible = prompt.contains(other_word);
        let credential_visible = prompt.contains(marked);
        observe(
            w,
            observations,
            "internalPromptVisibility",
            json!({
                "path": path_visible,
                "route": route_visible,
                "otherWord": other_word_visible,
                "credential": credential_visible,
            }),
        );
        w.assertion(
            "the reviewer receives explicitly allowed lines while base lines remain screened"
                .into(),
            path_visible
                && route_visible
                && other_word_visible
                && credential_visible
                && !prompt.contains(base_word)
                && !prompt.contains(base_marked),
        )?;
        let env_visible = prompt.contains(env_reference);
        let header_visible = prompt.contains(header_call);
        observe(
            w,
            observations,
            "internalPromptReferences",
            json!({"environmentVariable": env_visible, "requestHeader": header_visible}),
        );
        w.assertion(
            "the reviewer sees environment variable and request header names".into(),
            env_visible && header_visible,
        )?;

        let withheld = array(&screening["withheld"], "screening.withheld")?;
        let omissions: Vec<_> = withheld
            .iter()
            .map(|entry| json!([entry["file"], entry["reason"], entry["scope"]]))
            .collect();
        w.assertion(
            "each omission identifies the file, reason and scope in the local result".into(),
            json!(omissions)
                == json!([
                    [allow, "private-word", "line"],
                    [current_path, "private-word", "line"],
                    [current_path, "credential", "literal"],
                    [current_path, "private-word", "line"],
                    [current_path, "credential", "literal"],
                ]),
        )?;
        let diff = git(
            &f.repo,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                &base,
                "HEAD",
            ],
        )?;
        let original_lines = [
            format!("+{other_word}"),
            format!(" // {base_word}"),
            format!(" {base_credential}"),
            format!("+// {other_word}"),
            format!("+{credential}"),
        ]
        .map(|needle| {
            diff.lines()
                .position(|line| line == needle.as_str())
                .map_or(0, |index| index + 1)
        });
        observe(w, observations, "originalDiffLines", json!(original_lines));
        let reported_lines: Vec<_> = withheld.iter().map(|entry| &entry["diffLine"]).collect();
        w.assertion(
            "the receipt keeps the original unified diff line numbers".into(),
            json!(reported_lines) == json!(original_lines),
        )?;
        let verification = attachment(&prompt, "verification.json")?;
        let output = &verification["commands"][0]["output"];
        observe(
            w,
            observations,
            "internalVerificationOutput",
            output.clone(),
        );
        w.assertion(
            "the verification JSON preserves the same allowed wording".into(),
            output
                .as_str()
                .is_some_and(|text| text.contains(&check_output)),
        )?;
        let (_, handoff) = f.status(w, exe, run_id(&internal)?, &["--handoff".into()])?;
        w.assertion(
            "the handoff reports evidence loss".into(),
            handoff
                .as_ref()
                .is_some_and(|receipt| receipt["screening"]["diffLinesWithheld"] == 5),
        )?;

        plan["publicRepo"] = json!(true);
        plan["checks"] = json!([]);
        write_json(&args, &plan)?;
        let mut blocked = FlowWorld::review("blocked", vec![]);
        blocked["notVerified"] = json!(["Required lines were withheld."]);
        f.answer("review", &blocked)?;
        let (code, waiting) = branch_review(w, exe, &f.repo, &args)?;
        let (code, public) = allow_review_lines(
            w,
            exe,
            &f,
            code,
            &waiting,
            4,
            &[own_word, other_word, marked, base_word, base_marked],
            1,
        )?;
        w.assertion(
            "public screening and a block without findings remain authoritative".into(),
            code == 2
                && public["verdict"] == "blocked"
                && public["screening"]["forkAllowlistApplied"] == false,
        )?;
        let public_prompt = review_prompt(&public)?;
        let path_visible = public_prompt.contains(&current_path);
        observe(
            w,
            observations,
            "publicPromptHasPrivatePath",
            json!(path_visible),
        );
        w.assertion(
            "public review omits the private path and unapproved base lines".into(),
            !path_visible
                && !public_prompt.contains(base_word)
                && !public_prompt.contains(base_marked),
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn allow_review_lines(
    w: &mut World,
    exe: &Path,
    f: &FlowWorld,
    code: i32,
    waiting: &Value,
    count: usize,
    private_values: &[&str],
    prior_turns: usize,
) -> io::Result<(i32, Value)> {
    let id = run_id(waiting)?;
    let (status_code, status) = f.status(w, exe, id, &[])?;
    let status = status.unwrap_or(Value::Null);
    let events = fs::read_to_string(w.zhome.join("flows").join(id).join("events.jsonl"))?;
    let entries: Vec<Value> = events
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let event = entries
        .iter()
        .rev()
        .find(|entry| entry["kind"] == "waiting" && entry["step"] == "review privacy")
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "missing review privacy question",
            )
        })?;
    let lines = array(&event["lines"], "review privacy lines")?;
    let question = status["question"].as_str().unwrap_or("");
    let complete = lines.iter().all(|line| {
        let file = line["file"].as_str().unwrap_or("");
        let digest = line["digest"].as_str().unwrap_or("");
        !file.is_empty()
            && line["line"].as_u64().is_some_and(|n| n > 0)
            && digest.len() == 64
            && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            && question.contains(&format!(
                "{}:{} ({}) digest {}",
                file,
                line["line"],
                line["reason"].as_str().unwrap_or(""),
                digest
            ))
    });
    let reasons: Vec<_> = lines
        .iter()
        .map(|line| line["reason"].as_str().unwrap_or(""))
        .collect();
    w.assertion(
        "review privacy waits with exact line receipts before another model call".into(),
        code == 2
            && waiting["status"] == "waiting"
            && status_code == 0
            && status["status"] == "waiting"
            && status["reason"] == "review privacy choice"
            && status["answerForm"]["template"]
                .as_str()
                .is_some_and(|text| {
                    text.contains("allow")
                        && text.contains("stop")
                        && text.contains("file:line:digest")
                })
            && lines.len() == count
            && complete
            && reasons
                .iter()
                .filter(|reason| **reason == "private-word")
                .count()
                == count - 1
            && reasons
                .iter()
                .filter(|reason| **reason == "credential")
                .count()
                == 1
            && f.steps()?.len() == prior_turns,
    )?;
    let waiting_question = waiting["question"].as_str().unwrap_or("");
    let status_text = status.to_string();
    w.assertion(
        "the question, status and journal omit withheld values".into(),
        private_values.iter().all(|value| {
            !waiting_question.contains(*value)
                && !status_text.contains(*value)
                && !events.contains(*value)
        }),
    )?;
    let mut answer = String::from("allow");
    for line in lines {
        answer.push_str(&format!(
            "\nline: {}:{}:{}",
            line["file"].as_str().unwrap_or(""),
            line["line"],
            line["digest"].as_str().unwrap_or("")
        ));
    }
    let reply = w.dir.join("review-privacy-answer.txt");
    fs::write(&reply, answer)?;
    let (reply_code, recorded) = flow(
        w,
        exe,
        &f.repo,
        &["reply", id, "--file", &reply.to_string_lossy()],
    )?;
    w.assertion(
        "the exact privacy receipts are accepted".into(),
        reply_code == 0 && recorded["status"] == "ready",
    )?;
    flow(w, exe, &f.repo, &["branch-review", "--resume", id])
}

pub fn flow_branch_review_coordinator_rounds(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-branch-review-coordinator-rounds";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        fs::write(f.repo.join("src/math.mjs"), FIXED)?;
        fixture_commit(&f.repo, &["-qm", "implement clamp", "--", "src/math.mjs"])?;
        let head = git(&f.repo, &["rev-parse", "HEAD"])?;
        let tree = git(&f.repo, &["rev-parse", "HEAD^{tree}"])?;
        observe(
            w,
            observations,
            "candidateRevision",
            json!({"head": head, "tree": tree}),
        );

        let receipt = w.dir.join("verification-receipt.json");
        let args = w.dir.join("review-args.json");
        let plan = json!({
            "repo": f.repo,
            "base": f.base,
            "head": head,
            "label": "clamp-review",
            "author": "codex/fake-writer",
            "verificationFile": receipt,
        });
        let run = |w: &mut World, key: &str, value: Value| {
            let mut input = plan.clone();
            input[key] = value;
            write_json(&args, &input)?;
            branch_review(w, exe, &f.repo, &args)
        };

        let command = json!({
            "command": "node test/math.test.mjs",
            "exitCode": 0,
            "output": "clamp ok",
        });
        write_json(&receipt, &json!({"tree": head, "commands": [command]}))?;
        let (code, wrong_tree) = run(w, "rounds", json!(2))?;
        w.assertion(
            "another tree is rejected at the gate".into(),
            code == 2 && refused_contains(&wrong_tree, "exact candidate tree"),
        )?;

        let mut failed_command = command.clone();
        failed_command["exitCode"] = json!(3);
        write_json(
            &receipt,
            &json!({"tree": tree, "commands": [failed_command]}),
        )?;
        let (code, failed) = run(w, "rounds", json!(2))?;
        w.assertion(
            "a failing check is refused as passing evidence".into(),
            code == 2 && refused_contains(&failed, "exitCode 0"),
        )?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterInvalidEvidence", json!(steps));
        w.assertion(
            "invalid evidence does not call a reviewer".into(),
            steps.is_empty(),
        )?;

        write_json(
            &receipt,
            &json!({"head": head, "tree": tree, "commands": [command]}),
        )?;
        f.answer(
            "review",
            &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
        )?;
        let (code, first) = run(w, "rounds", json!(2))?;
        w.assertion(
            "the first round pins the candidate evidence and the chain limit".into(),
            json!([
                code,
                first["reviewRound"],
                first["reviewLimit"],
                first["verificationReceipt"]["tree"]
            ]) == json!([2, 1, 2, tree]),
        )?;
        let first_prompt = review_prompt(&first)?;
        let receipt = attachment(&first_prompt, "verification.json")?;
        let evidence = json!([receipt["provenance"], receipt["commands"]]);
        observe(w, observations, "coordinatorVerification", evidence.clone());
        w.assertion(
            "the review sees the externally reported command, exit and output".into(),
            evidence == json!(["coordinator", [command]]),
        )?;

        f.answer("review", &FlowWorld::review("approved", vec![]))?;
        let first_id = run_id(&first)?;
        let (code, second) = run(w, "previousReview", json!(first_id))?;
        w.assertion(
            "the second round inherits the first round limit".into(),
            json!([
                code,
                second["reviewRound"],
                second["reviewLimit"],
                second["previousReview"]
            ]) == json!([0, 2, 2, first_id]),
        )?;
        let second_prompt = review_prompt(&second)?;
        let history = attachment(&second_prompt, "previous-branch-reviews.json")?;
        let history: Vec<_> = array(&history, "previous branch reviews")?
            .iter()
            .map(|entry| {
                json!([
                    entry["runId"],
                    entry["head"],
                    entry["review"]["findings"][0]["id"]
                ])
            })
            .collect();
        observe(w, observations, "previousReviewFindings", json!(history));
        w.assertion(
            "the next reviewer receives the preceding finding with its revision".into(),
            json!(history) == json!([[first_id, head, "F1"]]),
        )?;

        let (code, exhausted) = run(w, "previousReview", json!(run_id(&second)?))?;
        w.assertion(
            "the chain stops before round three".into(),
            code == 2 && refused_contains(&exhausted, "limit of 2"),
        )?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterReviewLimit", json!(steps));
        w.assertion(
            "only the two requested rounds submit a review".into(),
            steps == ["review", "review"],
        )
    })
}

pub fn flow_project_domains(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-project-domains";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let cwd = w.dir.clone();
        let config = ".zodchi/workflows.json";
        fs::create_dir_all(f.repo.join(".zodchi"))?;
        let select = |domains: &[&str]| -> io::Result<()> {
            write_json(&f.repo.join(config), &json!({"domains": domains}))?;
            git(&f.repo, &["add", "--", config])?;
            fixture_commit(&f.repo, &["-qm", "select workflow domains"])?;
            Ok(())
        };
        let repo_arg = f.repo.to_string_lossy();
        select(&[])?;
        let (_, first) = flow(w, exe, &cwd, &["list", "--repo", &repo_arg])?;
        let (_, installed) = flow(w, exe, &cwd, &["list"])?;
        let core: Vec<_> = array(&installed["workflows"], "installed workflows")?
            .iter()
            .filter(|item| item["domain"] == "core")
            .map(|item| &item["name"])
            .collect();
        let selected: Vec<_> = array(&first["workflows"], "project workflows")?
            .iter()
            .map(|item| &item["name"])
            .collect();
        w.assertion(
            "disabling optional domains lists exactly the installed core workflows".into(),
            selected == core,
        )?;
        w.assertion(
            "the development core remains available".into(),
            core.iter()
                .any(|name| name.as_str() == Some("code-package"))
                && core
                    .iter()
                    .any(|name| name.as_str() == Some("design-brief")),
        )?;

        let args = w.dir.join("review.json");
        write_json(
            &args,
            &json!({"label": "review", "repo": f.repo, "base": f.base, "author": ["codex/fake-writer"]}),
        )?;
        let (code, _) = branch_review(w, exe, &cwd, &args)?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterDisabledReview", json!(steps));
        w.assertion(
            "a disabled domain is refused before any model turn".into(),
            code == 2 && steps.is_empty(),
        )?;
        select(&["web-apps"])?;
        let (_, after) = flow(w, exe, &cwd, &["list", "--repo", &repo_arg])?;
        w.assertion(
            "the newly selected domain adds branch-review".into(),
            after["workflows"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["name"] == "branch-review")),
        )
    })
}

fn flow(w: &mut World, exe: &Path, cwd: &Path, args: &[&str]) -> io::Result<(i32, Value)> {
    let argv = std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let (code, stdout, _) = w.command(exe, &argv, cwd)?;
    Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
}

fn branch_review(w: &mut World, exe: &Path, cwd: &Path, args: &Path) -> io::Result<(i32, Value)> {
    flow(
        w,
        exe,
        cwd,
        &["branch-review", "--args", &args.to_string_lossy()],
    )
}

fn write_json(file: &Path, value: &Value) -> io::Result<()> {
    fs::write(file, serde_json::to_vec(value)?)
}

fn run_id(result: &Value) -> io::Result<&str> {
    result["runId"]
        .as_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "review result has no run ID"))
}

fn review_prompt(result: &Value) -> io::Result<String> {
    let journal = result["journal"].as_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "review result has no journal path",
        )
    })?;
    let request = Path::new(journal)
        .join("requests")
        .join(format!("flow-{}-review.json", run_id(result)?));
    let value: Value = serde_json::from_slice(&fs::read(&request)?)?;
    value["prompt"].as_str().map(str::to_owned).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("missing prompt in {}", request.display()),
        )
    })
}

fn attachment(prompt: &str, name: &str) -> io::Result<Value> {
    let open = format!("<attachment path=\"{name}\">\n");
    let contents = prompt
        .split_once(&open)
        .and_then(|(_, body)| body.split_once("\n</attachment>"))
        .map(|(contents, _)| contents)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("missing {name}")))?;
    Ok(serde_json::from_str(contents)?)
}

fn array<'a>(value: &'a Value, name: &str) -> io::Result<&'a [Value]> {
    value.as_array().map(Vec::as_slice).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{name} is not an array"),
        )
    })
}

fn refused_contains(result: &Value, needle: &str) -> bool {
    result["refused"]
        .as_str()
        .is_some_and(|reason| reason.contains(needle))
}
