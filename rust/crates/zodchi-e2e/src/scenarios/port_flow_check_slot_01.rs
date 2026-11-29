use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld, FIXED, STUB},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const ARGS: &str = "args-00000000-0000-4000-8000-000000000001.json";
const WAITING: &str = "waiting for the check slot";
const STAGE_FIXTURES: [&str; 2] = [".p-fixture", ".p-deadbeef"];
const POLL: Duration = Duration::from_millis(25);

pub fn flow_check_slot(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-check-slot",
        "slot-first",
        |w, exe, obs| {
            let first = FlowWorld::create(w)?;
            let (mut second_world, second) = other_fixture(w, "slot-second")?;
            second_world.zhome = w.zhome.clone();
            let slot = w.dir.join("slot");
            let slot_env = [("ZODCHI_CHECK_SLOT_DIR", path_text(&slot)?)];
            let trace = w.dir.join("check-times.jsonl");
            let release = w.dir.join("release-verify");
            let background_ready = w.dir.join("background-ready");
            let background_release = w.dir.join("release-background");
            let background_write = w.dir.join("background-write");

            for (name, fixture) in [("first", &first), ("second", &second)] {
                write_slot_check(
                    &fixture.repo,
                    name,
                    &trace,
                    &release,
                    &background_ready,
                    &background_release,
                    &background_write,
                )?;
                let config = fixture.repo.join(".zodchi/verify.json");
                fs::create_dir_all(config.parent().unwrap())?;
                fs::write(
                    config,
                    serde_json::to_vec(&json!({
                        "tools": ["node"], "env": {"CHECK_SLOT_CACHE": "{cache}"},
                        "checks": ["node slot-check.mjs check"], "verify": ["node slot-check.mjs verify"],
                    }))?,
                )?;
                git(
                    &fixture.repo,
                    &["add", "--", ".zodchi/verify.json", "slot-check.mjs"],
                )?;
                fixture_commit(&fixture.repo, &["-qm", "Declare timed checks"])?;
                answer_write(fixture, true)?;
            }

            let args = w.dir.join(ARGS);
            first.args(&args, &json!({"checks": [], "verify": []}))?;
            let (code, interruption) = first.run(
                w,
                exe,
                &args,
                &[
                    slot_env[0],
                    ("ZODCHI_FLOW_CUT", "checks 1 project.checks #1"),
                ],
            )?;
            let detail = if code == 75 {
                String::new()
            } else {
                let stderr = w
                    .commands
                    .last()
                    .and_then(|entry| entry["stderr"].as_str())
                    .unwrap_or("");
                exit_detail(&interruption.unwrap_or(Value::Null), stderr)
            };
            w.assertion(
                format!("the first package is cut after its cheap check and before verify{detail}"),
                code == 75,
            )?;
            let flows = w.zhome.join("flows");
            let first_id = first_entry(&flows)?;
            let first_journal = flows.join(&first_id).join("events.jsonl");
            let between = read_rows(&first_journal)?;
            let intent = between
                .iter()
                .find(|e| e["step"] == "checks 1" && e["kind"] == "intent");
            let ended: Vec<_> = between
                .iter()
                .filter(|e| e["step"] == "checks 1" && e["kind"] == "check ended")
                .map(|e| {
                    json!([
                        e["tree"],
                        e["commandIndex"],
                        e["result"]["source"],
                        e["result"]["exitCode"]
                    ])
                })
                .collect();
            let done = between
                .iter()
                .any(|e| e["step"] == "checks 1" && e["kind"] == "done");
            observe(
                w,
                obs,
                "checksAtInterruption",
                json!({"ended": ended, "done": done}),
            );
            w.assertion(
                "only the cheap check has a durable result for the candidate tree".into(),
                json!(ended) == json!([[intent.map(|e| &e["tree"]), 1, "project.checks", 0]]),
            )?;
            w.assertion("the whole step has no receipt yet".into(), !done)?;
            let phases = phase_order(&read_rows(&trace)?);
            observe(w, obs, "checkOrderAtInterruption", json!(phases));
            w.assertion(
                "no verify command started before the cut".into(),
                json!(phases) == json!([["first", "check", "start"], ["first", "check", "end"]]),
            )?;

            clean_abandoned_stage(w, exe, obs, &first, &slot_env)?;

            let mut started = Some(start_cli(
                w,
                exe,
                package_args("--resume", &first_id),
                &slot_env,
                Some("checks 1"),
                false,
            )?);
            let mut queued = None;
            let waiting = (|| {
                until(w, &mut started, &mut queued, "first verify started", || {
                    Ok(read_rows(&trace)?
                        .iter()
                        .any(|e| {
                            e["project"] == "first"
                                && e["phase"] == "verify"
                                && e["event"] == "start"
                        })
                        .then_some(()))
                })?;
                let args = second_world.dir.join(ARGS);
                second.args(&args, &json!({"checks": [], "verify": []}))?;
                queued = Some(start_cli(
                    &second_world,
                    exe,
                    package_args("--args", path_text(&args)?),
                    &slot_env,
                    None,
                    false,
                )?);
                let second_id = until(
                    w,
                    &mut queued,
                    &mut started,
                    "the second package has a journal",
                    || published_run(&flows, Some(&first_id)),
                )?;
                let journal = flows.join(&second_id).join("events.jsonl");
                until(
                    w,
                    &mut queued,
                    &mut started,
                    "the second package is waiting",
                    || wait_event(&journal),
                )?;
                let mut status_job = start_cli(
                    &second_world,
                    exe,
                    vec!["flow".into(), "status".into(), second_id],
                    &slot_env,
                    None,
                    false,
                )?;
                loop {
                    poll_jobs(w, &mut [&mut started, &mut queued]);
                    status_job.poll(w);
                    if status_job.result.is_some() {
                        break;
                    }
                    thread::sleep(POLL);
                }
                let CliResult {
                    code, json: status, ..
                } = result(Some(status_job))?;
                observe(
                    w,
                    obs,
                    "statusWhileWaiting",
                    json!([code, status["status"], status["event"], status["step"]]),
                );
                w.assertion(
                    "status names the wait and the holder".into(),
                    code == 0
                        && status["status"] == "running"
                        && status["event"] == WAITING
                        && status["step"] == format!("checks 1 (held by {first_id})"),
                )?;
                let steps = second.steps()?;
                observe(w, obs, "secondStepsWhileWaiting", json!(steps));
                w.assertion(
                    "the second writer ran while the first verify command held the slot".into(),
                    steps == ["write"],
                )?;
                let rows = read_rows(&trace)?;
                observe(w, obs, "checkOrderWhileWaiting", json!(phase_order(&rows)));
                w.assertion(
                    "the second check has not started".into(),
                    rows.iter().all(|e| e["project"] == "first"),
                )?;
                Ok::<_, io::Error>(journal)
            })();
            let released = fs::write(&release, "");
            settle(w, &mut [&mut started, &mut queued]);

            let completed = (|| {
                let journal = waiting?;
                released?;
                let cut = result(started)?;
                w.assertion(
                    "the first run cut with its check receipt saved and the slot still held".into(),
                    cut.code == 75,
                )?;
                // The original waits for both earlier processes to settle before the final resume.
                let (code, resumed) = first.resume(w, exe, &first_id, &slot_env)?;
                let resumed = resumed.unwrap_or(Value::Null);
                let finished = result(queued)?;
                w.assertion(
                    "both packages finished and the second took over the released slot".into(),
                    code == 0
                        && resumed["approved"] == true
                        && finished.code == 0
                        && finished.json["approved"] == true,
                )?;
                let kinds: Vec<_> = read_rows(&journal)?
                    .into_iter()
                    .filter(|e| e["kind"] == WAITING || e["kind"] == "check slot acquired")
                    .map(|e| e["kind"].clone())
                    .collect();
                observe(w, obs, "secondSlotEvents", json!(kinds));
                w.assertion(
                    "the waiter records one wait and one acquisition".into(),
                    json!(kinds) == json!([WAITING, "check slot acquired"]),
                )?;
                let evidence: Vec<_> = resumed["verification"]["evidence"]
                    .as_array()
                    .ok_or_else(|| missing("verification evidence"))?
                    .iter()
                    .map(|e| json!([e["source"], e["exitCode"]]))
                    .collect();
                observe(w, obs, "resumedVerificationEvidence", json!(evidence));
                w.assertion(
                    "the final evidence keeps the result from before the cut".into(),
                    json!(evidence) == json!([["project.checks", 0], ["project.verify", 0]]),
                )?;
                let recorded = read_rows(&trace)?;
                let phases = phase_order(&recorded);
                let mut expected = Vec::new();
                for project in ["first", "second"] {
                    for phase in ["check", "verify"] {
                        for event in ["start", "end"] {
                            expected.push(json!([project, phase, event]));
                        }
                    }
                }
                observe(w, obs, "finalCheckOrder", json!(phases));
                w.assertion(
                    "both checks and verifies ran once, including after resume".into(),
                    phases == expected,
                )?;
                let ordered = recorded[3]["at"]
                    .as_u64()
                    .zip(recorded[4]["at"].as_u64())
                    .is_some_and(|(end, start)| end <= start);
                observe(w, obs, "slotHandoffInTimeOrder", json!(ordered));
                w.assertion(
                    "the first verify command ended before the second check command started".into(),
                    ordered,
                )?;
                if cfg!(windows) {
                    let state = [
                        background_ready.try_exists()?,
                        background_release.try_exists()?,
                        background_write.try_exists()?,
                    ];
                    observe(w, obs, "backgroundWorkerAtHandoff", json!(state));
                    w.assertion("the previous check's worker was stopped before it could write after slot handoff".into(),
                    state == [true, true, false])?;
                }
                check_private_diagnostics(w, exe, obs)
            })();
            let background_cleanup = fs::write(&background_release, "");
            completed.and(background_cleanup)
        },
    )
}

