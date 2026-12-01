use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

const MATH: &str = "src/math.mjs";
const OTHER: &str = "src/other.mjs";
const CONFIG: &str = ".zodchi/verify.json";
const CONTINUATION_CUT: &[(&str, &str)] = &[("ZODCHI_FLOW_CUT", "submit write continue 1")];
const VAULT: &str = "Use the API key from the vault";

struct Call {
    code: i32,
    value: Value,
    stdout: String,
    stderr: String,
}

fn call(
    w: &mut World,
    exe: &Path,
    args: &[&str],
    cwd: &Path,
    env: &[(&str, &str)],
) -> io::Result<Call> {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let (code, stdout, stderr) = w.command_with_env(exe, &args, cwd, env)?;
    let value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
    Ok(Call {
        code,
        value,
        stdout,
        stderr,
    })
}

fn package(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> io::Result<Call> {
    let mut argv = vec!["flow", "code-package"];
    argv.extend_from_slice(args);
    call(w, exe, &argv, &f.repo, env)
}

fn args_file(w: &World, f: &FlowWorld, extra: &Value) -> io::Result<PathBuf> {
    let index = w.commands.len() + 1;
    let file = w
        .dir
        .join(format!("args-00000000-0000-4000-8000-{index:012x}.json"));
    f.args(&file, extra)?;
    Ok(file)
}

fn start(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    extra: Value,
    env: &[(&str, &str)],
) -> io::Result<Call> {
    let file = args_file(w, f, &extra)?;
    package(w, f, exe, &["--args", &file.to_string_lossy()], env)
}

fn resume(w: &mut World, f: &FlowWorld, exe: &Path, id: &str) -> io::Result<Call> {
    package(w, f, exe, &["--resume", id], &[])
}

fn check(w: &mut World, name: &str, passed: bool) -> io::Result<()> {
    let recorded = name.split_once(": ").map_or(name, |(prefix, _)| prefix);
    w.assertion(recorded.into(), passed)
}

fn equal(w: &mut World, name: &str, actual: Value, expected: Value) -> io::Result<()> {
    check(w, name, actual == expected)
}

fn checkpoint(w: &World, observations: &mut Observations, name: &str, value: Value) -> Value {
    observe(w, observations, name, value.clone());
    value
}

fn contains(value: &Value, needle: &str) -> bool {
    value.as_str().is_some_and(|text| text.contains(needle))
}

fn text(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "expected a fixture string"))
}

fn rows(value: &Value) -> io::Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "expected a fixture array"))
}

fn found(entries: &[Value], predicate: impl FnMut(&&Value) -> bool) -> io::Result<&Value> {
    entries
        .iter()
        .find(predicate)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing fixture receipt"))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn put_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn append(path: &Path, data: &str) -> io::Result<()> {
    fs::OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(data.as_bytes())
}

fn first_run(w: &World) -> io::Result<String> {
    let entries = fs::read_dir(w.zhome.join("flows"))?.collect::<io::Result<Vec<_>>>()?;
    let entry = entries
        .into_iter()
        .map(|entry| entry.file_name())
        .min()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "fixture has no Flow runs"))?;
    entry
        .into_string()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 run ID"))
}

fn turns(f: &FlowWorld) -> io::Result<Vec<Value>> {
    FlowWorld::journal(&f.codex.join("fake-turns.jsonl"))
}

fn prompt(turn: &Value) -> io::Result<&str> {
    text(&turn["prompt"])
}

fn attachment<'a>(prompt: &'a str, path: &str) -> Option<&'a str> {
    let (_, body) = prompt.split_once(&format!("<attachment path=\"{path}\">\n"))?;
    body.split_once("\n</attachment>")
        .map(|(contents, _)| contents)
}

fn has_attachment(prompt: &str, path: &str, contents: &str) -> bool {
    prompt.contains(&format!(
        "<attachment path=\"{path}\">\n{contents}\n</attachment>"
    ))
}

fn report(status: &str, writes: Value) -> Value {
    json!({"status":status,"flowWrites":writes,"summary":status,"criteria":[],"questions":[],"changedFiles":[],"checks":[]})
}

fn stage_fixture(f: &FlowWorld, files: &[&str], message: &str) -> io::Result<()> {
    let mut args = vec!["add", "--"];
    args.extend_from_slice(files);
    git(&f.repo, &args)?;
    fixture_commit(&f.repo, &["-qm", message])?;
    Ok(())
}

fn approve(f: &FlowWorld) -> io::Result<()> {
    f.answer("review 1", &FlowWorld::review("approved", vec![]))
}

fn exact_edit(f: &FlowWorld, original: &str, old: &str, new: &str) -> io::Result<Value> {
    let mut change = f.modify_from(MATH, original, "")?;
    change["content"] = Value::Null;
    change["edits"] = json!([{"old":old,"new":new}]);
    Ok(change)
}

fn answer_patch(f: &FlowWorld, step: &str, changes: Vec<Value>) -> io::Result<()> {
    f.answer(step, &FlowWorld::patch(changes, "clamp keeps x in range"))
}

