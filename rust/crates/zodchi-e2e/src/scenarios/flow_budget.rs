use crate::{
    flow_world::{FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

const ARGS_FILE: &str = "args-00000000-0000-4000-8000-000000000001.json";

pub fn flow_package_budget(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_scenario(bin, out, scratch, "flow-package-budget", |w, f, exe| {
        let report = |status: &str, flow_writes: Value| {
            json!({
                "status": status,
                "flowWrites": flow_writes,
                "summary": status,
                "criteria": [],
                "questions": [],
                "changedFiles": [],
                "checks": [],
            })
        };
        f.answer("write", &report("more", json!({"src/math.mjs": FIXED})))?;
        f.answer("write continue 1", &report("more", json!({})))?;
        f.answer("write continue 2", &report("done", json!({})))?;
        f.answer("review 1", &FlowWorld::review("approved", vec![]))?;

        let args = w.dir.join(ARGS_FILE);
        f.args(
            &args,
            &json!({"mode": "agent", "continuations": 0, "budget": {"calls": 3}}),
        )?;
        let (code, _) = f.run(
            w,
            exe,
            &args,
            &[("ZODCHI_FLOW_CUT", "submit write continue 1")],
        )?;
        w.assertion(
            "the first automatic continuation has a submitted key".into(),
            code == 75,
        )?;

        // Node takes the first name from readdirSync, which sorts the entries.
        let run = fs::read_dir(w.zhome.join("flows"))?
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .map(|entry| entry.file_name())
            .min()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "undefined".into());
        let (code, pause) = f.resume(w, exe, &run, &[])?;
        let pause = pause.unwrap_or(Value::Null);
        let claim = f.claim()?.unwrap_or(Value::Null);
        w.assertion(
            "the next unsent call waits for a budget decision".into(),
            code == 2
                && pause["budget"]["writerCalls"].as_f64() == Some(3.0)
                && pause["budget"]["reviewerCalls"].as_f64() == Some(0.0)
                && claim["status"] == "open",
        )?;

        let (_, status) = f.status(w, exe, &run, &[])?;
        w.assertion(
            "status explains why it is waiting".into(),
            status.unwrap_or(Value::Null)["reason"] == "budget",
        )?;
        let (code, extension) = f.command(
            w,
            exe,
            &[
                "budget".into(),
                run.clone(),
                "--add-calls".into(),
                "1".into(),
            ],
            &[],
        )?;
        w.assertion(
            "one decision extends the package budget".into(),
            code == 0
                && extension.unwrap_or(Value::Null)["budget"]["callLimit"].as_f64() == Some(4.0),
        )?;

        let (code, finished) = f.resume(w, exe, &run, &[])?;
        let finished = finished.unwrap_or(Value::Null);
        let steps = f.steps()?;
        w.assertion(
            "resuming reuses earlier keys and runs the pending review once".into(),
            code == 0
                && finished["approved"] == true
                && finished["budget"]["reviewerCalls"].as_f64() == Some(1.0)
                && steps == ["write", "write continue 1", "write continue 2", "review 1"],
        )
    })
}

pub fn flow_package_no_progress(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_scenario(
        bin,
        out,
        scratch,
        "flow-package-no-progress",
        |w, f, exe| {
            f.answer(
                "write",
                &FlowWorld::patch(
                    vec![f.modify_from("src/math.mjs", STUB, "export const clamp = () => 9;\n")?],
                    "clamp keeps x in range",
                ),
            )?;
            f.answer("fix 1.1", &FlowWorld::patch(vec![], "No tree changes"))?;

            let args = w.dir.join(ARGS_FILE);
            f.args(&args, &json!({"fixes": 3, "budget": {"calls": 10}}))?;
            let (code, result) = f.run(w, exe, &args, &[])?;
            let result = result.unwrap_or(Value::Null);
            let expected = "same failure on unchanged candidate";
            let stopped = match &result["stoppedAt"] {
                Value::String(reason) => reason.contains(expected),
                Value::Array(values) => values.iter().any(|value| value.as_str() == Some(expected)),
                Value::Null => false,
                _ => return Err(io::Error::other("stoppedAt has no includes method")),
            };
            w.assertion("the stop names the lack of progress".into(), stopped)?;
            let steps = f.steps()?;
            w.assertion(
                "the remaining fixes are spared".into(),
                code == 2
                    && result["budget"]["checkRuns"].as_f64() == Some(2.0)
                    && steps == ["write", "fix 1.1"],
            )
        },
    )
}

fn record_scenario(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    run: impl FnOnce(&mut World, &FlowWorld, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let (root, commands, assertions, result) = match World::for_scenario(out, scratch, id) {
        Ok(mut w) => {
            let exe = bin.join(if cfg!(windows) {
                "zodchi.exe"
            } else {
                "zodchi"
            });
            let result = FlowWorld::create(&mut w).and_then(|f| run(&mut w, &f, &exe));
            (Some(w.root), w.commands, w.assertions, result)
        }
        Err(error) => {
            fs::create_dir_all(out)?;
            (scratch.map(Path::to_path_buf), vec![], vec![], Err(error))
        }
    };
    let verdict = match &result {
        Ok(()) => "pass",
        Err(error) if error.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join(format!("{id}.json")),
        serde_json::to_vec_pretty(&json!({
            "scenario": id,
            "root": root,
            "commands": commands,
            "assertions": assertions,
            "verdict": verdict,
        }))?,
    )?;
    result
}