fn clean_abandoned_stage(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
    first: &FlowWorld,
    slot_env: &[(&str, &str)],
) -> io::Result<()> {
    let root = w.zhome.join("flow-checks");
    let slug = entries(&root)?
        .into_iter()
        .find(|name| root.join(name).join("checkout").exists());
    w.assertion(
        "the interrupted check has a published checkout".into(),
        slug.is_some(),
    )?;
    let slug = slug.ok_or_else(|| missing("checkout slug"))?;
    let workspace = root.join(&slug);
    let head = workspace.join("checkout/.git/HEAD");
    let abandoned = workspace.join(".p-0123abcd");
    let marker = root.join(format!("{slug}.stage-.p-0123abcd"));
    let payload = "old stage";
    fs::create_dir(&abandoned)?;
    fs::write(abandoned.join("input"), payload)?;
    fs::write(&marker, "")?;
    let (code, cleaned) = first.command(w, exe, &["cleanup".into(), "--apply".into()], slot_env)?;
    w.assertion(
        "cleanup runs between the cheap check and verify".into(),
        code == 0,
    )?;
    let cleaned = cleaned.unwrap_or(Value::Null);
    w.assertion(
        "cleanup reports the bytes from the abandoned export".into(),
        cleaned["bytesFreed"] == payload.len() as u64,
    )?;
    let items = cleaned["items"]
        .as_array()
        .ok_or_else(|| missing("cleanup items"))?;
    let removed: Vec<_> = items
        .iter()
        .map(|item| {
            json!([
                item["kind"],
                item["removed"],
                same_path(&item["path"], &abandoned)
            ])
        })
        .collect();
    observe(
        w,
        obs,
        "abandonedStageCleanup",
        json!({"bytesFreed": cleaned["bytesFreed"], "items": removed}),
    );
    w.assertion(
        "only the marked stage is removed".into(),
        json!(removed) == json!([["check-stage", true, true]]),
    )?;
    let state = [
        abandoned.try_exists()?,
        marker.try_exists()?,
        head.try_exists()?,
    ];
    observe(w, obs, "checkoutAfterCleanup", json!(state));
    w.assertion(
        "cleanup removes the abandoned stage and its marker and preserves the checkout".into(),
        state == [false, false, true],
    )?;
    for fixture in STAGE_FIXTURES {
        let dir = workspace.join(fixture);
        w.assertion(
            format!("cleanup leaves the {fixture} fixture out of its plan"),
            !items.iter().any(|item| same_path(&item["path"], &dir)),
        )?;
        let input = fs::read_to_string(dir.join("input"))?;
        observe(
            w,
            obs,
            "stageLikeFixtureAfterCleanup",
            json!({"name": fixture, "input": input}),
        );
        w.assertion(
            format!("cleanup preserves the {fixture} fixture for verify"),
            input == fixture,
        )?;
    }
    Ok(())
}

