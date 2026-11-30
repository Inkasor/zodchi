use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

const LINT: &str = "node --check src/math.mjs";
const TARGET: &str = "node test/math.test.mjs";
const SMOKE: &str = "node smoke.mjs";
const FAIL: &str = "node smoke.mjs --fail";
const POLICY: &str = ".zodchi/verify.json";
const FALLBACK: &str = "node --check misc/added.mjs";
const OPTIONS: [&str; 3] = ["accept", "attach context or verification", "review again"];
const PATCH_SUMMARY: &str = "clamp keeps x in range";

// Record observed values at the assertion site, before a later command can change them.
fn expect(
    w: &mut World,
    obs: &mut Observations,
    name: &str,
    actual: Value,
    expected: Value,
) -> io::Result<()> {
    let equal = actual == expected;
    observe(w, obs, name, actual);
    w.assertion(name.into(), equal)
}

fn text(value: &Value) -> io::Result<&str> {
    value
        .as_str()
        .ok_or_else(|| io::Error::other(format!("expected a string, got {value}")))
}

fn rows(value: &Value) -> io::Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| io::Error::other(format!("expected an array, got {value}")))
}

fn values(value: &Value, map: impl FnMut(&Value) -> Value) -> io::Result<Vec<Value>> {
    Ok(rows(value)?.iter().map(map).collect())
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn write_json(path: &Path, value: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec(value)?)
}

fn read_events(path: &Path) -> io::Result<Vec<Value>> {
    fs::read_to_string(path)?
        .trim()
        .split('\n')
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn write_events(path: &Path, events: &[Value]) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    for event in events {
        serde_json::to_writer(&mut file, event)?;
        file.write_all(b"\n")?;
    }
    Ok(())
}

fn matches(event: &Value, kind: &str, step: &str) -> bool {
    event["kind"] == kind && event["step"] == step
}

fn event<'a>(events: &'a [Value], kind: &str, step: &str) -> io::Result<&'a Value> {
    events
        .iter()
        .find(|row| matches(row, kind, step))
        .ok_or_else(|| io::Error::other(format!("missing {kind} at {step}")))
}

fn last(events: &[Value]) -> io::Result<&Value> {
    events
        .last()
        .ok_or_else(|| io::Error::other("empty event journal"))
}

fn gap_states(gaps: &Value) -> io::Result<Vec<Value>> {
    values(gaps, |g| json!([g["id"], g["state"]]))
}

fn command_receipts(evidence: &Value) -> io::Result<Vec<Value>> {
    values(evidence, |e| json!([e["command"], e["exitCode"]]))
}

fn claim_status(f: &FlowWorld) -> io::Result<Value> {
    Ok(f.claim()?.unwrap_or(Value::Null)["status"].clone())
}

fn configure(f: &FlowWorld, config: &Value) -> io::Result<PathBuf> {
    let file = f.repo.join(POLICY);
    fs::create_dir_all(f.repo.join(".zodchi"))?;
    write_json(&file, config)?;
    git(&f.repo, &["add", "--", POLICY])?;
    fixture_commit(&f.repo, &["-qm", "Declare project verification"])?;
    Ok(file)
}

struct Reply {
    code: i32,
    json: Value,
    stderr: String,
}

impl Reply {
    fn run_id(&self) -> io::Result<&str> {
        text(&self.json["runId"])
    }

    fn journal(&self) -> io::Result<&Path> {
        Ok(Path::new(text(&self.json["journal"])?))
    }

    fn events_file(&self) -> io::Result<PathBuf> {
        Ok(self.journal()?.join("events.jsonl"))
    }
}

fn cli(
    w: &mut World,
    exe: &Path,
    f: &FlowWorld,
    args: &[&str],
    cut: Option<&str>,
) -> io::Result<Reply> {
    let argv = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    let cut_env = cut.map(|point| [("ZODCHI_FLOW_CUT", point)]);
    let env: &[(&str, &str)] = cut_env.as_ref().map_or(&[], |env| &env[..]);
    let (code, stdout, stderr) = w.command_with_env(exe, &argv, &f.repo, env)?;
    Ok(Reply {
        code,
        json: serde_json::from_str(&stdout).unwrap_or(Value::Null),
        stderr,
    })
}

fn start(
    w: &mut World,
    exe: &Path,
    f: &FlowWorld,
    ordinal: u32,
    args: Value,
    cut: Option<&str>,
) -> io::Result<Reply> {
    let file = w
        .dir
        .join(format!("args-00000000-0000-4000-8000-{ordinal:012}.json"));
    f.args(&file, &args)?;
    cli(
        w,
        exe,
        f,
        &["flow", "code-package", "--args", &file.to_string_lossy()],
        cut,
    )
}

fn resume(
    w: &mut World,
    exe: &Path,
    f: &FlowWorld,
    id: &str,
    rerun: Option<&str>,
    cut: Option<&str>,
) -> io::Result<Reply> {
    let mut args = vec!["flow", "code-package", "--resume", id];
    if let Some(step) = rerun {
        args.extend(["--rerun", step]);
    }
    cli(w, exe, f, &args, cut)
}

fn reply(
    w: &mut World,
    exe: &Path,
    f: &FlowWorld,
    id: &str,
    decision: &str,
    cut: Option<&str>,
) -> io::Result<Reply> {
    let file = w.dir.join("gap-reply.txt");
    fs::write(&file, decision)?;
    cli(
        w,
        exe,
        f,
        &["flow", "reply", id, "--file", &file.to_string_lossy()],
        cut,
    )
}