pub fn flow_agent_setup(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-agent-setup";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        let test = "test/server.test.mjs";
        let setup = "node install-fixture.mjs";
        let test_command = format!("node --test {test}");
        let config = f.repo.join(CONFIG);
        fs::create_dir_all(f.repo.join(".zodchi"))?;
        put_json(&config, &json!({"setup":[setup]}))?;
        append(&f.repo.join(".gitignore"), "\nnode_modules/\n")?;
        fs::write(
            f.repo.join("install-fixture.mjs"),
            r#"import fs from "node:fs";
      fs.mkdirSync("node_modules/fixture-runtime", { recursive: true });
      fs.writeFileSync("node_modules/fixture-runtime/index.js", 'module.exports = "ready";');
      fs.appendFileSync("node_modules/install-count", "1");
    "#,
        )?;
        fs::write(
            f.repo.join("server.mjs"),
            r#"import { createServer } from "node:http";
      import body from "fixture-runtime";
      const server = createServer((_req, res) => res.end(body));
      server.listen(0, "127.0.0.1", async () => {
        try { console.log(await (await fetch("http://127.0.0.1:" + server.address().port)).text()); }
        finally { server.close(); }
      });
    "#,
        )?;
        fs::write(
            f.repo.join(test),
            r#"import { execFileSync } from "node:child_process";
      import fs from "node:fs";
      import assert from "node:assert/strict";
      import test from "node:test";
      test("server resolves a workspace dependency", () => {
        const result = execFileSync(process.execPath, ["server.mjs"], { encoding: "utf8", timeout: 8000, windowsHide: true });
        assert.equal(result.trim(), "ready");
        assert.equal(fs.readFileSync("node_modules/install-count", "utf8"), "1");
      });
    "#,
        )?;
        stage_fixture(
            &f,
            &[
                CONFIG,
                ".gitignore",
                "server.mjs",
                "install-fixture.mjs",
                test,
            ],
            "Add server and an offline dependency fixture",
        )?;
        let writer = |step, status, writes| {
            let mut answer = report(status, writes);
            answer["flowNodeTest"] = json!(test);
            f.answer(step, &answer)
        };
        writer(
            "write",
            "more",
            json!({(MATH):format!("// The range still needs to be enforced.\n{STUB}")}),
        )?;
        writer("write continue 1", "done", json!({}))?;
        writer("fix 1.1", "done", json!({(MATH):FIXED}))?;
        f.answer(
            "review 1",
            &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
        )?;
        writer(
            "close 1",
            "done",
            json!({(MATH):format!("// clamp keeps x in range.\n{FIXED}")}),
        )?;
        f.answer("review 2", &FlowWorld::review("approved", vec![]))?;

        let cut = start(
            w,
            &f,
            exe,
            json!({"mode":"agent","checks":[setup,"node test/math.test.mjs"],"verify":[test_command]}),
            CONTINUATION_CUT,
        )?;
        check(
            w,
            "the run is cut after submitting the continuation",
            cut.code == 75,
        )?;
        put_json(&config, &json!({"setup":["exit 93"]}))?;
        let run_id = first_run(w)?;
        let result = resume(w, &f, exe, &run_id)?;
        equal(
            w,
            "the separate engine checks pass and the package is approved",
            json!([result.code, result.value["approved"]]),
            json!([0, true]),
        )?;
        let journal = Path::new(text(&result.value["journal"])?);
        let events = FlowWorld::journal(&journal.join("events.jsonl"))?;
        let author_checks = events
            .iter()
            .filter(|e| {
                e["kind"] == "done"
                    && e["result"]["checks"]
                        .as_array()
                        .is_some_and(|checks| !checks.is_empty())
            })
            .map(|e| {
                let receipt = &e["result"]["checks"][0];
                Ok(json!([
                    e["step"],
                    receipt["exitCode"],
                    text(&receipt["result"])?.contains("ERR_MODULE_NOT_FOUND")
                ]))
            })
            .collect::<io::Result<Vec<_>>>()?;
        let actual = checkpoint(w, observations, "authorChecks", json!(author_checks));
        equal(
            w,
            "the writer runs the server test before handing off each step",
            actual,
            json!([
                ["write", 0, false],
                ["write continue 1", 0, false],
                ["fix 1.1", 0, false],
                ["close 1", 0, false]
            ]),
        )?;
        let preparations = events
            .iter()
            .filter(|e| e["kind"] == "writer prepared")
            .map(|e| {
                let mut values = vec![e["step"].clone()];
                values.extend(
                    rows(&e["setup"]["evidence"])?
                        .iter()
                        .map(|row| json!([row["source"], row["command"], row["exitCode"]])),
                );
                Ok(values)
            })
            .collect::<io::Result<Vec<_>>>()?;
        let actual = checkpoint(w, observations, "writerPreparations", json!(preparations));
        let expected =
            ["write", "fix 1.1", "close 1"].map(|step| json!([step, ["project.setup", setup, 0]]));
        equal(w, "each fresh writer copy is prepared once from the recorded base plan, even across resume", actual, json!(expected))?;
        let sources = rows(&result.value["verification"]["evidence"])?
            .iter()
            .map(|entry| &entry["source"])
            .collect::<Vec<_>>();
        equal(
            w,
            "writer setup never counts as candidate verification",
            json!(sources),
            json!(["checks", "checks", "args.verify"]),
        )?;
        let observed_turns = turns(&f)?;
        for (round, expected) in [
            (1, &["write", "write continue 1", "fix 1.1"][..]),
            (2, &["close 1"][..]),
        ] {
            let reviewer = found(&observed_turns, |turn| {
                turn["step"] == format!("review {round}")
            })?;
            let attached = attachment(prompt(reviewer)?, "writer-checks.json");
            check(
                w,
                "review receives the writer's workspace checks",
                attached.is_some_and(|body| !body.is_empty()),
            )?;
            let value: Value = serde_json::from_str(attached.unwrap_or_default())?;
            let checks = rows(&value["checks"])?
                .iter()
                .map(|entry| json!([entry["step"], entry["command"], entry["exitCode"]]))
                .collect::<Vec<_>>();
            let actual = checkpoint(
                w,
                observations,
                &format!("review{round}WriterChecks"),
                json!(checks),
            );
            let expected = expected
                .iter()
                .map(|step| json!([step, test_command, 0]))
                .collect::<Vec<_>>();
            equal(w, "review receives the writer checks for this round, including their commands and exit codes", actual, json!(expected))?;
        }
        let installed = f.repo.join("node_modules").try_exists()?;
        observe(w, observations, "sourceDependenciesExist", json!(installed));
        check(w, "setup leaves the source checkout untouched", !installed)
    })
}

fn setup_state(f: &FlowWorld, result: &Call) -> io::Result<Value> {
    let failure = &result.value["setupFailure"];
    let evidence = rows(&failure["evidence"])?
        .iter()
        .map(|entry| json!([entry["source"], entry["exitCode"]]))
        .collect::<Vec<_>>();
    Ok(json!([result.code, failure["step"], evidence, f.steps()?]))
}

pub fn flow_agent_setup_failure(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-agent-setup-failure";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let f = FlowWorld::create(w)?;
        fs::create_dir_all(f.repo.join(".zodchi"))?;
        put_json(&f.repo.join(CONFIG), &json!({"setup":["exit 93"]}))?;
        fs::write(
            f.repo.join("setup.mjs"),
            r#"import fs from "node:fs";
      import os from "node:os";
      import path from "node:path";
      const flag = path.join(os.homedir(), "tool-ready");
      if (!fs.existsSync(flag)) {
        console.error("fixture tool missing");
        process.exit(23);
      }
      if (fs.readFileSync(flag, "utf8") === "dirty") fs.appendFileSync("src/math.mjs", "// setup touched source\n");
    "#,
        )?;
        stage_fixture(
            &f,
            &[CONFIG, "setup.mjs"],
            "Add setup required by the fixture",
        )?;
        let setup = ["node setup.mjs", "node --version"];
        let expert = start(w, &f, exe, json!({"setup":setup}), &[])?;
        check(
            w,
            "setup requires agent mode",
            expert.code == 2
                && contains(&expert.value["refused"], "args.setup applies to agent mode"),
        )?;
        let failed = start(w, &f, exe, json!({"mode":"agent","setup":setup}), &[])?;
        let expected = json!([2, "setup write", [["args.setup", 23]], []]);
        let actual = checkpoint(
            w,
            observations,
            "firstSetupFailure",
            setup_state(&f, &failed)?,
        );
        equal(w, "the first failure records its real exit code and stops before any later command or model turn", actual, expected.clone())?;
        let log = fs::read_to_string(text(&failed.value["setupFailure"]["evidence"][0]["log"])?)?;
        observe(w, observations, "setupFailureLog", json!(log));
        check(
            w,
            "the log explains the failure",
            log.contains("fixture tool missing"),
        )?;
        let run_id = text(&failed.value["runId"])?;
        let flag = w.home.join("tool-ready");
        fs::write(&flag, "dirty")?;
        let resumed = resume(w, &f, exe, run_id)?;
        let actual = checkpoint(
            w,
            observations,
            "resumedSetupFailure",
            setup_state(&f, &resumed)?,
        );
        equal(w, "a plain resume retains the failure", actual, expected)?;
        let retry = ["--resume", run_id, "--rerun", "setup write"];
        let dirty = package(w, &f, exe, &retry, &[])?;
        let steps = f.steps()?;
        observe(w, observations, "stepsAfterDirtySetup", json!(steps));
        check(
            w,
            "even a zero exit code cannot admit a setup that changed source files",
            dirty.code == 2
                && contains(&dirty.value["setupFailure"]["why"], MATH)
                && steps.is_empty(),
        )?;
        fs::write(flag, "ready")?;
        f.answer("write", &report("done", json!({(MATH):FIXED})))?;
        approve(&f)?;
        let result = package(w, &f, exe, &retry, &[])?;
        let steps = checkpoint(w, observations, "stepsAfterSetupRetry", json!(f.steps()?));
        equal(
            w,
            "the same run succeeds with the explicit args setup and a clean writer copy",
            json!([
                result.code,
                result.value["runId"],
                result.value["approved"],
                steps
            ]),
            json!([0, run_id, true, ["write", "review 1"]]),
        )
    })
}

pub fn flow_agent_continue(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-agent-continue";
    record_flow(
        bin,
        out,
        scratch,
        id,
        "flow-agent-continue-screening",
        |w, exe, observations| {
            let shaped_value = format!("ghp_{}", "fixturevalue".repeat(3));
            screening(w, exe, observations, &shaped_value)?;
            *w = w.next_fixture("flow-agent-continue-privacy-revise")?;
            privacy_revision(w, exe, observations)?;
            *w = w.next_fixture("flow-agent-continue-allowed-line")?;
            allowed_line(w, exe, observations)?;
            *w = w.next_fixture("flow-agent-continue-expert")?;
            expert(w, exe, observations, &shaped_value)?;
            *w = w.next_fixture("flow-agent-continue-expert-repair")?;
            expert_repair(w, exe, observations, &shaped_value)?;
            *w = w.next_fixture(id)?;
            continuation(w, exe, observations)?;
            *w = w.next_fixture("flow-agent-continue-no-progress")?;
            writer_progress(w, exe, observations)
        },
    )
}