fn check_private_diagnostics(w: &mut World, exe: &Path, obs: &mut Observations) -> io::Result<()> {
    let private_name = "boreal";
    *w = w.next_fixture(private_name)?;
    let failed = FlowWorld::create(w)?;
    answer_write(&failed, false)?;
    let mut blocked = FlowWorld::patch(vec![], "clamp keeps x in range");
    blocked["status"] = json!("blocked");
    failed.answer("fix 1.1", &blocked)?;
    let diagnostic =
        "const p = require('node:path'); console.error('sibling', p.resolve('..', 'fixture')); \
        console.error('mixed sibling', p.resolve('..') + '/fixture'); process.exit(4)";
    let args = w.dir.join(ARGS);
    failed.args(
        &args,
        &json!({"fixes": 1, "verify": [format!("node -e \"{diagnostic}\"")]}),
    )?;
    let slot = w.dir.join("slot");
    let (code, failure) = failed.run(
        w,
        exe,
        &args,
        &[("ZODCHI_CHECK_SLOT_DIR", path_text(&slot)?)],
    )?;
    let steps = failed.steps()?;
    observe(w, obs, "failedVerificationSteps", json!([code, steps]));
    w.assertion(
        "the failure reaches the fixing writer".into(),
        code == 2 && steps == ["write", "fix 1.1"],
    )?;
    let failure = failure.unwrap_or(Value::Null);
    let journal = fixture_path(w, &failure["journal"])?;
    let ended = read_rows(&journal.join("events.jsonl"))?;
    let command = ended
        .iter()
        .find(|e| e["kind"] == "check ended" && e["result"]["exitCode"] == 4)
        .ok_or_else(|| missing("verification command with exit code 4"))?;
    let log = fs::read_to_string(fixture_path(w, &command["result"]["log"])?)?;
    let raw_private_sibling =
        log.contains(&format!("{private_name}-repo-")) && log.contains("fixture");
    observe(
        w,
        obs,
        "rawDiagnosticNamesPrivateSibling",
        json!(raw_private_sibling),
    );
    w.assertion(
        "the raw diagnostic names the sibling in a private path".into(),
        raw_private_sibling,
    )?;
    let turns = FlowWorld::journal(&failed.codex.join("fake-turns.jsonl"))?;
    let prompt = turns
        .iter()
        .find(|turn| turn["step"] == "fix 1.1")
        .and_then(|turn| turn["prompt"].as_str())
        .ok_or_else(|| missing("fixing prompt"))?;
    let normalized = prompt.replace('\\', "/");
    let locations: Vec<_> = normalized
        .lines()
        .filter(|line| line.starts_with("sibling ") || line.starts_with("mixed sibling "))
        .collect();
    let mentions_private_name = prompt.contains(private_name);
    observe(
        w,
        obs,
        "screenedSiblingDiagnostics",
        json!({"locations": locations, "mentionsPrivateName": mentions_private_name}),
    );
    w.assertion(
        "the fixing prompt preserves the sibling diagnostics in both path spellings".into(),
        locations
            == [
                "sibling <check-workspace>/fixture",
                "mixed sibling <check-workspace>/fixture",
            ],
    )?;
    w.assertion(
        "the fixing prompt omits the private repository name".into(),
        !mentions_private_name,
    )
}