fn run_dirs(w: &World) -> io::Result<Vec<PathBuf>> {
    let mut dirs = fs::read_dir(w.zhome.join("flows"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    dirs.sort();
    Ok(dirs)
}

fn run_name(dir: &Path) -> io::Result<&str> {
    dir.file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::other("missing run directory name"))
}

fn math_patch(f: &FlowWorld, from: &str, to: &str) -> io::Result<Value> {
    Ok(FlowWorld::patch(
        vec![f.modify_from("src/math.mjs", from, to)?],
        PATCH_SUMMARY,
    ))
}

fn write_fix(f: &FlowWorld) -> io::Result<()> {
    f.answer("write", &math_patch(f, STUB, FIXED)?)
}

fn gap(what: &str, why: &str, writer_closeable: bool) -> Value {
    json!({"what": what, "why": why, "writerCloseable": writer_closeable})
}

fn blocked(gaps: Vec<Value>, findings: Vec<Value>) -> Value {
    let mut review = FlowWorld::review("blocked", findings);
    review["gaps"] = json!(gaps);
    review
}

fn gap_world(w: &mut World, name: &str) -> io::Result<FlowWorld> {
    *w = w.next_fixture(name)?;
    let f = FlowWorld::create(w)?;
    write_fix(&f)?;
    Ok(f)
}

fn legacy(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let f = FlowWorld::create(w)?;
    let file = configure(
        &f,
        &json!({"checks": [LINT], "verify": [TARGET], "full": {"run": "local", "commands": [SMOKE]}}),
    )?;
    let base = git(&f.repo, &["rev-parse", "HEAD"])?;
    let closed = format!("// The result stays inside the range.\n{FIXED}");
    write_fix(&f)?;
    f.answer(
        "review 1",
        &FlowWorld::review("changes_requested", vec![FlowWorld::finding("F1")]),
    )?;
    f.answer("close 1", &math_patch(&f, FIXED, &closed)?)?;
    f.answer("review 2", &FlowWorld::review("approved", vec![]))?;
    let cut = start(
        w,
        exe,
        &f,
        1,
        json!({"checks": [], "verify": []}),
        Some("apply write"),
    )?;
    expect(
        w,
        obs,
        "the package has pinned the verification plan",
        json!(cut.code),
        json!(75),
    )?;
    write_json(&file, &json!({"verify": [FAIL]}))?;
    let dirs = run_dirs(w)?;
    let run = dirs
        .first()
        .ok_or_else(|| io::Error::other("missing pinned run"))?;
    let result = resume(w, exe, &f, run_name(run)?, None, None)?;
    let data = &result.json;
    expect(
        w,
        obs,
        "uses the plan from the recorded base",
        json!([result.code, data["verdict"], data["verifiedBy"]]),
        json!([0, "approved", "project.verify"]),
    )?;
    expect(
        w,
        obs,
        "the second round is approved",
        json!(values(&data["rounds"], |round| round["verdict"].clone())?),
        json!(["changes_requested", "approved"]),
    )?;
    let finding = text(&data["rounds"][0]["review"]["findings"][0])?;
    observe(w, obs, "firstReviewFinding", json!(finding));
    w.assertion(
        "the finding is read with its severity".into(),
        finding.contains("F1 important src/math.mjs:1"),
    )?;
    let subjects = git(&f.repo, &["log", "--format=%s", &format!("{base}..HEAD")])?;
    expect(
        w,
        obs,
        "one commit per round",
        json!(subjects.lines().collect::<Vec<_>>()),
        json!(["clamp: round 2", "clamp: round 1"]),
    )?;
    expect(
        w,
        obs,
        "the close round's patch is in place",
        json!(fs::read_to_string(f.repo.join("src/math.mjs"))?),
        json!(closed),
    )?;
    let turns = read_events(&f.codex.join("fake-turns.jsonl"))?;
    let prompt = |step: &str| {
        text(
            &turns
                .iter()
                .find(|turn| turn["step"] == step)
                .ok_or_else(|| io::Error::other(format!("missing fake turn {step}")))?["prompt"],
        )
    };
    let close = prompt("close 1")?;
    let attachment = r#"<attachment path="review-1.json">"#;
    expect(
        w,
        obs,
        "the writer got the finding and the review",
        json!([close.contains("F1 important"), close.contains(attachment)]),
        json!([true, true]),
    )?;
    expect(
        w,
        obs,
        "the second review sees the first",
        json!(prompt("review 2")?.contains(attachment)),
        json!(true),
    )?;
    for round in rows(&data["rounds"])? {
        expect(
            w,
            obs,
            "each round runs only the two targeted lists",
            json!(values(&round["checks"]["evidence"], |cmd| cmd["source"].clone())?),
            json!(["project.checks", "project.verify"]),
        )?;
    }
    expect(
        w,
        obs,
        "the accepted tree receives one full check receipt",
        json!(values(&data["fullVerification"]["evidence"], |cmd| json!(
            [cmd["source"], cmd["exitCode"]]
        ))?),
        json!([["project.full", 0]]),
    )?;
    expect(
        w,
        obs,
        "full checks use the exact commit tree",
        json!(text(&data["fullVerification"]["tree"])?),
        json!(text(&data["rounds"][1]["commit"]["tree"])?),
    )?;
    expect(
        w,
        obs,
        "the cut and verification add no model calls",
        json!(f.steps()?),
        json!(["write", "review 1", "close 1", "review 2"]),
    )?;
    let events = read_events(&result.events_file()?)?;
    expect(
        w,
        obs,
        "ordinary approval adds no gap events",
        json!(events
            .iter()
            .any(|row| row["kind"] == "gaps" || row["kind"] == "waiting")),
        json!(false),
    )
}

fn mixed_gaps(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let f = gap_world(w, "flow-project-verify-mixed-gaps")?;
    let writer = gap(
        "Evidence for the lower bound",
        "Show a lower-bound check.",
        true,
    );
    let owner = gap(
        "Expected production limits",
        "Only the owner knows the production limits.",
        false,
    );
    f.answer(
        "review 1",
        &blocked(vec![writer.clone(), owner.clone()], vec![]),
    )?;
    f.answer(
        "close 1",
        &math_patch(&f, FIXED, &format!("// Keep limits inclusive.\n{FIXED}"))?,
    )?;
    let mut repeated = writer;
    repeated["what"] = json!("  EVIDENCE FOR  the lower bound  ");
    f.answer("review 2", &blocked(vec![repeated, owner.clone()], vec![]))?;
    f.answer(
        "close 2",
        &FlowWorld::patch(
            vec![],
            "The lower-bound assertion in test/math.test.mjs passed.",
        ),
    )?;
    f.answer("review 3", &blocked(vec![owner], vec![]))?;

    let wait = start(
        w,
        exe,
        &f,
        1,
        json!({"rounds": 4, "budget": {"calls": 6}}),
        None,
    )?;
    let steps = [
        "write", "review 1", "close 1", "review 2", "close 2", "review 3",
    ];
    expect(
        w,
        obs,
        "unsettled evidence waits with the claim open",
        json!([wait.code, wait.json["status"], claim_status(&f)?]),
        json!([2, "waiting", "open"]),
    )?;
    expect(
        w,
        obs,
        "both writer rounds precede the owner question",
        json!(values(&wait.json["rounds"], |r| r["verdict"].clone())?),
        json!(["changes_requested", "changes_requested", "blocked"]),
    )?;
    expect(
        w,
        obs,
        "the writer is asked again while another round remains",
        json!(f.steps()?),
        json!(steps),
    )?;
    let events = read_events(&wait.events_file()?)?;
    for round in [1, 2] {
        let review = format!("review {round}");
        let done = events
            .iter()
            .position(|row| matches(row, "done", &review))
            .ok_or_else(|| io::Error::other(format!("missing done at {review}")))?;
        let following = events
            .iter()
            .skip(done + 1)
            .take(3)
            .map(|row| json!([row["kind"], row["step"]]))
            .collect::<Vec<_>>();
        expect(
            w,
            obs,
            "the next action is a writer round",
            json!(following),
            json!([
                ["findings ledger", review],
                ["gaps", review],
                ["intent", format!("close {round}")]
            ]),
        )?;
        expect(
            w,
            obs,
            "the unresolved 'what' keeps its ID despite capitalization and whitespace changes",
            json!(gap_states(&events[done + 2]["gaps"])?),
            json!([["g1-1", "finding"], ["g1-2", "open"]]),
        )?;
    }
    for turn in read_events(&f.codex.join("fake-turns.jsonl"))? {
        if text(&turn["step"])?.starts_with("close ") {
            let prompt = text(&turn["prompt"])?;
            expect(
                w,
                obs,
                "only the evidence the writer can supply becomes a finding",
                json!([
                    prompt.contains("g1-1 important evidence gap"),
                    prompt.contains("g1-2 important evidence gap")
                ]),
                json!([true, false]),
            )?;
        }
    }
    let review3 = event(&events, "gaps", "review 3")?;
    expect(
        w,
        obs,
        "omitting the writer gap supersedes it",
        json!(gap_states(&review3["gaps"])?),
        json!([["g1-2", "open"], ["g1-1", "superseded"]]),
    )?;
    let mut questions = Vec::new();
    for row in events.iter().filter(|row| row["kind"] == "waiting") {
        questions.push(json!([
            row["step"],
            values(&row["gaps"], |g| g["id"].clone())?,
            row["options"]
        ]));
    }
    expect(
        w,
        obs,
        "only the remaining owner gap reaches the owner, even with a writer round available",
        json!(questions),
        json!([["review gaps 3", ["g1-2"], OPTIONS]]),
    )?;
    let id = wait.run_id()?;
    let status = cli(w, exe, &f, &["flow", "status", id], None)?;
    expect(
        w,
        obs,
        "status carries the owner question and reply options",
        json!([status.code, status.json["question"]]),
        json!([0, text(&wait.json["question"])?]),
    )?;

    let request = text(&event(&events, "intent", "review 1")?["request"])?;
    let config = read_json(&wait.journal()?.join(request))?;
    let schema = &config["role"]["outputSchema"];
    for shape in [
        schema,
        &schema["properties"]["findings"]["items"],
        &schema["properties"]["gaps"]["items"],
    ] {
        let mut required = rows(&shape["required"])?
            .iter()
            .map(text)
            .collect::<io::Result<Vec<_>>>()?;
        required.sort_unstable();
        let mut properties = shape["properties"]
            .as_object()
            .ok_or_else(|| io::Error::other("missing schema properties"))?
            .keys()
            .collect::<Vec<_>>();
        properties.sort_unstable();
        expect(
            w,
            obs,
            "every property is required on each strict object schema",
            json!([shape["additionalProperties"], required]),
            json!([false, properties]),
        )?;
    }
    expect(
        w,
        obs,
        "the reviewer gets a boolean closeability field",
        schema["properties"]["gaps"]["items"]["properties"]["writerCloseable"]["type"].clone(),
        json!("boolean"),
    )?;

    let accepted = reply(w, exe, &f, id, "g1-2: accept\n", None)?;
    expect(
        w,
        obs,
        "the owner can accept a gap",
        json!(accepted.code),
        json!(0),
    )?;
    let done = resume(w, exe, &f, id, None, None)?;
    expect(
        w,
        obs,
        "acceptance unblocks the candidate and keeps the reviewer's verdict",
        json!([
            done.code,
            done.json["verdict"],
            done.json["rounds"][2]["review"]["verdict"],
            claim_status(&f)?
        ]),
        json!([0, "approved", "blocked", "done"]),
    )?;
    let events = read_events(&done.events_file()?)?;
    let applied = event(&events, "gaps", "review gaps 3")?;
    expect(
        w,
        obs,
        "the acceptance is journaled",
        json!(gap_states(&applied["gaps"])?),
        json!([["g1-2", "accepted"]]),
    )?;
    let budget = &done.json["budget"];
    expect(
        w,
        obs,
        "accepting a gap spends no model call",
        json!([budget["writerCalls"], budget["reviewerCalls"], f.steps()?]),
        json!([3, 3, steps]),
    )
}

fn attached_evidence(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let f = gap_world(w, "flow-project-verify-gap-context")?;
    write_json(&w.zhome.join("flow.json"), &json!({"credits": true}))?;
    let first = gap("Owner sign-off", "The reviewer has no sign-off.", false);
    let second = gap(
        "Boundary fixture coverage",
        "The reviewer needs another check receipt.",
        true,
    );
    f.answer(
        "review 1",
        &blocked(vec![first.clone(), second.clone()], vec![]),
    )?;
    let mut repeated = first;
    repeated["what"] = json!("OWNER SIGN-OFF");
    f.answer("review 2", &blocked(vec![second, repeated], vec![]))?;
    let wait = start(
        w,
        exe,
        &f,
        1,
        json!({"rounds": 1, "budget": {"calls": 2}}),
        None,
    )?;
    let id = wait.run_id()?;
    expect(
        w,
        obs,
        "with no writer rounds left both gaps need a reply",
        json!([wait.code, gap_states(&wait.json["openGaps"])?, f.steps()?]),
        json!([
            2,
            [["g1-1", "open"], ["g1-2", "open"]],
            ["write", "review 1"]
        ]),
    )?;
    let file = real_path(&wait.events_file()?)?;
    if !file.starts_with(&w.dir) {
        return Err(io::Error::other("gap reply journal is outside its fixture"));
    }
    OpenOptions::new()
        .append(true)
        .open(&file)?
        .write_all(br#"{"kind":"rerun""#)?;
    let before = fs::read(&file)?;
    for (decision, problem) in [
        (
            "g1-1: accept\ng1-2: review again\ng1-9: accept",
            "Unknown review gap g1-9",
        ),
        (
            "g1-1: accept\ng1-2: accept\ng1-1: review again",
            "Repeated review gap g1-1",
        ),
        ("g1-1: accept", "Missing decision for review gap g1-2"),
    ] {
        let refused = reply(w, exe, &f, id, decision, None)?;
        expect(
            w,
            obs,
            "the invalid reply is refused",
            json!([refused.code, refused.stderr.contains(problem)]),
            json!([1, true]),
        )?;
        expect(
            w,
            obs,
            "a refused reply leaves the journal unchanged",
            json!(fs::read(&file)? == before),
            json!(true),
        )?;
    }

    let material =
        "  Verification: the boundary fixture passed.\nReceipt 42 confirms inclusive limits.";
    let decision = format!("g1-1: accept\nThe sign-off needs no further review.\ng1-2: attach context or verification\n{material}\n");
    let recorded = reply(w, exe, &f, id, &decision, None)?;
    expect(
        w,
        obs,
        "one reply addresses both gaps",
        json!([recorded.code, recorded.json["status"]]),
        json!([0, "ready"]),
    )?;
    let budget = resume(w, exe, &f, id, None, None)?;
    expect(
        w,
        obs,
        "a gap review waits at the normal budget limit",
        json!([
            budget.code,
            budget.json["stoppedAt"],
            budget.json["budget"]["reviewerCalls"],
            f.steps()?
        ]),
        json!([2, "budget at review 2", 1, ["write", "review 1"]]),
    )?;
    let events = read_events(&file)?;
    let applied = event(&events, "gaps", "review gaps 1")?;
    expect(
        w,
        obs,
        "the accept and attach choices are applied to their own gaps",
        json!(gap_states(&applied["gaps"])?),
        json!([["g1-1", "accepted"], ["g1-2", "context attached"]]),
    )?;
    let extension = cli(
        w,
        exe,
        &f,
        &["flow", "budget", id, "--add-calls", "1"],
        None,
    )?;
    expect(
        w,
        obs,
        "one more call fits the extended budget",
        json!(extension.code),
        json!(0),
    )?;

    let again = resume(w, exe, &f, id, None, None)?;
    let steps = ["write", "review 1", "review 2"];
    expect(
        w,
        obs,
        "the same unresolved gap survives the review and the accepted one stays waived",
        json!([
            again.code,
            gap_states(&again.json["openGaps"])?,
            again.json["budget"]["reviewerCalls"],
            f.steps()?
        ]),
        json!([2, [["g1-2", "open"]], 2, steps]),
    )?;
    let mut credited = Vec::new();
    for row in read_events(&file)? {
        if row["kind"] == "intent"
            && row["step"]
                .as_str()
                .is_some_and(|s| s.starts_with("review "))
        {
            let request = read_json(&again.journal()?.join(text(&row["request"])?))?;
            credited.push(json!([row["step"], request["credits"]]));
        }
    }
    expect(
        w,
        obs,
        "the review after the gap reply asks for credits too",
        json!(credited),
        json!([["review 1", true], ["review 2", true]]),
    )?;
    let turns = read_events(&f.codex.join("fake-turns.jsonl"))?;
    let turn = turns
        .iter()
        .find(|turn| turn["step"] == "review 2")
        .ok_or_else(|| io::Error::other("missing second review turn"))?;
    let prompt = text(&turn["prompt"])?;
    let attachment = prompt
        .match_indices("<attachment path=\"owner-gap-reply.json\">\n")
        .find_map(|(offset, tag)| {
            let (data, rest) = prompt[offset + tag.len()..].split_once('\n')?;
            (!data.is_empty() && rest.starts_with("</attachment>")).then_some(data)
        });
    expect(
        w,
        obs,
        "the reviewer receives a dedicated attachment for the reply",
        json!(attachment.is_some()),
        json!(true),
    )?;
    let data: Value = serde_json::from_str(
        attachment.ok_or_else(|| io::Error::other("missing owner gap reply attachment"))?,
    )?;
    let decisions = values(&data["decisions"], |d| {
        json!([d["id"], d["option"], d["material"]])
    })?;
    expect(
        w,
        obs,
        "multiline evidence belongs to the selected gap",
        json!(decisions),
        json!([
            ["g1-1", "accept", null],
            ["g1-2", "attach context or verification", material]
        ]),
    )?;
    let accepted = reply(w, exe, &f, id, "g1-2: accept", None)?;
    expect(
        w,
        obs,
        "the remaining gap can be resolved independently",
        json!(accepted.code),
        json!(0),
    )?;
    let done = resume(w, exe, &f, id, None, None)?;
    expect(
        w,
        obs,
        "both decisions are replayed without another call",
        json!([
            done.code,
            done.json["approved"],
            done.json["budget"]["reviewerCalls"],
            f.steps()?
        ]),
        json!([0, true, 2, steps]),
    )
}

fn review_again_after_cuts(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let f = gap_world(w, "flow-project-verify-gap-resume")?;
    let mut old = FlowWorld::review("blocked", vec![]);
    old["summary"] = json!("The old reviewer could not confirm the fixture result.");
    let mut approved = FlowWorld::review("approved", vec![]);
    approved["gaps"] = json!([]);
    f.answer("review 1", &old)?;
    f.answer("review 2", &approved)?;
    let wait = start(
        w,
        exe,
        &f,
        1,
        json!({"rounds": 1, "budget": {"calls": 3}}),
        None,
    )?;
    let id = wait.run_id()?;
    let file = wait.events_file()?;
    let gaps = &wait.json["openGaps"];
    expect(
        w,
        obs,
        "the decoder accepts the old answer and the owner sees its summary",
        json!([wait.code, gap_states(gaps)?, gaps[0]["what"]]),
        json!([2, [["g1-0", "open"]], old["summary"]]),
    )?;
    let question = text(&wait.json["question"])?;
    observe(w, obs, "legacyGapQuestion", json!(question));
    w.assertion(
        "the owner question shows all three options".into(),
        OPTIONS
            .iter()
            .all(|option| question.contains(&format!("<gap id>: {option}"))),
    )?;

    let before_steps = ["write", "review 1"];
    let reply_cut = reply(
        w,
        exe,
        &f,
        id,
        "g1-0: review again\n",
        Some("review gap reply"),
    )?;
    expect(
        w,
        obs,
        "the reply is durable before any new review",
        json!([reply_cut.code, f.steps()?]),
        json!([75, before_steps]),
    )?;
    let replied = read_events(&file)?;
    let answer = last(&replied)?;
    expect(
        w,
        obs,
        "the journal has the owner's decision",
        json!([
            answer["kind"],
            answer["step"],
            answer["ownerAnswer"][0]["option"]
        ]),
        json!(["rerun", "review gaps 1", "review again"]),
    )?;

    let intent_cut = resume(w, exe, &f, id, None, Some("intent review 2"))?;
    expect(
        w,
        obs,
        "resume reserves a reviewer key before dispatch",
        json!([intent_cut.code, f.steps()?]),
        json!([75, before_steps]),
    )?;
    let before_dispatch = read_events(&file)?;
    let intent = last(&before_dispatch)?;
    let reply_seq = answer["seq"]
        .as_u64()
        .ok_or_else(|| io::Error::other("missing gap reply sequence"))?;
    expect(
        w,
        obs,
        "the intent binds the reply to the new review",
        json!([intent["kind"], intent["step"], intent["gapReplySeq"]]),
        json!(["intent", "review 2", reply_seq]),
    )?;
    let applied = event(&before_dispatch, "gaps", text(&answer["step"])?)?;
    expect(
        w,
        obs,
        "the review-again decision is applied before the intent",
        json!(gap_states(&applied["gaps"])?),
        json!([["g1-0", "review again"]]),
    )?;
    let key = text(&intent["key"])?;
    let reserved = cli(w, exe, &f, &["flow", "status", id], None)?;
    let budget = &reserved.json["budget"];
    expect(
        w,
        obs,
        "the durable intent reserves one call before dispatch",
        json!([
            reserved.json["jobKey"],
            budget["callLimit"],
            budget["reviewerCalls"]
        ]),
        json!([key, 3, 2]),
    )?;

    let submit_cut = resume(w, exe, &f, id, None, Some("submit review 2"))?;
    expect(
        w,
        obs,
        "resume dispatches the recorded key and cuts before the outcome is recorded",
        json!(submit_cut.code),
        json!(75),
    )?;
    let after_submit = read_events(&file)?;
    expect(
        w,
        obs,
        "submission needs no second intent and leaves no recorded outcome yet",
        json!(after_submit == before_dispatch),
        json!(true),
    )?;
    let job = cli(
        w,
        exe,
        &f,
        &["wait", "--key", key, "--wait-sec", "60"],
        None,
    )?;
    let steps = ["write", "review 1", "review 2"];
    expect(
        w,
        obs,
        "the executor finished one re-review under the reserved key",
        json!([job.code, job.json["job"]["key"], f.steps()?]),
        json!([0, key, steps]),
    )?;

    let done = resume(w, exe, &f, id, None, None)?;
    let budget = &done.json["budget"];
    expect(
        w,
        obs,
        "outcome recovery uses the same key and the same budget charge",
        json!([
            done.code,
            done.json["approved"],
            budget["callLimit"],
            budget["writerCalls"],
            budget["reviewerCalls"],
            budget["checkRuns"],
            f.steps()?
        ]),
        json!([0, true, 3, 1, 2, 1, steps]),
    )?;
    let events = read_events(&file)?;
    let keys = events
        .iter()
        .filter(|row| matches(row, "intent", "review 2"))
        .map(|row| &row["key"])
        .collect::<Vec<_>>();
    expect(
        w,
        obs,
        "the reply has exactly one durable review intent",
        json!(keys),
        json!([key]),
    )?;
    expect(
        w,
        obs,
        "the old-format blocked review remains in the journal",
        event(&events, "done", "review 1")?["result"].clone(),
        old,
    )
}

fn review_again_after_failure(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let f = gap_world(w, "flow-project-verify-gap-rerun")?;
    f.answer(
        "review 1",
        &blocked(
            vec![gap(
                "Owner sign-off",
                "The reviewer has no sign-off.",
                false,
            )],
            vec![],
        ),
    )?;
    f.answer(
        "review 2",
        &json!({"flowError": {"message": "Fixture re-review failed."}}),
    )?;
    let wait = start(
        w,
        exe,
        &f,
        1,
        json!({"rounds": 1, "budget": {"calls": 4}}),
        None,
    )?;
    let id = wait.run_id()?;
    let file = wait.events_file()?;
    let recorded = reply(w, exe, &f, id, "g1-1: review again", None)?;
    expect(
        w,
        obs,
        "the owner requests another review",
        json!(recorded.code),
        json!(0),
    )?;
    let replied = read_events(&file)?;
    let answer = last(&replied)?;

    let failed = resume(w, exe, &f, id, None, None)?;
    let steps = ["write", "review 1", "review 2"];
    expect(
        w,
        obs,
        "the failed re-review spends one call and leaves the claim open",
        json!([
            failed.code,
            failed.json["stoppedAt"],
            failed.json["budget"]["reviewerCalls"],
            claim_status(&f)?,
            f.steps()?
        ]),
        json!([2, "gateway failed at review 2", 2, "open", steps]),
    )?;
    let next = text(&failed.json["next"])?;
    observe(w, obs, "failedReviewNextAction", json!(next));
    w.assertion(
        "the stop tells the owner how to retry under a new key".into(),
        next.contains("--rerun \"review 2\""),
    )?;
    let first_events = read_events(&file)?;
    let first = event(&first_events, "intent", "review 2")?;
    let key = text(&first["key"])?;

    let mut approved = FlowWorld::review("approved", vec![]);
    approved["gaps"] = json!([]);
    f.answer("review 2", &approved)?;
    let resumed = resume(w, exe, &f, id, None, None)?;
    expect(
        w,
        obs,
        "a plain resume reads the failed outcome without spending another call",
        json!([
            resumed.code,
            resumed.json["stoppedAt"],
            resumed.json["budget"]["reviewerCalls"],
            f.steps()?
        ]),
        json!([2, "gateway failed at review 2", 2, steps]),
    )?;

    let done = resume(w, exe, &f, id, Some("review 2"), None)?;
    let budget = &done.json["budget"];
    expect(
        w,
        obs,
        "an explicit rerun completes the review with exactly one additional charged call",
        json!([
            done.code,
            done.json["approved"],
            budget["callLimit"],
            budget["writerCalls"],
            budget["reviewerCalls"],
            claim_status(&f)?,
            f.steps()?
        ]),
        json!([
            0,
            true,
            4,
            1,
            3,
            "done",
            ["write", "review 1", "review 2", "review 2"]
        ]),
    )?;
    let intents = read_events(&file)?
        .iter()
        .filter(|row| matches(row, "intent", "review 2"))
        .map(|row| json!([row["attempt"], row["key"], row["gapReplySeq"]]))
        .collect::<Vec<_>>();
    let seq = answer["seq"]
        .as_u64()
        .ok_or_else(|| io::Error::other("missing retry reply sequence"))?;
    expect(
        w,
        obs,
        "the new key is bound to the original reply",
        json!(intents),
        json!([[1, key, seq], [2, format!("{key}-a2"), seq]]),
    )
}

fn blocked_with_findings(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let f = gap_world(w, "flow-project-verify-blocked-findings")?;
    f.answer(
        "review 1",
        &blocked(
            vec![gap("Owner sign-off", "No sign-off is attached.", false)],
            vec![FlowWorld::finding("F1")],
        ),
    )?;
    let result = start(w, exe, &f, 1, json!({}), None)?;
    expect(
        w,
        obs,
        "blocked with findings still finishes directly",
        json!([
            result.code,
            result.json["stoppedAt"],
            claim_status(&f)?,
            f.steps()?
        ]),
        json!([
            2,
            "review verdict blocked",
            "stopped",
            ["write", "review 1"]
        ]),
    )?;
    let events = read_events(&result.events_file()?)?;
    let review = events
        .iter()
        .position(|row| matches(row, "intent", "review 1"))
        .ok_or_else(|| io::Error::other("missing first review intent"))?;
    let kinds = events[review..]
        .iter()
        .filter(|row| row["kind"] != "cleanup")
        .map(|row| &row["kind"])
        .collect::<Vec<_>>();
    expect(
        w,
        obs,
        "blocked with findings keeps its existing journal sequence",
        json!(kinds),
        json!([
            "intent",
            "submitted",
            "done",
            "findings ledger",
            "closing",
            "finished"
        ]),
    )
}

fn area(paths: &[&str], cargo: &[&str], e2e: &[&str], commands: &[&str]) -> Value {
    json!({"paths": paths, "cargo": cargo, "e2e": e2e, "commands": commands})
}

fn tiered() -> Value {
    json!({
        "setup": [FAIL], "checks": [FAIL], "verify": [FAIL], "full": {"run": "local", "commands": [FAIL]},
        "tools": ["node"], "writerEnv": {"FLOW_LEVELS_WRITER": "preserved"}, "writerBlockedTools": ["cargo"],
        "levels": {
            "version": 1, "package": [LINT],
            "integration": {
                "areas": [area(&["src/math.mjs"], &["math"], &["math-test"], &[TARGET])],
                "fallback": {"cargo": [], "e2e": ["smoke-fallback"], "commands": [FALLBACK]},
            },
            "release": {"run": "local", "commands": [FAIL]},
        },
    })
}

fn tiered_solo(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-project-verify-tiered-solo")?;
    let f = FlowWorld::create(w)?;
    let mut config = tiered();
    let renamed = "node --check lib/renamed.mjs";
    let deleted =
        r#"node -e 'if (require("node:fs").existsSync("extra/remove.mjs")) process.exit(1)'"#;
    config["levels"]["integration"]["areas"]
        .as_array_mut()
        .unwrap()
        .extend([
            area(&["src/old.mjs"], &["old"], &[], &[SMOKE]),
            area(&["lib/"], &["new"], &["rename-test"], &[renamed]),
            area(&["extra/"], &[], &["delete-test"], &[deleted]),
        ]);
    let content = "export const fixture = 1;\n";
    fs::create_dir(f.repo.join("extra"))?;
    for file in ["src/old.mjs", "extra/remove.mjs"] {
        fs::write(f.repo.join(file), content)?;
    }
    git(&f.repo, &["add", "--", "src/old.mjs", "extra/remove.mjs"])?;
    fixture_commit(&f.repo, &["-qm", "Add coverage paths for the fixture"])?;
    let file = configure(&f, &config)?;
    let base = git(&f.repo, &["rev-parse", "HEAD"])?;
    let blob = git(&f.repo, &["rev-parse", &format!("HEAD:{POLICY}")])?;

    for (ordinal, key) in [(1, "checks"), (2, "verify"), (3, "setup")] {
        let mut args = json!({"mode": "agent", "checks": [], "verify": []});
        args[key] = json!([FAIL]);
        let denied = start(w, exe, &f, ordinal, args, None)?;
        observe(
            w,
            obs,
            &format!("rawOverrideRefusal:{key}"),
            denied.json["refused"].clone(),
        );
        w.assertion(
            format!("tiered code-package refuses raw {key} commands"),
            denied.code == 2
                && denied.json["refused"]
                    .as_str()
                    .is_some_and(|reason| reason.contains(&format!("args.{key}"))),
        )?;
    }
    let standalone_file = w.dir.join("standalone.json");
    write_json(
        &standalone_file,
        &json!({"setup": ["node --check smoke.mjs"], "checks": [LINT]}),
    )?;
    let standalone = cli(
        w,
        exe,
        &f,
        &[
            "flow",
            "verify",
            &base,
            "--only",
            "checks",
            "--args",
            &standalone_file.to_string_lossy(),
        ],
        None,
    )?;
    expect(
        w,
        obs,
        "standalone verify still honors explicit overrides",
        json!([
            standalone.code,
            command_receipts(&standalone.json["commands"])?
        ]),
        json!([0, [["node --check smoke.mjs", 0], [LINT, 0]]]),
    )?;

    let old = f.modify_from("src/old.mjs", content, content)?;
    let base_blob = text(&old["baseBlob"])?;
    let changes = vec![
        f.modify_from("src/math.mjs", STUB, FIXED)?,
        json!({"op": "rename", "from": "src/old.mjs", "path": "lib/renamed.mjs", "baseBlob": base_blob, "content": null}),
        json!({"op": "delete", "from": null, "path": "extra/remove.mjs", "baseBlob": base_blob, "content": null}),
        json!({"op": "create", "from": null, "path": "misc/added.mjs", "baseBlob": null, "content": content}),
    ];
    f.answer("write", &FlowWorld::patch(changes, PATCH_SUMMARY))?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    write_json(&file, &json!({"levels": null}))?;
    let cut = start(
        w,
        exe,
        &f,
        4,
        json!({
            "files": ["src/math.mjs", "src/old.mjs", "lib/renamed.mjs", "extra/remove.mjs", "misc/added.mjs"],
            "checks": [], "verify": [],
        }),
        Some("integration plan checks 1"),
    )?;
    expect(
        w,
        obs,
        "an uncommitted policy is ignored, and the selection is durable before checks",
        json!(cut.code),
        json!(75),
    )?;
    let mut selected = None;
    for dir in run_dirs(w)? {
        let events = read_events(&dir.join("events.jsonl"))?;
        if let Some(intent) = events
            .into_iter()
            .find(|row| row["kind"] == "integration plan")
        {
            selected = Some((dir, intent));
            break;
        }
    }
    let (journal, first) =
        selected.ok_or_else(|| io::Error::other("missing journal with integration plan"))?;
    let id = run_name(&journal)?;
    let events_file = journal.join("events.jsonl");
    let run_file = journal.join("run.json");
    let original_run = fs::read(&run_file)?;
    let plan = &first["plan"];
    let tree = text(&plan["tree"])?;
    let commands = [TARGET, SMOKE, renamed, deleted, FALLBACK];
    expect(w, obs, "both rename endpoints, the deletion and the fallback are recorded against the exact Git tree", json!([
        plan["before"], plan["after"], [plan["policy"]["trust"], plan["policy"]["seed"], plan["policy"]["blob"]],
        plan["changedPaths"], plan["uncoveredPaths"], plan["fallback"],
    ]), json!([
        base, tree, [base, base, blob], ["extra/remove.mjs", "lib/renamed.mjs", "misc/added.mjs", "src/math.mjs", "src/old.mjs"], ["misc/added.mjs"], true,
    ]))?;
    expect(
        w,
        obs,
        "the plan includes all selected areas and the bounded fallback",
        json!([plan["cargo"], plan["e2e"], plan["commands"]]),
        json!([
            ["math", "old", "new"],
            ["math-test", "rename-test", "delete-test", "smoke-fallback"],
            commands
        ]),
    )?;

    let mut bad_policy: Value = serde_json::from_slice(&original_run)?;
    bad_policy["verificationPolicy"]["blob"] = json!("missing");
    let mut missing_plan: Value = serde_json::from_slice(&original_run)?;
    missing_plan
        .as_object_mut()
        .ok_or_else(|| io::Error::other("run.json is not an object"))?
        .remove("verificationPlan");
    for (field, run) in [
        ("verificationPolicy", bad_policy),
        ("verificationPlan", missing_plan),
    ] {
        write_json(&run_file, &run)?;
        let denied = resume(w, exe, &f, id, None, None)?;
        expect(
            w,
            obs,
            &format!("resume stops with a missing or malformed {field}"),
            json!([
                denied.code != 0,
                denied
                    .stderr
                    .contains("pinned tiered-v1 verification policy or package plan")
            ]),
            json!([true, true]),
        )?;
    }
    let mut no_policy: Value = serde_json::from_slice(&original_run)?;
    no_policy["base"] = json!(f.base);
    no_policy["seed"] = json!(f.base);
    write_json(&run_file, &no_policy)?;
    let missing = resume(w, exe, &f, id, None, None)?;
    expect(
        w,
        obs,
        "an admitted run requires the policy in its pinned Git object",
        json!([
            missing.code != 0,
            missing
                .stderr
                .contains("pinned tiered-v1 policy is missing")
        ]),
        json!([true, true]),
    )?;
    fs::write(&run_file, original_run)?;
    let receipt_cut = resume(
        w,
        exe,
        &f,
        id,
        None,
        Some("checks 1 project.levels.package #1"),
    )?;
    expect(
        w,
        obs,
        "the first package check finishes before the second cut",
        json!(receipt_cut.code),
        json!(75),
    )?;
    let continued = resume(
        w,
        exe,
        &f,
        id,
        None,
        Some("checks 1 project.levels.integration.verify #1"),
    )?;
    expect(
        w,
        obs,
        "the next resume reaches the first integration receipt",
        json!(continued.code),
        json!(75),
    )?;
    let mut events = read_events(&events_file)?;
    let checked = events
        .iter()
        .filter(|row| matches(row, "check ended", "checks 1"))
        .map(|row| &row["result"]["command"])
        .collect::<Vec<_>>();
    expect(
        w,
        obs,
        "the resume reuses the package check receipt",
        json!(checked),
        json!([LINT, TARGET]),
    )?;
    for row in &mut events {
        if row["kind"] == "integration plan" {
            row["kind"] = json!("fixture removed plan");
        }
    }
    write_events(&events_file, &events)?;
    let no_selection = resume(w, exe, &f, id, None, None)?;
    observe(
        w,
        obs,
        "missingIntegrationPlanError",
        no_selection.json["infra"].clone(),
    );
    w.assertion(
        "check recovery stops when its saved selection is missing".into(),
        no_selection.code == 2
            && no_selection.json["infra"].as_str().is_some_and(|problem| {
                problem.contains("saved integration plan for checks 1 is missing")
            }),
    )?;
    let mut restored = read_events(&events_file)?;
    for row in &mut restored {
        if row["kind"] == "fixture removed plan" {
            *row = first.clone();
        }
    }
    write_events(&events_file, &restored)?;
    let result = resume(w, exe, &f, id, Some("checks 1"), None)?;
    let data = &result.json;
    expect(
        w,
        obs,
        "managed solo runs targeted checks and follows normal publication",
        json!([
            result.code,
            data["approved"],
            data["verifiedBy"],
            data.get("fullVerification").is_none()
        ]),
        json!([0, true, "project.levels.integration.verify", true]),
    )?;
    let receipts = std::iter::once(LINT)
        .chain(commands)
        .map(|command| json!([command, 0]))
        .collect::<Vec<_>>();
    expect(
        w,
        obs,
        "only the committed package and integration commands ran and passed",
        json!(command_receipts(&data["verification"]["evidence"])?),
        json!(receipts),
    )?;
    let head_tree = git(&f.repo, &["rev-parse", "HEAD^{tree}"])?;
    expect(
        w,
        obs,
        "published solo tree and recovered selection agree",
        json!([
            data["integrationVerification"]["status"],
            data["integrationVerification"]["plan"],
            head_tree
        ]),
        json!(["passed", plan, tree]),
    )?;
    let replayed = read_events(&events_file)?;
    let intents = replayed
        .iter()
        .filter(|row| row["kind"] == "integration plan")
        .collect::<Vec<_>>();
    expect(
        w,
        obs,
        "resume and explicit retry use the exact single intent",
        json!(intents),
        json!([first]),
    )?;
    let retries = replayed
        .iter()
        .filter(|row| matches(row, "check ended", "checks 1") && row["attempt"] == 2)
        .count();
    expect(
        w,
        obs,
        "the explicit retry runs the complete frozen selection",
        json!(retries),
        json!(6),
    )?;
    let guard = replayed
        .iter()
        .find(|row| row["step"] == "write" && row["writerBuildGuard"].is_object());
    expect(
        w,
        obs,
        "the tool-free writer keeps the no-build rule",
        json!(guard.map(|row| &row["writerBuildGuard"]["mode"])),
        json!("rule-only"),
    )
}

// The shared fake runs this fixture with Node inside the writer's actual environment.
const GUARD_FIXTURE: &str = r#"import assert from "node:assert/strict";
      import { spawnSync } from "node:child_process";
      import fs from "node:fs";
      import path from "node:path";
      const turn = fs.readFileSync(path.join(process.env.CODEX_HOME, "fake-turns.jsonl"), "utf8").trim().split("\n").map(JSON.parse).at(-1);
      const set = turn.config["shell_environment_policy.set"];
      assert.equal(set.FLOW_LEVELS_WRITER, "preserved");
      const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => key.toUpperCase() !== "PATH"));
      const command = process.platform === "win32" ? "cargo.exe" : "cargo";
      const guard = set.PATH.split(path.delimiter)[0].replace(/^"|"$/g, "");
      const result = spawnSync(path.join(guard, command), ["--version"], { env: { ...env, ...set }, encoding: "utf8", timeout: 15000 });
      assert.equal(result.status, 126, result.stderr || result.error?.message);
      assert.match(result.stderr, /cargo is blocked during the writer turn/);
    "#;