fn run_screened(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    files: &[&str],
    env: &[(&str, &str)],
    allowance: Option<&str>,
) -> io::Result<Call> {
    let mut args = json!({"mode":"agent","files":files,"checks":[],"verify":[]});
    if let Some(entry) = allowance {
        args["allowInputLines"] = json!([entry]);
    }
    start(w, f, exe, args, env)
}

fn assert_refused(
    w: &mut World,
    f: &FlowWorld,
    observations: &mut Observations,
    result: &Call,
    locations: &[&str],
    hidden: &[&str],
) -> io::Result<()> {
    check(
        w,
        "the gate refuses with the file, line, and reason for each omission",
        result.code == 2
            && locations
                .iter()
                .all(|part| contains(&result.value["refused"], part)),
    )?;
    check(
        w,
        "the refusal leaves the matched text out of its diagnostics",
        hidden
            .iter()
            .all(|&value| !result.stdout.contains(value) && !result.stderr.contains(value)),
    )?;
    let state = checkpoint(
        w,
        observations,
        "stateAfterScreeningRefusal",
        json!([
            w.zhome.join("flows").try_exists()?,
            w.home.join(".zodchi/packages").try_exists()?,
            f.steps()?
        ]),
    );
    equal(
        w,
        "the refusal creates no journal or claim and submits no model call",
        state,
        json!([false, false, []]),
    )
}