pub fn flow_check_slot_homes(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-check-slot-homes",
        "slot-home-first",
        |w, exe, obs| {
            check_different_homes(w, exe, obs, "slot-home-second", false)?;
            if cfg!(windows) {
                *w = w.next_fixture("slot-fallback-first")?;
                check_different_homes(w, exe, obs, "slot-fallback-second", true)?;
            }
            Ok(())
        },
    )
}

fn check_different_homes(
    w: &mut World,
    exe: &Path,
    obs: &mut Observations,
    second_name: &str,
    fallback: bool,
) -> io::Result<()> {
    let first = FlowWorld::create(w)?;
    let (second_world, second) = other_fixture(w, second_name)?;
    let runtime = w.dir.join("runtime");
    let slot_tmp = w.dir.join("slot-tmp");
    let local_app_data = w.dir.join("local-appdata");
    let trace = w.dir.join("check-order");
    let release = w.dir.join("release-check");
    fs::create_dir(&runtime)?;
    let slot = default_slot(&runtime, &slot_tmp)?;
    w.assertion(
        "the packages use different Zodchi homes".into(),
        !same_path(&json!(w.zhome), &second_world.zhome),
    )?;

    let mut first_env = Vec::new();
    let mut second_env = Vec::new();
    let second_local_app_data = second_world.dir.join("local-appdata");
    if cfg!(windows) {
        first_env.extend([
            ("LOCALAPPDATA", path_text(&local_app_data)?),
            ("ProgramData", path_text(&runtime)?),
        ]);
        if fallback {
            second_env.push(("LOCALAPPDATA", path_text(&local_app_data)?));
        } else {
            second_env.extend([
                ("LOCALAPPDATA", path_text(&second_local_app_data)?),
                ("ProgramData", path_text(&runtime)?),
            ]);
        }
    } else {
        first_env.extend([
            ("ZODCHI_TEST_CHECK_SLOT_TMP", path_text(&slot_tmp)?),
            ("XDG_RUNTIME_DIR", path_text(&runtime)?),
        ]);
        second_env.push(("ZODCHI_TEST_CHECK_SLOT_TMP", path_text(&slot_tmp)?));
    }
    for (name, f) in [("first", &first), ("second", &second)] {
        write_slot_order(&f.repo, name, &trace, &release)?;
        git(&f.repo, &["add", "--", "slot-order.mjs"])?;
        fixture_commit(&f.repo, &["-qm", "Add a timed check"])?;
        answer_write(f, true)?;
    }

    let overrides = json!({"checks": ["node slot-order.mjs"], "verify": []});
    let args = w.dir.join(ARGS);
    first.args(&args, &overrides)?;
    let mut started = Some(start_cli(
        w,
        exe,
        package_args("--args", path_text(&args)?),
        &first_env,
        None,
        true,
    )?);
    let mut queued = None;
    let waiting = (|| {
        until(
            w,
            &mut started,
            &mut queued,
            "the first check holds the slot",
            || {
                Ok(
                    (read_order(&trace)?.first().map(String::as_str) == Some("first start"))
                        .then_some(()),
                )
            },
        )?;
        let first_id = first_entry(&w.zhome.join("flows"))?;
        let shared = read_json(&slot.join("check-slot.json"))?;
        observe(
            w,
            obs,
            "sharedSlotHolder",
            json!({"runId": shared["runId"], "home": shared["home"]}),
        );
        w.assertion(
            "the shared slot identifies the holder and its home".into(),
            names_holder(&shared, &first_id, &w.zhome),
        )?;
        if cfg!(windows) {
            let local = read_json(&local_app_data.join("zodchi/locks/check-slot.json"))?;
            observe(
                w,
                obs,
                "perUserSlotHolder",
                json!({"runId": local["runId"], "home": local["home"]}),
            );
            w.assertion(
                "the per-user receipt identifies the same holder".into(),
                names_holder(&local, &first_id, &w.zhome),
            )?;
        }

        let args = second_world.dir.join(ARGS);
        second.args(&args, &overrides)?;
        queued = Some(start_cli(
            &second_world,
            exe,
            package_args("--args", path_text(&args)?),
            &second_env,
            None,
            true,
        )?);
        let second_flows = second_world.zhome.join("flows");
        let second_id = until(
            w,
            &mut queued,
            &mut started,
            "the second package has a journal",
            || published_run(&second_flows, None),
        )?;
        let journal = second_flows.join(second_id).join("events.jsonl");
        let wait = until(
            w,
            &mut queued,
            &mut started,
            "the second package waits for the first home",
            || wait_event(&journal),
        )?;
        observe(
            w,
            obs,
            "crossHomeWait",
            json!({"holder": wait["holder"], "holderHome": wait["holderHome"]}),
        );
        w.assertion(
            "the wait names the run in the other home".into(),
            wait["holder"] == first_id && same_path(&wait["holderHome"], &w.zhome),
        )?;
        let order = read_order(&trace)?;
        observe(w, obs, "checkOrderWhileWaiting", json!(order));
        w.assertion(
            "the second check has not started while the first is held".into(),
            order == ["first start"],
        )
    })();
    let released = fs::write(&release, "");
    settle(w, &mut [&mut started, &mut queued]);
    waiting?;
    released?;
    let first = result(started)?;
    let second = result(queued)?;
    w.assertion(
        "both packages finish approved".into(),
        first.code == 0
            && first.json["approved"] == true
            && second.code == 0
            && second.json["approved"] == true,
    )?;
    let order = read_order(&trace)?;
    observe(w, obs, "finalCheckOrder", json!(order));
    w.assertion(
        "the checks in the two homes never overlap".into(),
        order == ["first start", "first end", "second start", "second end"],
    )?;
    let receipt_exists = slot.join("check-slot.json").try_exists()?;
    observe(w, obs, "sharedReceiptAfterRelease", json!(receipt_exists));
    w.assertion(
        "release removes the shared owner receipt".into(),
        !receipt_exists,
    )
}