fn tiered_wave(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    *w = w.next_fixture("flow-project-verify-tiered-wave")?;
    let f = FlowWorld::create(w)?;
    let config = tiered();
    let mut malformed_config = config.clone();
    malformed_config["levels"]["version"] = json!(2);
    let file = configure(&f, &malformed_config)?;
    let malformed = start(
        w,
        exe,
        &f,
        1,
        json!({"checks": [], "verify": [], "wave": true}),
        None,
    )?;
    observe(
        w,
        obs,
        "unsupportedLevelsVersion",
        malformed.json["refused"].clone(),
    );
    w.assertion(
        "a malformed opt-in stops at admission".into(),
        malformed.code == 2
            && malformed.json["refused"]
                .as_str()
                .is_some_and(|reason| reason.contains("expected version 1")),
    )?;
    fs::write(f.repo.join("guard-fixture.mjs"), GUARD_FIXTURE)?;
    git(&f.repo, &["add", "--", "guard-fixture.mjs"])?;
    fixture_commit(&f.repo, &["-qm", "Add native writer denial fixture"])?;
    configure(&f, &config)?;
    let mut changed_levels = config["levels"].clone();
    changed_levels["package"] = json!([FAIL]);
    let changed = serde_json::to_string(&json!({"levels": changed_levels}))?;
    f.answer("write", &json!({
        "status": "done", "summary": "Wave candidate", "criteria": [], "questions": [], "changedFiles": [], "checks": [],
        "flowWrites": {"src/math.mjs": FIXED, (POLICY): changed}, "flowNodeTest": "guard-fixture.mjs",
    }))?;
    f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    let result = start(
        w,
        exe,
        &f,
        2,
        json!({
            "mode": "agent", "isolated": true, "wave": true, "files": ["src/math.mjs", POLICY],
            "allowCheckChanges": [POLICY], "checks": [], "verify": [],
        }),
        None,
    )?;
    let data = &result.json;
    expect(
        w,
        obs,
        "the wave runs only the committed no-build subset",
        json!([
            result.code,
            data["approved"],
            data["verifiedBy"],
            data.get("fullVerification").is_none()
        ]),
        json!([0, true, "project.levels.package", true]),
    )?;
    expect(
        w,
        obs,
        "the wave uses the original package command",
        json!(command_receipts(&data["verification"]["evidence"])?),
        json!([[LINT, 0]]),
    )?;
    let integration = &data["integrationVerification"];
    expect(
        w,
        obs,
        "wave integration remains deferred on a private candidate",
        json!([
            integration["status"],
            integration["evidence"],
            integration["plan"]["uncoveredPaths"],
            fs::read_to_string(&file)?
        ]),
        json!(["deferred", [], [POLICY], serde_json::to_string(&config)?]),
    )?;
    let events = read_events(&result.events_file()?)?;
    let denied_tools = events
        .iter()
        .filter(|row| row["kind"] == "writer tool denied")
        .map(|row| row["tool"].as_str())
        .collect::<Vec<_>>();
    observe(w, obs, "deniedWriterTools", json!(denied_tools));
    w.assertion(
        "managed agent still has physical W1 denial".into(),
        denied_tools.contains(&Some("cargo")),
    )?;
    let unexpected = events
        .iter()
        .filter_map(|row| row["step"].as_str())
        .filter(|step| step.starts_with("setup ") || *step == "verify full")
        .collect::<Vec<_>>();
    expect(
        w,
        obs,
        "the wave has no setup or full verification step",
        json!(unexpected),
        json!([]),
    )
}