fn screening(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    shaped_value: &str,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let private_brief = "fixture-brief-internal-shorthand";
    let private_file = "fixture-file-internal-shorthand";
    let api_suffix = "fixturevalue".repeat(3);
    let api_value = ["sk", "live", api_suffix.as_str()].join("-");
    let url_value = "fixture-url-inline-value";
    let credential_url = format!("https://fixture:{url_value}@example.invalid/");
    let key_type = ["PRIVATE", "KEY"].join(" ");
    let key_body = "fixture-key-body";
    let clean_brief = fs::read(&f.brief)?;
    fs::write(
        w.zhome.join("private-words.txt"),
        format!("{private_brief}\n"),
    )?;
    fs::write(&f.brief, format!("# Screening fixture\n{private_brief}\n"))?;
    let refused = run_screened(w, &f, exe, &[MATH], &[], None)?;
    assert_refused(
        w,
        &f,
        observations,
        &refused,
        &["the brief:2 (private-word)"],
        &[private_brief],
    )?;
    fs::write(&f.brief, clean_brief)?;

    let denylist = w.dir.join("omit.txt");
    fs::write(&denylist, format!("{private_file}\n"))?;
    let denylist = denylist.to_string_lossy();
    let env = [("ZODCHI_DENYLIST", denylist.as_ref())];
    let notes = "src/notes.txt";
    let settings = "src/settings.txt";
    let base_files = [notes, settings];
    fs::write(f.repo.join(notes), format!("Notes\n{private_file}\n"))?;
    fs::write(f.repo.join(settings), format!("Settings\n{shaped_value}\n{credential_url}\n-----BEGIN {key_type}-----\n{key_body}\n-----END {key_type}-----\napi_key = {}\nVisible footer\n", json!(api_value)))?;
    let base_binary = "src/task-list.bin";
    let mut data = vec![0];
    data.extend_from_slice(shaped_value.as_bytes());
    data.push(255);
    fs::write(f.repo.join(base_binary), data)?;
    stage_fixture(
        &f,
        &[notes, settings, base_binary],
        "Add screening fixtures",
    )?;
    let refused = run_screened(w, &f, exe, &base_files, &env, None)?;
    let mut locations = vec![format!("{notes}:2 (private-word)")];
    locations.extend((2..=7).map(|line| format!("{settings}:{line} (credential)")));
    let locations = locations.iter().map(String::as_str).collect::<Vec<_>>();
    assert_refused(
        w,
        &f,
        observations,
        &refused,
        &locations,
        &[private_file, shaped_value, &api_value, url_value, key_body],
    )?;
    for entry in [
        "src/missing.txt:1".into(),
        format!("{settings}:99"),
        format!("{settings}:1"),
        format!("{notes}:2"),
        format!("{settings}:5"),
    ] {
        let invalid = run_screened(w, &f, exe, &base_files, &env, Some(&entry))?;
        check(
            w,
            &format!("the allowance {entry} is a wrong call"),
            invalid.code == 1 && invalid.stderr.contains("allowInputLines"),
        )?;
        check(
            w,
            "the allowance error leaves private text out of its diagnostics",
            [&invalid.stdout, &invalid.stderr]
                .iter()
                .all(|text| !text.contains(private_file) && !text.contains(key_body)),
        )?;
    }
    let state = checkpoint(
        w,
        observations,
        "stateAfterInvalidAllowances",
        json!([f.claim()?, f.steps()?]),
    );
    equal(
        w,
        "a wrong allowance creates no claim and submits no model call",
        state,
        json!([null, []]),
    )?;

    let inline_value = ["fixture-added", "9X3f7D2e"].join("-");
    let inline_line = format!(
        "const {} = {};",
        ["to", "ken"].concat(),
        json!(inline_value)
    );
    let contents = format!("{FIXED}\n{inline_line}\n");
    f.answer("write", &report("done", json!({(MATH):contents})))?;
    approve(&f)?;
    let withheld = run_screened(w, &f, exe, &[MATH, base_binary], &[], None)?;
    let steps = checkpoint(
        w,
        observations,
        "stepsAfterWithheldWrite",
        json!(f.steps()?),
    );
    equal(
        w,
        "a writer-created credential requests a privacy choice before calling the reviewer",
        json!([withheld.code, withheld.value["verdict"], steps]),
        json!([2, null, ["write"]]),
    )?;
    check(
        w,
        "the credential-shaped bytes in the claimed base binary pass the gate",
        withheld.value["runId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
            && withheld.value["refused"].is_null(),
    )?;
    let commit = git(&f.repo, &["rev-parse", "HEAD"])?;
    let branch = git(&f.repo, &["symbolic-ref", "HEAD"])?;
    observe(
        w,
        observations,
        "withheldBranchHead",
        json!({"commit":commit,"branch":branch}),
    );
    let rounds = rows(&withheld.value["rounds"])?
        .iter()
        .map(|round| json!([round["n"], round["commit"]["commit"]]))
        .collect::<Vec<_>>();
    equal(
        w,
        "the waiting round has not yet recorded a review receipt",
        json!(rounds),
        json!([]),
    )?;
    let journal = Path::new(text(&withheld.value["journal"])?);
    let id = text(&withheld.value["runId"])?;
    let events = FlowWorld::journal(&journal.join("events.jsonl"))?;
    let privacy = found(&events, |event| {
        event["reason"] == "candidate privacy choice"
    })?;
    let line = &privacy["lines"][0];
    let digest = text(&line["digest"])?;
    let description = format!("{MATH}:3 (credential) digest {digest}");
    check(
        w,
        "the owner question names the round, candidate line, reason, and digest",
        withheld.value["status"] == "waiting"
            && withheld.value["stoppedAt"] == "privacy screening at privacy 1.0"
            && privacy["candidate"] == commit
            && privacy["lines"]
                .as_array()
                .is_some_and(|lines| lines.len() == 1)
            && line["file"] == MATH
            && line["line"] == 3
            && !digest.is_empty()
            && ["round 1", &description]
                .iter()
                .all(|part| contains(&withheld.value["question"], part)),
    )?;
    let reply_command = format!("zodchi flow reply {id} --file <answer.txt>");
    check(
        w,
        "the next step gives the reply command and distinguishes path approval",
        [&reply_command, &"path approval is separate".to_owned()]
            .iter()
            .all(|part| contains(&withheld.value["next"], part)),
    )?;
    let status = flow_status(w, &f, exe, id)?;
    check(
        w,
        "status provides both privacy answers and their line formats",
        status.code == 0
            && status.value["answerForm"]["options"] == json!(["allow", "revise"])
            && status.value["answerForm"]["command"] == reply_command
            && ["line: <file:line:digest>", "line: <file:line>"]
                .iter()
                .all(|part| contains(&status.value["answerForm"]["template"], part)),
    )?;
    let events_text = fs::read_to_string(journal.join("events.jsonl"))?;
    let review_requested = journal
        .join(format!("requests/flow-{id}-review-1.json"))
        .try_exists()?;
    let value_visible = [
        &withheld.stdout,
        &withheld.stderr,
        &status.stdout,
        &status.stderr,
        &events_text,
    ]
    .iter()
    .any(|text| text.contains(inline_value.as_str()));
    observe(
        w,
        observations,
        "withheldReviewState",
        json!([review_requested, value_visible]),
    );
    check(
        w,
        "the stop creates no review request and keeps the value out of diagnostics and events",
        !review_requested && !value_visible,
    )?;
    let answer = w.dir.join("privacy-allow.txt");
    fs::write(&answer, format!("allow\nline: {MATH}:3:{digest}"))?;
    let reply = call(
        w,
        exe,
        &["flow", "reply", id, "--file", &answer.to_string_lossy()],
        &f.repo,
        &[],
    )?;
    check(
        w,
        "the owner allows the exact displayed candidate line",
        reply.code == 0,
    )?;
    let result = resume(w, &f, exe, id)?;
    equal(
        w,
        "the allowed candidate reaches review and is approved",
        json!([result.code, result.value["approved"], f.steps()?]),
        json!([0, true, ["write", "review 1"]]),
    )?;
    let review = request(journal, id, "review-1")?;
    check(
        w,
        "the reviewer sees the explicitly allowed line",
        prompt(&review)?.contains(&inline_line),
    )?;
    let events_text = fs::read_to_string(journal.join("events.jsonl"))?;
    check(
        w,
        "the allowance keeps the value out of the result and journal",
        [&result.stdout, &result.stderr, &events_text]
            .iter()
            .all(|body| !body.contains(&inline_value)),
    )
}

fn privacy_revision(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let value = ["fixture-revise", "4D7e9A2b"].join("-");
    let line = format!("const {} = {};", ["to", "ken"].concat(), json!(value));
    let proposed = format!("{FIXED}\n{line}\n");
    f.answer("write", &report("done", json!({(MATH):proposed})))?;
    approve(&f)?;
    let waiting = run_screened(w, &f, exe, &[MATH], &[], None)?;
    let id = text(&waiting.value["runId"])?;
    let journal = Path::new(text(&waiting.value["journal"])?);
    let status = flow_status(w, &f, exe, id)?;
    let events = fs::read_to_string(journal.join("events.jsonl"))?;
    equal(
        w,
        "the correction run waits at the privacy choice before review",
        json!([
            waiting.code,
            waiting.value["status"],
            waiting.value["stoppedAt"],
            f.steps()?
        ]),
        json!([2, "waiting", "privacy screening at privacy 1.0", ["write"]]),
    )?;
    check(
        w,
        "the correction choice and status identify the line without its value",
        contains(&waiting.value["question"], "src/math.mjs:3 (credential)")
            && status.value["answerForm"]["options"] == json!(["allow", "revise"])
            && contains(&status.value["answerForm"]["template"], "line: <file:line>")
            && !journal
                .join(format!("requests/flow-{id}-review-1.json"))
                .try_exists()?
            && [
                &waiting.stdout,
                &waiting.stderr,
                &status.stdout,
                &status.stderr,
                &events,
            ]
            .iter()
            .all(|body| !body.contains(&value)),
    )?;
    let answer = w.dir.join("privacy-revise.txt");
    fs::write(&answer, format!("revise\nline: {MATH}:3"))?;
    let reply = call(
        w,
        exe,
        &["flow", "reply", id, "--file", &answer.to_string_lossy()],
        &f.repo,
        &[],
    )?;
    check(
        w,
        "the owner requests a correction at the displayed line",
        reply.code == 0,
    )?;
    // Privacy revisions use the patch writer even when the package runs in agent mode.
    answer_patch(
        &f,
        "privacy revise 1.0",
        vec![f.modify_from(MATH, &proposed, FIXED)?],
    )?;
    let result = resume(w, &f, exe, id)?;
    let steps = checkpoint(
        w,
        observations,
        "stepsAfterPrivacyRevision",
        json!(f.steps()?),
    );
    equal(
        w,
        "the correction is checked and reaches review in the same run",
        json!([result.code, result.value["approved"], steps]),
        json!([0, true, ["write", "privacy revise 1.0", "review 1"]]),
    )?;
    let revision = request(journal, id, "privacy-revise-1.0")?;
    let review = request(journal, id, "review-1")?;
    let events_file = journal.join("events.jsonl");
    let events = fs::read_to_string(&events_file)?;
    let receipts = FlowWorld::journal(&events_file)?;
    check(
        w,
        "the corrected candidate is checked before review",
        receipts
            .iter()
            .any(|event| event["kind"] == "done" && event["step"] == "privacy 1.1 checks")
            && fs::read_to_string(f.repo.join(MATH))? == FIXED,
    )?;
    check(
        w,
        "the correction request identifies the line while prompts and journal hide its value",
        prompt(&revision)?.contains("src/math.mjs:3")
            && [
                prompt(&revision)?,
                prompt(&review)?,
                &events,
                &result.stdout,
                &result.stderr,
            ]
            .iter()
            .all(|body| !body.contains(&value)),
    )
}

fn allowed_line(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let fixture_value = ["8d2f097c", "7b3a512e", "b1fc5098", "7e463ad2"].concat();
    let fixture_line = format!("const lockToken = {};", json!(fixture_value));
    // SHA-256 of the fixture line above, excluding the newline.
    let fixture_digest = "74ec15e8df682863ba38f7749a458ffa9550a392b80e30f36de11fd0b6941ec3";
    let seeded = format!("{STUB}{fixture_line}\n");
    let moved = format!("// Keep clamp in range.\n{FIXED}");
    fs::write(f.repo.join(MATH), &seeded)?;
    stage_fixture(&f, &[MATH], "Add the lock fixture")?;
    let refused = start(w, &f, exe, json!({}), &[])?;
    check(
        w,
        "the base fixture is refused with the allowance hint",
        refused.code == 2
            && [
                "src/math.mjs:2 (credential)",
                "or list the lines in allowInputLines after checking they are not secrets",
            ]
            .iter()
            .all(|part| contains(&refused.value["refused"], part)),
    )?;
    answer_patch(&f, "write", vec![exact_edit(&f, &seeded, STUB, &moved)?])?;
    approve(&f)?;
    let args = args_file(w, &f, &json!({"allowInputLines":["src/math.mjs:2"]}))?;
    let args = args.to_string_lossy();
    let cut = package(
        w,
        &f,
        exe,
        &["--args", &args],
        &[("ZODCHI_FLOW_CUT", "commit 1")],
    )?;
    let steps = checkpoint(w, observations, "stepsAtAllowanceCut", json!(f.steps()?));
    equal(
        w,
        "the allowance admits the base and the expert writer attachment",
        json!([cut.code, steps]),
        json!([75, ["write"]]),
    )?;
    let claim = f
        .claim()?
        .ok_or_else(|| io::Error::other("missing allowance claim"))?;
    let run_id = text(&claim["run"])?;
    let result = package(w, &f, exe, &["--resume", run_id, "--args", &args], &[])?;
    let steps = checkpoint(
        w,
        observations,
        "stepsAfterAllowedResume",
        json!(f.steps()?),
    );
    equal(
        w,
        "the allowance follows the unchanged fixture line through the resumed review",
        json!([result.code, result.value["approved"], steps]),
        json!([0, true, ["write", "review 1"]]),
    )?;
    let actual = fs::read_to_string(f.repo.join(MATH))?;
    // This assertion observes the move. Keep the fixture literal out of its checkpoint.
    observe(
        w,
        observations,
        "mathAfterAllowedResume",
        json!(actual.replace(&fixture_value, "<fixture-value>")),
    );
    check(
        w,
        "the line moved down in the patch",
        actual == format!("{moved}{fixture_line}\n"),
    )?;
    let journal = Path::new(text(&result.value["journal"])?);
    let receipt = fs::read_to_string(journal.join("run.json"))?;
    let inputs: Value = serde_json::from_str(&receipt)?;
    let pin = checkpoint(
        w,
        observations,
        "allowancePin",
        inputs["inputs"]["allowInputLines"].clone(),
    );
    equal(
        w,
        "the allowance receipt pins the base path, line number and content digest",
        pin,
        json!([{ "path":MATH,"line":2,"sha256":fixture_digest }]),
    )?;
    let events = fs::read_to_string(journal.join("events.jsonl"))?;
    check(
        w,
        "the allowance receipt and result omit the approved content",
        [&receipt, &events, &result.stdout, &result.stderr]
            .iter()
            .all(|text| !text.contains(fixture_value.as_str())),
    )?;

    let changed_line = fixture_line.replace(&fixture_value, &format!("0{}", &fixture_value[1..]));
    f.answer(
        "write",
        &report("done", json!({(MATH):format!("{moved}{changed_line}\n")})),
    )?;
    let changed = start(
        w,
        &f,
        exe,
        json!({"mode":"agent","allowInputLines":["src/math.mjs:3"]}),
        &[],
    )?;
    let steps = checkpoint(
        w,
        observations,
        "stepsAfterAllowanceInvalidated",
        json!(f.steps()?),
    );
    equal(
        w,
        "editing the literal invalidates the allowance",
        json!([changed.code, changed.value["stoppedAt"], steps]),
        json!([
            2,
            "privacy screening at privacy 1.0",
            ["write", "review 1", "write"]
        ]),
    )?;
    check(
        w,
        "the stop names the changed line",
        contains(&changed.value["question"], "src/math.mjs:3 (credential)"),
    )
}

fn expert(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    shaped_value: &str,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let source = f.repo.join(MATH);
    let folder = format!("{}/input", f.repo.to_string_lossy().replace('\\', "/"));
    let note = format!("// Read fixtures from {folder}");
    let tasks = "const tasks = \"task-list\"; // disk-usage";
    let prefix = format!("{note}\r\n{tasks}\r\n// {VAULT}");
    let before = format!("{prefix}\r\n{}", STUB.trim_end());
    let after = format!("{prefix}\r\n{}", FIXED.trim_end());
    append(
        &f.brief,
        &format!("\n{VAULT}\nKeep the task-list example.\n"),
    )?;
    git(&f.repo, &["config", "core.autocrlf", "false"])?;
    let original = format!("{before}\r\n");
    fs::write(&source, &original)?;
    stage_fixture(&f, &[MATH], "Record the fixture location")?;
    answer_patch(
        &f,
        "write",
        vec![exact_edit(&f, &original, &before, &after)?],
    )?;
    approve(&f)?;
    let result = start(w, &f, exe, json!({}), &[])?;
    let steps = checkpoint(w, observations, "stepsAfterExpertEdit", json!(f.steps()?));
    equal(
        w,
        "the expert's exact edit passes checks and review",
        json!([result.code, result.value["approved"], steps]),
        json!([0, true, ["write", "review 1"]]),
    )?;
    equal(
        w,
        "the expert package records screening without an agent workspace",
        result.value["screening"].clone(),
        json!({"brief":"screened","files":"screened","agentWorkspace":null}),
    )?;
    let calls = turns(&f)?;
    let writer_prompt = prompt(&calls[0])?;
    let reviewer_prompt = prompt(&calls[1])?;
    let writer_source = attachment(writer_prompt, MATH);
    observe(
        w,
        observations,
        "expertWriterAttachment",
        json!(writer_source),
    );
    check(
        w,
        "the writer sees the ordinary lines, original path, and CRLF in the editable fragment",
        has_attachment(writer_prompt, MATH, &before),
    )?;
    let contents = fs::read_to_string(&source)?;
    observe(
        w,
        observations,
        "expertEditedBytes",
        json!(contents.as_bytes()),
    );
    check(
        w,
        "the edit preserves the path and line endings on disk",
        contents == format!("{after}\r\n"),
    )?;
    check(
        w,
        "the reviewer still sees the machine path rewritten",
        reviewer_prompt.contains("<repo>/input") && !reviewer_prompt.contains(folder.as_str()),
    )?;
    let reviewer_source = attachment(reviewer_prompt, MATH);
    observe(
        w,
        observations,
        "expertReviewerAttachment",
        json!(reviewer_source),
    );
    let screened = after.replace(&folder, "<repo>/input");
    check(
        w,
        "the reviewer receives the ordinary source lines with the machine path rewritten",
        has_attachment(reviewer_prompt, MATH, &screened),
    )?;
    check(
        w,
        "the diff keeps the ordinary context lines",
        reviewer_prompt.contains(&format!(" {tasks}"))
            && reviewer_prompt.contains(&format!(" // {VAULT}")),
    )?;
    for body in [writer_prompt, reviewer_prompt] {
        check(
            w,
            "the brief keeps both ordinary lines",
            body.contains(&format!(
                "\n{VAULT}\nKeep the task-list example.\n</attachment>"
            )),
        )?;
    }

    answer_patch(&f, "write", vec![])?;
    let cut = start(
        w,
        &f,
        exe,
        json!({"checks":["node smoke.mjs --fail"],"verify":[]}),
        &[("ZODCHI_FLOW_CUT", "checks 1")],
    )?;
    check(
        w,
        "the second expert run cuts after the failing check",
        cut.code == 75,
    )?;
    append(&source, &format!("{shaped_value}\r\n"))?;
    let claim = f
        .claim()?
        .ok_or_else(|| io::Error::other("missing expert claim"))?;
    let stopped = resume(w, &f, exe, text(&claim["run"])?)?;
    let steps = checkpoint(
        w,
        observations,
        "stepsAfterExpertFixRefused",
        json!(f.steps()?),
    );
    equal(
        w,
        "the expert fix stops before sending a worktree file with a withheld line",
        json!([
            stopped.code,
            stopped.value["verdict"],
            stopped.value["stoppedAt"],
            steps
        ]),
        json!([
            2,
            "blocked",
            "privacy screening at fix 1.1",
            ["write", "review 1", "write"]
        ]),
    )?;
    let events =
        fs::read_to_string(Path::new(text(&stopped.value["journal"])?).join("events.jsonl"))?;
    check(
        w,
        "the worktree stop reports the location without the matched text",
        contains(&stopped.value["question"], "src/math.mjs:5 (credential)")
            && [&stopped.stdout, &stopped.stderr, &events]
                .iter()
                .all(|body| !body.contains(shaped_value)),
    )
}

fn expert_repair(
    w: &mut World,
    exe: &Path,
    observations: &mut Observations,
    shaped_value: &str,
) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    git(&f.repo, &["config", "core.autocrlf", "false"])?;
    let comment = "// Keep this task-list note.";
    let broken = format!("{comment}\r\n{}\r\n// {shaped_value}\r\n", STUB.trim_end());
    let repaired = format!("{comment}\r\n{}\r\n", FIXED.trim_end());
    let change = f.modify_from(MATH, &broken, &repaired)?;
    let blob = text(&change["baseBlob"])?.to_owned();
    answer_patch(&f, "write", vec![f.modify_from(MATH, STUB, &broken)?])?;
    answer_patch(&f, "fix 1.1", vec![change])?;
    approve(&f)?;
    let result = start(w, &f, exe, json!({"fixes":1}), &[])?;
    let steps = checkpoint(w, observations, "stepsAfterExpertRepair", json!(f.steps()?));
    equal(
        w,
        "the expert repairs a failed candidate with a withheld line before review",
        json!([result.code, result.value["approved"], steps]),
        json!([0, true, ["write", "fix 1.1", "review 1"]]),
    )?;
    let calls = turns(&f)?;
    let fix_prompt = prompt(&calls[1])?;
    let preview = attachment(fix_prompt, MATH);
    let expected = format!("{comment}\r\n{}\r\n[private text removed]", STUB.trim_end());
    let blob_visible = fix_prompt.contains(&format!("- {MATH}  blob {blob} (screened preview"));
    let prompts = calls.iter().map(prompt).collect::<io::Result<Vec<_>>>()?;
    let withheld = prompts.iter().all(|body| !body.contains(shaped_value));
    observe(
        w,
        observations,
        "expertRepairPreview",
        json!({"blob":blob,"blobVisible":blob_visible,"attachment":preview.map(|body| body.replace(shaped_value,"<fixture-value>")),"withheld":withheld}),
    );
    check(
        w,
        "the fixing writer gets the exact base blob and visible lines without the withheld value",
        blob_visible && has_attachment(fix_prompt, MATH, &expected) && withheld,
    )?;
    let bytes = fs::read(f.repo.join(MATH))?;
    observe(w, observations, "expertRepairedBytes", json!(bytes));
    check(
        w,
        "the fix writes the replacement with its CRLF line endings",
        bytes == repaired.as_bytes(),
    )
}