#[cfg(windows)]
fn default_slot(runtime: &Path, _slot_tmp: &Path) -> io::Result<PathBuf> {
    Ok(runtime.join("zodchi/locks"))
}

#[cfg(unix)]
fn default_slot(_runtime: &Path, slot_tmp: &Path) -> io::Result<PathBuf> {
    extern "C" {
        fn geteuid() -> u32;
    }
    fs::create_dir(slot_tmp)?;
    // geteuid takes no arguments and reads the process identity.
    let uid = unsafe { geteuid() };
    Ok(slot_tmp.join(format!("zodchi-{uid}")))
}

fn names_holder(owner: &Value, run_id: &str, home: &Path) -> bool {
    owner["runId"] == run_id && same_path(&owner["home"], home)
}

fn other_fixture(w: &mut World, name: &str) -> io::Result<(World, FlowWorld)> {
    let mut next = w.next_fixture(name)?;
    let flow = FlowWorld::create(&mut next);
    w.commands = std::mem::take(&mut next.commands);
    w.assertions = std::mem::take(&mut next.assertions);
    Ok((next, flow?))
}

fn answer_write(f: &FlowWorld, approve: bool) -> io::Result<()> {
    let edit = f.modify_from("src/math.mjs", STUB, FIXED)?;
    f.answer(
        "write",
        &FlowWorld::patch(vec![edit], "clamp keeps x in range"),
    )?;
    if approve {
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;
    }
    Ok(())
}

