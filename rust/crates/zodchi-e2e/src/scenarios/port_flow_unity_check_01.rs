use super::{observe, record_flow, Observations};
use crate::{flow_world::FlowWorld, harness::World};
use serde_json::json;
use std::{env, fs, io, path::Path, process::Command};

const PNG: &str = "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c63e8a908f80f00053c02545f6c61f20000000049454e44ae426082";

pub fn flow_unity_check_resume(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let id = "flow-unity-check-resume";
    record_flow(bin, out, scratch, id, id, |w, exe, observations| {
        let flow = FlowWorld::create(w)?;
        let fixture = w
            .root
            .join(format!("unity-fixture{}", env::consts::EXE_SUFFIX));
        build_fixture(w, &fixture)?;

        let project = flow.repo.join("Unity Project");
        fs::create_dir_all(project.join("ProjectSettings"))?;
        let plan_file = w.dir.join("steps.json");
        let args_file = w.dir.join("args.json");
        let trace = w.dir.join("unity-fixture.log");
        let mut plan = json!({
            "project": project,
            "steps": [
                {"command": "find_gameobjects", "args": [], "expect": {"/count": 3}},
                {
                    "command": "screenshot",
                    "args": ["--output", "{capture}"],
                    "expect": {"/width": 1},
                    "capture": "yard.png",
                },
            ],
        });
        fs::write(&plan_file, serde_json::to_vec(&plan)?)?;
        fs::write(
            &args_file,
            serde_json::to_vec(&json!({
                "repo": flow.repo,
                "cli": fixture,
                "tmp": w.dir.join("output"),
                "steps": plan_file,
            }))?,
        )?;
        observe(
            w,
            observations,
            "argsBeforeStart",
            serde_json::from_slice(&fs::read(&args_file)?)?,
        );
        observe(
            w,
            observations,
            "planBeforeStart",
            serde_json::from_slice(&fs::read(&plan_file)?)?,
        );
        let args = args_file.to_string_lossy();
        let trace_env = trace.to_string_lossy();
        let run = |w: &mut World, option: &str, value: &str, extra: &[(&str, &str)]| {
            let mut env = vec![
                ("ZODCHI_FIXTURE_UNITY_TRACE", trace_env.as_ref()),
                ("ZODCHI_FIXTURE_UNITY_PNG", PNG),
            ];
            env.extend_from_slice(extra);
            flow.command(
                w,
                exe,
                &["unity-check".into(), option.into(), value.into()],
                &env,
            )
        };

        let (code, dirty) = run(w, "--args", &args, &[("ZODCHI_FIXTURE_UNITY_DIRTY", "1")])?;
        w.assertion("a dirty scene stops the run".into(), code == 2)?;
        w.assertion(
            "the reason identifies the scene guard".into(),
            dirty
                .as_ref()
                .and_then(|body| body["infra"].as_str())
                .is_some_and(|reason| reason.contains("unsaved")),
        )?;
        let calls = read_calls(&trace)?;
        observe(w, observations, "callsAfterDirty", json!(calls));
        w.assertion(
            "no refresh or user step ran".into(),
            !calls.iter().any(|call| call == "refresh"),
        )?;

        let before = runs(w)?;
        observe(w, observations, "runsBeforeInterruptedCut", json!(before));
        let (code, _) = run(w, "--args", &args, &[("ZODCHI_FLOW_CUT", "unity editor 1")])?;
        w.assertion(
            "the worker was cut after the Editor operation without a durable result".into(),
            code == 75,
        )?;
        let interrupted = new_run(w, &before, observations, "interruptedRun")?;
        let (code, stopped) = run(w, "--resume", &interrupted, &[])?;
        w.assertion(
            "the next CLI surfaces the uncertain step".into(),
            code == 2 && stopped.is_some_and(|body| body["unknown"] == true),
        )?;
        let calls = read_calls(&trace)?;
        observe(w, observations, "callsAfterInterruptedResume", json!(calls));
        w.assertion(
            "resume did not issue a second Editor command".into(),
            calls
                .iter()
                .filter(|call| *call == "find_gameobjects")
                .count()
                == 1,
        )?;
        w.assertion(
            "later steps remain pending".into(),
            !calls.iter().any(|call| call == "screenshot"),
        )?;

        let prior_runs = runs(w)?;
        observe(w, observations, "runsBeforeDurableCut", json!(prior_runs));
        let prior_calls = read_calls(&trace)?;
        observe(w, observations, "callsBeforeDurableCut", json!(prior_calls));
        let (code, _) = run(
            w,
            "--args",
            &args,
            &[("ZODCHI_FLOW_CUT", "done unity editor 1")],
        )?;
        w.assertion(
            "the first receipt is durable before the cut".into(),
            code == 75,
        )?;
        let durable = new_run(w, &prior_runs, observations, "durableRun")?;
        plan["steps"][1]["capture"] = json!("changed.png");
        fs::write(&plan_file, serde_json::to_vec(&plan)?)?;
        observe(
            w,
            observations,
            "planBeforeDurableResume",
            serde_json::from_slice(&fs::read(&plan_file)?)?,
        );
        let (code, done) = run(w, "--resume", &durable, &[])?;
        let done = done.unwrap_or_default();
        w.assertion(
            "resume targets the same Editor".into(),
            code == 0 && done["runId"] == durable.as_str() && done["editor"]["pid"] == 1234,
        )?;
        let calls = read_calls(&trace)?;
        observe(w, observations, "callsAfterDurableResume", json!(calls));
        let operations: Vec<_> = calls
            .iter()
            .skip(prior_calls.len())
            .map(String::as_str)
            .filter(|call| matches!(*call, "find_gameobjects" | "screenshot" | "refresh"))
            .collect();
        w.assertion(
            "refresh and completed checks are reused".into(),
            operations == ["refresh", "find_gameobjects", "screenshot"],
        )?;
        let capture = done["steps"][1]["capture"].as_str();
        let recorded_capture = capture.filter(|path| path.ends_with("yard.png"));
        let exists = match recorded_capture {
            Some(path) => Path::new(path).try_exists()?,
            None => false,
        };
        observe(
            w,
            observations,
            "captureAfterResume",
            json!({"path": capture, "exists": exists}),
        );
        w.assertion("the capture belongs to the recorded plan".into(), exists)
    })
}