fn comparable_path(path: &Path) -> String {
    let resolved = real_path(path).unwrap_or_else(|_| path.to_owned());
    let path = resolved.to_string_lossy();
    let path = path.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

fn request(journal: &Path, id: &str, step: &str) -> io::Result<Value> {
    read_json(&journal.join(format!("requests/flow-{id}-{step}.json")))
}

fn flow_status(w: &mut World, f: &FlowWorld, exe: &Path, id: &str) -> io::Result<Call> {
    call(w, exe, &["flow", "status", id], &f.repo, &[])
}

fn continuation(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    append(
        &f.brief,
        &format!(
            "Workspace folders: {} and {}\n{VAULT}\nKeep the task-list example.\n",
            f.repo.display(),
            w.zhome.display()
        ),
    )?;
    let binary_path = "task-list.bin";
    let binary = [8_u8, 0, 255];
    let adjacent_file = f.repo.join(OTHER);
    let adjacent_contents = "local work outside this package\n";
    fs::write(&adjacent_file, adjacent_contents)?;
    let limits = json!({"model_context_window":272000,"model_auto_compact_token_limit":244800,"model_auto_compact_token_limit_scope":"total"});
    fs::create_dir_all(f.repo.join(".zodchi/roles"))?;
    let role = f.repo.join(".zodchi/roles/flow-work.json");
    put_json(&role, &json!({"extends":"flow-work","sandbox":"read-only"}))?;
    let no_tools = start(w, &f, exe, json!({"mode":"agent"}), &[])?;
    check(
        w,
        "an incompatible role fails the gate before a run can ask the writer",
        no_tools.code == 2
            && contains(&no_tools.value["refused"], "work role with workspace-write")
            && no_tools.value["runId"].is_null(),
    )?;
    put_json(&role, &json!({"extends":"flow-work","config":limits}))?;
    let bad_permission = start(
        w,
        &f,
        exe,
        json!({"mode":"agent","allowCheckChanges":true}),
        &[],
    )?;
    let ordered_hint = bad_permission.value["refused"]
        .as_str()
        .is_some_and(|refusal| {
            refusal.lines().any(|line| {
                line.split_once("exact paths")
                    .is_some_and(|(_, tail)| tail.contains("tests/math.mjs"))
            })
        });
    check(
        w,
        "the gate explains the protected path array",
        bad_permission.code == 2 && ordered_hint,
    )?;
    let summary = "The math change and binary output are in the private workspace.";
    let mut answer = report("more", json!({(MATH):FIXED,(binary_path):{"bytes":binary}}));
    answer["summary"] = json!(summary);
    f.answer("write", &answer)?;
    f.answer("write continue 1", &report("more", json!({})))?;
    f.answer(
        "write continue 2",
        &report(
            "more",
            json!({(MATH):format!("// Keep values in range.\n{FIXED}")}),
        ),
    )?;
    f.answer("write continue 3", &report("done", json!({(MATH):FIXED})))?;
    approve(&f)?;
    let bad_context = start(
        w,
        &f,
        exe,
        json!({"mode":"agent","reviewContext":["src/missing.mjs"]}),
        &[],
    )?;
    check(
        w,
        "an absent review context file is refused before a model turn",
        bad_context.code == 2
            && contains(
                &bad_context.value["refused"],
                "review context file src/missing.mjs",
            )
            && bad_context.value["runId"].is_null(),
    )?;
    let first = start(
        w,
        &f,
        exe,
        json!({"mode":"agent","continuations":12,"files":[MATH,binary_path],"reviewContext":[OTHER]}),
        CONTINUATION_CUT,
    )?;
    check(
        w,
        "the engine cut after submitting the continuation",
        first.code == 75,
    )?;
    let contents = fs::read_to_string(f.repo.join(MATH))?;
    observe(
        w,
        observations,
        "mathAtContinuationCut",
        json!(contents.as_bytes()),
    );
    check(
        w,
        "the live checkout has yet to be written",
        contents.replace("\r\n", "\n") == STUB,
    )?;
    let id = first_run(w)?;
    let result = resume(w, &f, exe, &id)?;
    let claim = f.claim()?;
    let commits = f.commits()?;
    let state = checkpoint(
        w,
        observations,
        "claimAndCommitCount",
        json!([claim.as_ref().map(|claim| &claim["status"]), commits.len()]),
    );
    equal(
        w,
        "the original run applies and reviews once",
        json!([result.code, result.value["approved"], state]),
        json!([0, true, ["done", 1]]),
    )?;
    equal(
        w,
        "the result discloses the workspace that the agent can read",
        result.value["screening"].clone(),
        json!({"brief":"screened","files":"screened","agentWorkspace":"not screened"}),
    )?;
    let observed = turns(&f)?;
    let steps = observed
        .iter()
        .map(|turn| &turn["step"])
        .collect::<Vec<_>>();
    let steps = checkpoint(w, observations, "continuationSteps", json!(steps));
    equal(
        w,
        "a declared limit beyond the default continues without another owner answer",
        steps,
        json!([
            "write",
            "write continue 1",
            "write continue 2",
            "write continue 3",
            "review 1"
        ]),
    )?;
    let write_prompt = prompt(&observed[0])?;
    check(
        w,
        "the writer receives the workspace contract rather than expert patch instructions",
        write_prompt.contains("Use local tools and the shell")
            && !write_prompt.contains("no tools and no shell"),
    )?;
    let journal = Path::new(text(&result.value["journal"])?);
    let write = request(journal, &id, "write")?;
    let continued = request(journal, &id, "write-continue-1")?;
    let review = request(journal, &id, "review-1")?;
    observe(
        w,
        observations,
        "requestRoleConfigs",
        json!([
            write["role"]["config"],
            continued["role"]["config"],
            review["role"]["config"]
        ]),
    );
    equal(
        w,
        "the writer receives the live project's role even though it is untracked",
        write["role"]["config"].clone(),
        limits.clone(),
    )?;
    equal(
        w,
        "the resumed writer keeps the project window",
        continued["role"]["config"].clone(),
        limits.clone(),
    )?;
    check(
        w,
        "the expert review uses its model window",
        review["role"].is_object() && review["role"].get("config").is_none(),
    )?;
    let review_prompt = prompt(&review)?;
    let zhome = w.zhome.to_string_lossy().into_owned();
    for body in [prompt(&write)?, review_prompt] {
        check(
            w,
            "machine path rewrites reach both prompts without refusing the brief",
            body.contains("Workspace folders: <repo> and <zodchi-home>")
                && !body.contains(zhome.as_str()),
        )?;
        check(
            w,
            "agent mode keeps the ordinary brief lines",
            body.contains(&format!("{VAULT}\nKeep the task-list example.")),
        )?;
    }
    observe(
        w,
        observations,
        "pinnedReviewContext",
        json!(attachment(review_prompt, OTHER)),
    );
    check(
        w,
        "the reviewer sees pinned read-only context without the adjacent local edits",
        review_prompt.contains("<attachment path=\"src/other.mjs\">")
            && review_prompt.contains("export const other = 1;")
            && !review_prompt.contains(adjacent_contents.trim_end()),
    )?;
    let overrides = observed
        .iter()
        .map(|turn| -> io::Result<_> {
            let config = turn["config"].as_object().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "missing turn configuration")
            })?;
            Ok(config
                .iter()
                .filter(|(key, _)| limits.get(key.as_str()).is_some())
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<serde_json::Map<String, Value>>())
        })
        .collect::<io::Result<Vec<_>>>()?;
    let overrides = checkpoint(
        w,
        observations,
        "receivedContextOverrides",
        json!(overrides),
    );
    equal(
        w,
        "Codex receives context overrides only for the worker turns",
        overrides,
        json!([limits, limits, limits, limits, {}]),
    )?;
    let ephemeral = observed
        .iter()
        .map(|turn| json!([turn["ephemeral"], turn["resumed"]]))
        .collect::<Vec<_>>();
    let ephemeral = checkpoint(w, observations, "codexThreadModes", json!(ephemeral));
    equal(
        w,
        "writer continuations resume the kept thread and review starts an ephemeral thread",
        ephemeral,
        json!([
            [false, null],
            [null, "thread-1"],
            [null, "thread-1"],
            [null, "thread-1"],
            [true, null]
        ]),
    )?;
    let events = FlowWorld::journal(&journal.join("events.jsonl"))?;
    let intents = events
        .iter()
        .filter(|event| event["kind"] == "intent" && event["role"] == "flow-work")
        .collect::<Vec<_>>();
    let receipts = events
        .iter()
        .filter(|event| event["kind"] == "writer turn receipt")
        .collect::<Vec<_>>();
    check(
        w,
        "each writer turn has its own matching receipt across the cut",
        intents.len() == 4
            && receipts.len() == 4
            && intents.iter().zip(&receipts).all(|(intent, receipt)| {
                intent["key"].is_string() && intent["key"] == receipt["jobKey"]
            })
            && intents
                .windows(2)
                .all(|pair| pair[0]["key"] != pair[1]["key"]),
    )?;
    check(
        w,
        "the continuation sees the recorded writer summary",
        prompt(&observed[1])?.contains(summary),
    )?;
    let first_cwd = text(&observed[0]["cwd"])?;
    let resumed_cwd = text(&observed[1]["cwd"])?;
    observe(
        w,
        observations,
        "writerWorkingDirectories",
        json!([first_cwd, resumed_cwd]),
    );
    let writer_path = comparable_path(Path::new(first_cwd));
    check(
        w,
        "the writer turns use the same isolated copy",
        writer_path == comparable_path(Path::new(resumed_cwd))
            && writer_path != comparable_path(&f.repo),
    )?;
    let bytes = fs::read(f.repo.join(binary_path))?;
    observe(w, observations, "publishedBinary", json!(bytes));
    check(
        w,
        "the engine copies binary output without a text round trip",
        bytes == binary,
    )?;
    let contents = fs::read_to_string(adjacent_file)?;
    observe(w, observations, "adjacentLocalWork", json!(contents));
    check(
        w,
        "the other work in the checkout is preserved",
        contents == adjacent_contents,
    )?;
    let diff = git(&f.repo, &["diff", "--name-only", &f.base, "HEAD"])?;
    let files = checkpoint(
        w,
        observations,
        "publishedPaths",
        json!(diff.split('\n').collect::<Vec<_>>()),
    );
    equal(
        w,
        "only the scope is committed",
        files,
        json!([MATH, binary_path]),
    )?;
    check(
        w,
        "unused credits create no result fields",
        result.value.get("credits").is_none()
            && rows(&result.value["rounds"])?
                .first()
                .is_some_and(|round| round.get("credits").is_none()),
    )?;
    let status = flow_status(w, &f, exe, &id)?;
    check(w, "the completed run can be inspected", status.code == 0)?;
    check(
        w,
        "unused credits create no status field",
        status.value.is_object() && status.value.get("credits").is_none(),
    )
}