fn path_text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("fixture path is not UTF-8: {}", path.display()),
        )
    })
}

fn fixture_path(w: &World, value: &Value) -> io::Result<PathBuf> {
    let path = real_path(Path::new(
        value.as_str().ok_or_else(|| missing("fixture path"))?,
    ))?;
    if !path.starts_with(&w.root) {
        return Err(io::Error::other(format!(
            "path outside the fixture root: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn same_path(value: &Value, expected: &Path) -> bool {
    let Some(value) = value.as_str() else {
        return false;
    };
    let value = Path::new(value);
    let actual = real_path(value).unwrap_or_else(|_| value.to_owned());
    let expected = real_path(expected).unwrap_or_else(|_| expected.to_owned());
    if cfg!(windows) {
        actual.to_string_lossy().replace('\\', "/").to_lowercase()
            == expected.to_string_lossy().replace('\\', "/").to_lowercase()
    } else {
        actual == expected
    }
}

fn missing(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("missing {what}"))
}

fn read_json(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn optional_text(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        read => read,
    }
}

fn read_rows(path: &Path) -> io::Result<Vec<Value>> {
    // Like the original, inspect only complete records when a child is still appending.
    optional_text(path)?
        .split_inclusive('\n')
        .take_while(|line| line.ends_with('\n'))
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn phase_order(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .map(|e| json!([e["project"], e["phase"], e["event"]]))
        .collect()
}

fn read_order(path: &Path) -> io::Result<Vec<String>> {
    Ok(optional_text(path)?
        .trim()
        .lines()
        .map(str::to_owned)
        .collect())
}

fn wait_event(path: &Path) -> io::Result<Option<Value>> {
    Ok(read_rows(path)?.into_iter().find(|e| e["kind"] == WAITING))
}

fn entries(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| missing("UTF-8 fixture name"))?;
        names.push(name);
    }
    names.sort();
    Ok(names)
}

fn first_entry(dir: &Path) -> io::Result<String> {
    entries(dir)?
        .into_iter()
        .next()
        .ok_or_else(|| missing("first run ID"))
}

fn published_run(flows: &Path, exclude: Option<&str>) -> io::Result<Option<String>> {
    let names = match entries(flows) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    for name in names {
        if Some(name.as_str()) != exclude && flows.join(&name).join("run.json").try_exists()? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

fn package_args(flag: &str, value: &str) -> Vec<String> {
    ["flow", "code-package", flag, value]
        .map(str::to_owned)
        .into()
}

struct CliResult {
    code: i32,
    json: Value,
    stderr: String,
}

// This scenario needs both live children and true environment removals to exercise the
// default lock selector. The harness's asynchronous command always sets an explicit slot.
struct Pending {
    child: Option<Child>,
    stdout: PathBuf,
    stderr: PathBuf,
    deadline: Instant,
    record: Option<Value>,
    result: Option<io::Result<CliResult>>,
}

fn start_cli(
    w: &World,
    exe: &Path,
    argv: Vec<String>,
    env: &[(&str, &str)],
    cut: Option<&str>,
    default_lock: bool,
) -> io::Result<Pending> {
    let checkout = w.checkout()?;
    let output = w.dir.join(".agent-tmp");
    fs::create_dir_all(&output)?;
    let subcommand = argv.get(1).ok_or_else(|| missing("Flow subcommand"))?;
    let stdout = output.join(format!("{subcommand}.stdout"));
    let stderr = output.join(format!("{subcommand}.stderr"));
    let mut cmd = Command::new(exe);
    cmd.args(&argv)
        .current_dir(&w.repo)
        .env("HOME", &w.home)
        .env("USERPROFILE", &w.home)
        .env("ZODCHI_HOME", &w.zhome)
        .env("CODEX_HOME", &w.codex)
        .env(
            "ZODCHI_CODEX_BIN",
            checkout.join("scripts/e2e/fake-codex-flow.mjs"),
        )
        .env("ZODCHI_ROLES", checkout.join("roles"))
        .env_remove("OPENAI_API_KEY")
        .env_remove("ZODCHI_DENYLIST")
        .env_remove("ZODCHI_FLOW_CUT")
        .stdin(Stdio::null());
    if default_lock {
        for key in [
            "LOCALAPPDATA",
            "ProgramData",
            "PROGRAMDATA",
            "XDG_RUNTIME_DIR",
            "ZODCHI_CHECK_SLOT_DIR",
        ] {
            cmd.env_remove(key);
        }
    }
    cmd.envs(env.iter().copied());
    if let Some(cut) = cut {
        cmd.env("ZODCHI_FLOW_CUT", cut);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let record = json!({"program": exe, "argv": argv, "cwd": w.repo, "code": null,
        "stdout": null, "stderr": null, "timedOut": false});
    let spawned = (|| -> io::Result<Child> {
        cmd.stdout(File::create(&stdout)?)
            .stderr(File::create(&stderr)?)
            .spawn()
    })();
    let (child, result) = match spawned {
        Ok(child) => (Some(child), None),
        Err(error) => (None, Some(Err(error))),
    };
    Ok(Pending {
        child,
        stdout,
        stderr,
        deadline: Instant::now() + Duration::from_secs(120),
        record: Some(record),
        result,
    })
}

impl Pending {
    fn poll(&mut self, w: &mut World) {
        if let Some(child) = self.child.as_mut() {
            let (status, timed_out) = match child.try_wait() {
                Ok(Some(status)) => (Ok(status), false),
                Ok(None) if Instant::now() < self.deadline => return,
                Ok(None) => {
                    let killed = child.kill();
                    (killed.and_then(|()| child.wait()), true)
                }
                Err(error) => (Err(error), false),
            };
            // Reap on an error from try_wait or kill as well.
            if status.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.child = None;
            let record = self.record.as_mut().expect("live command has a record");
            record["timedOut"] = json!(timed_out);
            self.result = Some((|| {
                let exit_code = status?.code();
                record["code"] = json!(exit_code);
                let code = exit_code.unwrap_or(-1);
                let stdout = fs::read(&self.stdout)?;
                let stderr = fs::read(&self.stderr)?;
                record["stdoutBytes"] = json!(stdout);
                record["stderrBytes"] = json!(stderr);
                record["stdout"] = json!(String::from_utf8_lossy(&stdout));
                let stderr = String::from_utf8_lossy(&stderr).into_owned();
                record["stderr"] = json!(stderr);
                if timed_out {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "command timed out"));
                }
                if code == -1073741502 {
                    return Err(io::Error::other("STATUS_DLL_INIT_FAILED"));
                }
                let json = serde_json::from_slice(&stdout).unwrap_or(Value::Null);
                Ok(CliResult { code, json, stderr })
            })());
        }
        if let Some(mut record) = self.record.take() {
            if let Some(Err(error)) = &self.result {
                record["error"] = json!(error.to_string());
            }
            w.commands.push(record);
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn until<T>(
    w: &mut World,
    running: &mut Option<Pending>,
    peer: &mut Option<Pending>,
    label: &str,
    mut probe: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<T> {
    let running = running.as_mut().ok_or_else(|| missing("running package"))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        poll_jobs(w, &mut [&mut *peer]);
        running.poll(w);
        if let Some(result) = &running.result {
            match result {
                Ok(result) => w.assertion(
                    format!(
                        "the package exited {} before reaching the expected state{}",
                        result.code,
                        exit_detail(&result.json, &result.stderr)
                    ),
                    false,
                )?,
                Err(error) => return Err(io::Error::new(error.kind(), error.to_string())),
            }
        }
        if let Some(value) = probe()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {label}"),
            ));
        }
        thread::sleep(POLL);
    }
}

fn settle(w: &mut World, jobs: &mut [&mut Option<Pending>]) {
    while !poll_jobs(w, jobs) {
        thread::sleep(POLL);
    }
}

fn poll_jobs(w: &mut World, jobs: &mut [&mut Option<Pending>]) -> bool {
    let mut complete = true;
    for job in jobs.iter_mut().filter_map(|job| job.as_mut()) {
        job.poll(w);
        complete &= job.result.is_some();
    }
    complete
}

fn result(job: Option<Pending>) -> io::Result<CliResult> {
    job.and_then(|mut job| job.result.take())
        .ok_or_else(|| missing("package result"))?
}

fn exit_detail(result: &Value, stderr: &str) -> String {
    let reason = ["refused", "infra", "stoppedAt"]
        .into_iter()
        .filter_map(|name| result[name].as_str())
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| stderr.trim());
    if reason.is_empty() {
        String::new()
    } else {
        format!(" ({reason})")
    }
}

fn write_slot_check(
    repo: &Path,
    project: &str,
    trace: &Path,
    release: &Path,
    background_ready: &Path,
    background_release: &Path,
    background_write: &Path,
) -> io::Result<()> {
    let project = serde_json::to_string(project)?;
    let stage_like_fixtures = serde_json::to_string(&STAGE_FIXTURES)?;
    let trace = serde_json::to_string(trace)?;
    let release = serde_json::to_string(release)?;
    let background_ready = serde_json::to_string(background_ready)?;
    let background_release = serde_json::to_string(background_release)?;
    let background_write = serde_json::to_string(background_write)?;
    // Node is the check tool under test, including its inherited background process on Windows.
    fs::write(
        repo.join("slot-check.mjs"),
        format!(
            r#"
import fs from "node:fs";
import {{ spawn }} from "node:child_process";
const phase = process.argv[2];
const project = {project};
const stageLikeFixtures = {stage_like_fixtures};
const backgroundReady = {background_ready};
const backgroundRelease = {background_release};
const waitFor = async (file) => {{
  const deadline = Date.now() + 45000;
  while (!fs.existsSync(file)) {{
    if (Date.now() >= deadline) throw new Error("Timed out waiting for " + file);
    await new Promise(resolve => setTimeout(resolve, 25));
  }}
}};
if (phase === "background") {{
  const ready = backgroundReady + ".tmp";
  fs.writeFileSync(ready, String(process.pid));
  fs.renameSync(ready, backgroundReady);
  await waitFor(backgroundRelease);
  fs.writeFileSync({background_write}, "a previous check is still running");
  process.exit(0);
}}
const cache = process.env.CHECK_SLOT_CACHE;
if (!cache || !fs.statSync(cache).isDirectory()) throw new Error("Expected the declared cache directory");
const record = event => fs.appendFileSync({trace}, JSON.stringify({{ project, phase, event, at: Date.now() }}) + "\n");
record("start");
if (project === "first" && phase === "check") {{
  fs.writeFileSync("../fixture", "created by the cheap check");
  for (const fixture of stageLikeFixtures) {{
    fs.mkdirSync("../" + fixture);
    fs.writeFileSync("../" + fixture + "/input", fixture);
  }}
}}
if (project === "first" && phase === "verify") {{
  if (fs.readFileSync("../fixture", "utf8") !== "created by the cheap check") throw new Error("The original checkout was lost");
  for (const fixture of stageLikeFixtures) {{
    if (fs.readFileSync("../" + fixture + "/input", "utf8") !== fixture) throw new Error("The sibling fixture was lost");
  }}
  if (process.platform === "win32") {{
    spawn(process.execPath, [process.argv[1], "background"], {{ stdio: "ignore", windowsHide: true }}).unref();
    await waitFor(backgroundReady);
  }}
  await waitFor({release});
}}
if (project === "second" && phase === "check" && process.platform === "win32") {{
  // The previous command has exited. Its worker must be gone before this holder can use the slot.
  const pid = Number(fs.readFileSync(backgroundReady, "utf8"));
  if (!Number.isInteger(pid) || pid <= 0) throw new Error("The background worker did not record its PID");
  try {{
    process.kill(pid, 0);
    throw new Error("The previous check's background process is still alive");
  }} catch (error) {{
    if (error.code !== "ESRCH") throw error;
  }}
  fs.writeFileSync(backgroundRelease, "");
}}
record("end");
"#
        ),
    )
}

fn write_slot_order(repo: &Path, name: &str, trace: &Path, release: &Path) -> io::Result<()> {
    let trace = serde_json::to_string(trace)?;
    let release = serde_json::to_string(release)?;
    let first = name == "first";
    fs::write(
        repo.join("slot-order.mjs"),
        format!(
            r#"
import fs from "node:fs";
const trace = {trace};
fs.appendFileSync(trace, "{name} start\n");
if ({first}) {{
  const deadline = Date.now() + 45000;
  while (!fs.existsSync({release})) {{
    if (Date.now() >= deadline) throw new Error("Timed out waiting for the check release");
    await new Promise(resolve => setTimeout(resolve, 25));
  }}
}}
fs.appendFileSync(trace, "{name} end\n");
"#
        ),
    )
}