fn build_fixture(w: &mut World, fixture: &Path) -> io::Result<()> {
    let source = w.checkout()?.join("scripts/e2e/fixtures/unity-cli.rs");
    let cwd = env::current_dir()?;
    let temp = w.root.join("unity-build-tmp");
    fs::create_dir(&temp)?;
    // Use the runner's toolchain environment, including rustup's home, for this setup command.
    let mut command = Command::new("rustc");
    command
        .arg("--edition=2021")
        .arg(&source)
        .arg("-o")
        .arg(fixture)
        .current_dir(&cwd)
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .env("TMPDIR", &temp);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut entry = json!({
        "program": "rustc", "argv": ["--edition=2021", source, "-o", fixture],
        "cwd": cwd, "code": null, "stdout": null, "stderr": null, "timedOut": false,
    });
    let assertion = "build the isolated Unity CLI fixture";
    match command.output() {
        Ok(output) => {
            let code = output.status.code();
            entry["code"] = json!(code);
            entry["stdout"] = json!(String::from_utf8_lossy(&output.stdout));
            entry["stderr"] = json!(String::from_utf8_lossy(&output.stderr));
            entry["stdoutBytes"] = json!(output.stdout);
            entry["stderrBytes"] = json!(output.stderr);
            w.commands.push(entry);
            let check = w.assertion(
                assertion.into(),
                code == Some(0) && output.stderr.is_empty(),
            );
            if cfg!(windows) && code == Some(-1073741502) {
                return Err(io::Error::other("rustc: STATUS_DLL_INIT_FAILED"));
            }
            check
        }
        Err(error) => {
            entry["error"] = json!(error.to_string());
            w.commands.push(entry);
            w.assertion(assertion.into(), false).map_err(|_| {
                io::Error::new(error.kind(), format!("could not start rustc: {error}"))
            })
        }
    }
}

fn read_calls(trace: &Path) -> io::Result<Vec<String>> {
    Ok(fs::read_to_string(trace)?
        .trim()
        .split('\n')
        .map(|call| call.strip_suffix('\r').unwrap_or(call).to_owned())
        .collect())
}

fn runs(w: &World) -> io::Result<Vec<String>> {
    let mut names = fs::read_dir(w.zhome.join("flows"))?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_unstable();
    Ok(names)
}

fn new_run(
    w: &World,
    before: &[String],
    observations: &mut Observations,
    name: &str,
) -> io::Result<String> {
    let id = runs(w)?.into_iter().find(|run| !before.contains(run));
    observe(w, observations, name, json!(id));
    id.ok_or_else(|| io::Error::other(format!("{name}: the cut did not create a run")))
}