fn progress_rows(events: &[Value]) -> Value {
    json!(events
        .iter()
        .filter(|event| event["kind"] == "writer progress")
        .map(|event| json!([event["step"], event["attempt"], event["noProgress"]]))
        .collect::<Vec<_>>())
}

fn progress_reply(
    w: &mut World,
    f: &FlowWorld,
    exe: &Path,
    id: &str,
    input: &Path,
    choice: &str,
) -> io::Result<Call> {
    fs::write(input, choice)?;
    let reply = call(
        w,
        exe,
        &["flow", "reply", id, "--file", &input.to_string_lossy()],
        &f.repo,
        &[],
    )?;
    check(w, &format!("the owner can reply {choice}"), reply.code == 0)?;
    resume(w, f, exe, id)
}

fn writer_progress(w: &mut World, exe: &Path, observations: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let candidate = |model| json!({"provider":"codex","model":model,"effort":"medium"});
    let writers = ["fake-writer", "fake-reviewer", "second-writer"].map(candidate);
    let models = json!({"writer":{"candidates":writers},"reviewer":{"candidates":[candidate("fake-reviewer")]}});
    let other = "export const other = 2;\n";
    for step in ["write", "write continue 1", "write continue 2"] {
        f.answer(step, &report("more", json!({})))?;
    }
    let cut = start(
        w,
        &f,
        exe,
        json!({"mode":"agent","continuations":8,"models":models,"files":[MATH,OTHER]}),
        CONTINUATION_CUT,
    )?;
    check(
        w,
        "cut after submitting the second unchanged turn",
        cut.code == 75,
    )?;
    let id = first_run(w)?;
    let journal = w.zhome.join("flows").join(&id);
    let events_file = journal.join("events.jsonl");
    let cut_events = FlowWorld::journal(&events_file)?;
    let intent = found(&cut_events, |event| {
        event["kind"] == "intent" && event["step"] == "write continue 1"
    })?;
    let key = text(&intent["key"])?;
    let prepared = found(&cut_events, |event| event["kind"] == "writer prepared")?;
    let workspace = Path::new(text(&prepared["snapshot"]["workspace"])?);
    if !real_path(workspace)?.starts_with(&w.root) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "writer workspace is outside the fixture root",
        ));
    }
    observe(
        w,
        observations,
        "cutWriterJob",
        json!({"key":key,"workspace":workspace}),
    );
    // Keep the exact exported bytes in case Git used CRLF in the writer copy.
    let original_math = fs::read_to_string(workspace.join(MATH))?;
    let ended = call(
        w,
        exe,
        &["wait", "--key", key, "--wait-sec", "60"],
        workspace,
        &[],
    )?;
    equal(
        w,
        "the cut job has a finished state",
        json!([ended.code, ended.value["job"]["status"]]),
        json!([0, "succeeded"]),
    )?;
    let balance_before = "11.5";
    let balance_after = "8";
    let balances = json!({"balanceBefore":balance_before,"balanceAfter":balance_after});
    let mut job = ended.value["job"].clone();
    let mut job_credits = job["credits"].as_object().cloned().unwrap_or_default();
    job_credits.insert("limitUsedUp".into(), json!(true));
    job_credits.insert("balanceBefore".into(), json!(balance_before));
    job_credits.insert("balanceAfter".into(), json!(balance_after));
    job["credits"] = Value::Object(job_credits);
    let final_job = workspace
        .join(".agent-tmp/gateway")
        .join(key)
        .join("final.json");
    put_json(&final_job, &job)?;
    let credits = json!({"spent":3.5,"steps":[{"step":"write continue 1","round":0,"attempt":1,
        "balanceBefore":balances["balanceBefore"],"balanceAfter":balances["balanceAfter"]}]});

    let stopped = resume(w, &f, exe, &id)?;
    let state = checkpoint(
        w,
        observations,
        "stalledStepsAndClaim",
        json!([
            f.steps()?,
            f.claim()?.as_ref().map(|claim| &claim["status"])
        ]),
    );
    equal(
        w,
        "two unchanged turns stop before another call",
        json!([stopped.code, stopped.value["status"], state]),
        json!([
            2,
            "waiting",
            [["write", "write continue 1", "write continue 2"], "open"]
        ]),
    )?;
    equal(
        w,
        "the owner can continue, close or change writer",
        stopped.value["options"].clone(),
        json!(["continue", "close", "rerun"]),
    )?;
    check(
        w,
        "the question explains the stop and how the next writer is chosen",
        contains(&stopped.value["question"], "two consecutive turns")
            && contains(&stopped.value["question"], "role table"),
    )?;
    let first_two = json!([
        ["write", 1, 0],
        ["write continue 1", 1, 1],
        ["write continue 2", 1, 2]
    ]);
    let stopped_events = FlowWorld::journal(&events_file)?;
    let progress = checkpoint(
        w,
        observations,
        "progressAtFirstStop",
        progress_rows(&stopped_events),
    );
    equal(
        w,
        "the journal records both unchanged turns across the cut",
        progress,
        first_two.clone(),
    )?;
    let done = found(&stopped_events, |event| {
        event["kind"] == "done" && event["step"] == "write continue 1"
    })?;
    let done_credits = checkpoint(
        w,
        observations,
        "completedCutJobBalances",
        done["credits"].clone(),
    );
    equal(
        w,
        "the done receipt copies balances from the completed job",
        done_credits,
        balances,
    )?;
    equal(
        w,
        "the paused run reports observed credit spend",
        stopped.value["credits"].clone(),
        credits.clone(),
    )?;
    let inspected = flow_status(w, &f, exe, &id)?;
    equal(
        w,
        "status shows the owner question",
        inspected.value["question"].clone(),
        stopped.value["question"].clone(),
    )?;
    check(
        w,
        "the no-progress stop exposes its reason and answer form",
        inspected.value["reason"] == "writer no progress"
            && inspected.value["answerForm"]["kind"] == "choices"
            && inspected.value["answerForm"]["options"] == json!(["continue", "rerun"])
            && inspected.value["answerForm"]["closeCommand"]
                == json!(["zodchi", "flow", "close", id, "--reason", "<text>"])
            && inspected.value["answerForm"]["command"]
                == format!("zodchi flow reply {id} --file <answer.txt>"),
    )?;
    equal(
        w,
        "flow status shows the credit report while awaiting an owner reply",
        inspected.value["credits"].clone(),
        credits.clone(),
    )?;
    let parked = resume(w, &f, exe, &id)?;
    let parked_events = FlowWorld::journal(&events_file)?;
    let state = checkpoint(
        w,
        observations,
        "parkedWriterState",
        json!([f.steps()?, progress_rows(&parked_events)]),
    );
    equal(
        w,
        "resuming without a reply neither calls a writer nor counts old turns again",
        json!([parked.value["status"], state]),
        json!([
            "waiting",
            [["write", "write continue 1", "write continue 2"], first_two]
        ]),
    )?;

    let input = w.dir.join("progress-reply.txt");
    f.answer(
        "write continue 3",
        &report("more", json!({(MATH):FIXED,(OTHER):other})),
    )?;
    f.answer(
        "write continue 4",
        &report("more", json!({(MATH):original_math})),
    )?;
    f.answer("write continue 5", &report("more", json!({(OTHER):other})))?;
    f.answer("write continue 6", &report("more", json!({})))?;
    let continued = progress_reply(w, &f, exe, &id, &input, "continue")?;
    let continued_events = FlowWorld::journal(&events_file)?;
    let progress = checkpoint(
        w,
        observations,
        "progressAfterOwnerContinue",
        progress_rows(&continued_events),
    );
    let mut expected = rows(&first_two)?.to_vec();
    expected.extend([
        json!(["write continue 2", 2, 1]),
        json!(["write continue 3", 1, 0]),
        json!(["write continue 4", 1, 0]),
        json!(["write continue 5", 1, 1]),
        json!(["write continue 6", 1, 2]),
    ]);
    equal(w, "continue resets the count, fresh content resets it again, and a partial revert counts as progress and two identical snapshots stop",
        json!([continued.code,continued.value["status"],progress]), json!([2,"waiting",expected]))?;
    let count = f.commits()?.len();
    observe(w, observations, "commitCountWhileStalled", json!(count));
    check(
        w,
        "the stalls leave the candidate in the private workspace",
        count == 0,
    )?;

    let mut question = report("question", json!({}));
    question["questions"] = json!([{
        "id":"limits", "text":"Which limits should the replacement use?", "options":[]
    }]);
    f.answer("write continue 6", &question)?;
    approve(&f)?;
    let waiting = progress_reply(w, &f, exe, &id, &input, "rerun")?;
    check(
        w,
        "the replacement writer's continuation question waits for the owner",
        waiting.code == 2
            && waiting.value["status"] == "waiting"
            && waiting.value["stoppedAt"] == "write"
            && waiting.value["question"] == "Which limits should the replacement use?",
    )?;
    let question_status = flow_status(w, &f, exe, &id)?;
    check(
        w,
        "the continuation question offers the owner's text answer form",
        question_status.code == 0
            && question_status.value["question"] == waiting.value["question"]
            && question_status.value["answerForm"]["kind"] == "text"
            && question_status.value["answerForm"]["command"]
                == format!("zodchi flow reply {id} --file <answer.txt>"),
    )?;
    f.answer("write continue 6", &report("done", json!({(MATH):FIXED})))?;
    let completed = progress_reply(w, &f, exe, &id, &input, "Use the limits from the brief.")?;
    let count = checkpoint(
        w,
        observations,
        "commitCountAfterReplacement",
        json!(f.commits()?.len()),
    );
    equal(
        w,
        "a replacement writer finishes the same package",
        json!([completed.code, completed.value["approved"], count]),
        json!([0, true, 1]),
    )?;
    let events = FlowWorld::journal(&events_file)?;
    let models = events
        .iter()
        .filter(|event| event["kind"] == "intent" && event["step"] == "write continue 6")
        .map(|event| &event["model"])
        .collect::<Vec<_>>();
    let models = checkpoint(w, observations, "replacementWriterModels", json!(models));
    equal(
        w,
        "the rerun uses a different role-table writer and keeps the reviewer independent",
        models,
        json!(["fake-writer", "second-writer", "second-writer"]),
    )?;
    let question_turns = turns(&f)?;
    let replacement_turns = question_turns
        .iter()
        .filter(|turn| turn["step"] == "write continue 6")
        .collect::<Vec<_>>();
    check(
        w,
        "the answer resumes the replacement writer's conversation once",
        replacement_turns.len() == 3
            && replacement_turns[1]["resumed"].is_string()
            && replacement_turns[1]["resumed"] == replacement_turns[2]["resumed"]
            && prompt(replacement_turns[2])?
                .matches("Use the limits from the brief.")
                .count()
                == 1,
    )?;
    let run = read_json(&journal.join("run.json"))?;
    let prior = checkpoint(w, observations, "priorWriters", run["priorWriters"].clone());
    equal(
        w,
        "a successor package can keep its reviewer independent of the replacement writer",
        prior,
        json!(["codex/second-writer"]),
    )?;
    let contents = fs::read_to_string(f.repo.join(OTHER))?;
    observe(
        w,
        observations,
        "otherAfterWriterReplacement",
        json!(contents),
    );
    check(
        w,
        "changing writers preserves the private edits",
        contents == other,
    )?;
    let receipts = events
        .iter()
        .filter(|event| event["kind"] == "done" && event.get("credits").is_some())
        .map(|event| json!([event["step"], event["attempt"]]))
        .collect::<Vec<_>>();
    let receipts = checkpoint(w, observations, "creditedSteps", json!(receipts));
    equal(
        w,
        "only the job that used credits has a credit receipt",
        receipts,
        json!([["write continue 1", 1]]),
    )?;
    let result = read_json(&journal.join("result.json"))?;
    let saved = checkpoint(
        w,
        observations,
        "savedRunAndRoundCredits",
        json!([result["credits"], result["rounds"][0]["credits"]]),
    );
    equal(
        w,
        "the result and its first round carry the credited step once",
        saved,
        json!([credits, credits]),
    )?;
    let workspace_exists = workspace.try_exists()?;
    observe(
        w,
        observations,
        "writerWorkspaceExistsAfterCompletion",
        json!(workspace_exists),
    );
    check(
        w,
        "the private workspace and gateway job are removed after completion",
        !workspace_exists,
    )?;
    let finished = flow_status(w, &f, exe, &id)?;
    equal(
        w,
        "flow status retains the finished credit report after cleanup",
        finished.value["result"]["credits"].clone(),
        credits.clone(),
    )?;
    equal(
        w,
        "flow status shows the credit report at the top level after cleanup",
        finished.value["credits"].clone(),
        credits,
    )
}