pub fn flow_project_verify(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-project-verify";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        legacy(w, exe, obs)?;
        mixed_gaps(w, exe, obs)?;
        attached_evidence(w, exe, obs)?;
        review_again_after_cuts(w, exe, obs)?;
        review_again_after_failure(w, exe, obs)?;
        blocked_with_findings(w, exe, obs)?;
        tiered_solo(w, exe, obs)?;
        tiered_wave(w, exe, obs)
    })
}

pub fn flow_project_verify_ci(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-project-verify-ci";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = FlowWorld::create(w)?;
        configure(&f, &json!({"verify": [FAIL], "full": {"run": "ci"}}))?;
        write_fix(&f)?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let result = start(w, exe, &f, 1, json!({}), None)?;
        expect(
            w,
            obs,
            "the package uses the supplied scoped command and leaves a CI status",
            json!([
                result.code,
                result.json["verifiedBy"],
                result.json["fullVerification"]
            ]),
            json!([0, "args.verify", {"status": "pending_ci"}]),
        )
    })
}

pub fn flow_project_verify_inputs(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    let id = "flow-project-verify-inputs";
    record_flow(bin, out, scratch, id, id, |w, exe, obs| {
        let f = FlowWorld::create(w)?;
        configure(
            &f,
            &json!({"tools": ["fixture-missing-tool"], "verify": [SMOKE]}),
        )?;
        let stopped = start(w, exe, &f, 1, json!({"checks": [], "verify": []}), None)?;
        observe(
            w,
            obs,
            "missingToolRefusal",
            stopped.json["refused"].clone(),
        );
        w.assertion(
            "the missing tool is an environment error".into(),
            stopped.json["refused"]
                .as_str()
                .is_some_and(|reason| reason.contains("fixture-missing-tool")),
        )?;
        expect(
            w,
            obs,
            "no model is called before the tool check",
            json!(f.steps()?),
            json!([]),
        )?;
        let verify = r#"node -e 'const fs = require("node:fs"); const p = require("node:path"); const s = process.env.ZODCHI_VERIFY_REPOSITORY; if (fs.realpathSync(s) === fs.realpathSync(".") || !fs.existsSync(p.join(s,".zodchi","verify.json"))) process.exit(2);'"#;
        configure(&f, &json!({"tools": ["node"], "verify": [verify]}))?;
        write_fix(&f)?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
        let passed = start(w, exe, &f, 2, json!({"checks": [], "verify": []}), None)?;
        expect(
            w,
            obs,
            "the check receives the source locator and runs in the distinct candidate",
            json!([
                passed.code,
                passed.json["rounds"][0]["checks"]["evidence"][0]["exitCode"]
            ]),
            json!([0, 0]),
        )
    })
}
