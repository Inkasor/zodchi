use crate::{
    flow_world::{fixture_commit, git, FlowWorld},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const STEPS: [&str; 3] = ["real 1", "games 1", "fold"];
const PRIVATE_WORD: &str = "INTERNAL-LABEL-174";
const STRUCTURE_CLAIM: &str = "Two supports carry the shelf.";
const CLEARANCE_GAP: &str = "The clearance above the shelf is open.";

fn answer(claim: &str, page: &str) -> Value {
    json!({
        "answer": claim,
        "findings": [{"claim": claim, "source": format!("https://example.org/{page}"), "quote": claim}],
        "notFound": [],
    })
}

fn fixture(w: &mut World) -> io::Result<(FlowWorld, PathBuf, Value, Value)> {
    let f = FlowWorld::create(w)?;
    let mut real = answer(STRUCTURE_CLAIM, "structure");
    real["notFound"] = json!([CLEARANCE_GAP]);
    f.answer("real 1", &real)?;
    f.answer(
        "games 1",
        &answer("Repeated shelves share one mesh.", "runtime"),
    )?;
    let sheet = json!({
        "realFacts": [{"text": STRUCTURE_CLAIM, "kind": "documented", "findings": ["real-1.1"]}],
        "constructions": [
            {
                "text": "Share one shelf mesh.", "kind": "documented", "findings": ["games-1.1"],
                "cost": "One mesh", "strength": "Low memory", "limit": "Fixed silhouette",
            },
            {
                "text": "Reuse the mesh with variants.", "kind": "inferred", "findings": ["games-1.1"],
                "cost": "Two variants", "strength": "Flexible sizing", "limit": "Extra setup",
            },
        ],
        "constructionGap": "",
        "follows": [{"text": "Model both supports first.", "kind": "inferred", "findings": ["real-1.1", "games-1.1"]}],
        "unsettled": [{"text": "The silhouette from behind is still open.", "kind": "inferred", "findings": []}],
    });
    f.answer("fold", &sheet)?;

    let input = json!({
        "repo": f.repo,
        "tmp": w.dir.join("method output"),
        "label": "shelf",
        "context": format!("A workshop shelf for a small first-person room.\n{PRIVATE_WORD}"),
        "realLife": ["How is the shelf supported?"],
        "games": ["How do game implementations reuse this shelf?"],
    });
    let file = w.dir.join("method-args.json");
    fs::write(&file, serde_json::to_vec(&input)?)?;
    fs::write(
        w.zhome.join("private-words.txt"),
        format!("{PRIVATE_WORD}\n"),
    )?;
    Ok((f, file, input, sheet))
}

fn flow(w: &mut World, exe: &Path, args: &[&str], cut: Option<&str>) -> io::Result<(i32, Value)> {
    let argv = std::iter::once("flow")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let cwd = w.dir.clone();
    let cut = cut.map(|step| ("ZODCHI_FLOW_CUT", step));
    let (code, stdout, _) = w.command_with_env(exe, &argv, &cwd, cut.as_slice())?;
    Ok((code, serde_json::from_str(&stdout).unwrap_or(Value::Null)))
}

fn run_scenario(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    scenario: impl FnOnce(&mut World, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let trace = out.join(format!("{id}.json"));
    let mut w = match World::for_scenario(out, scratch, id) {
        Ok(world) => world,
        Err(error) => {
            fs::create_dir_all(out)?;
            let receipt = json!({
                "scenario": id, "root": null, "commands": [], "assertions": [],
                "verdict": "fail", "error": error.to_string(),
            });
            fs::write(trace, serde_json::to_vec_pretty(&receipt)?)?;
            return Err(error);
        }
    };
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let result = scenario(&mut w, &exe);
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    let receipt = json!({
        "scenario": id, "root": w.root, "commands": w.commands,
        "assertions": w.assertions, "verdict": verdict,
    });
    fs::write(trace, serde_json::to_vec_pretty(&receipt)?)?;
    result
}

pub fn flow_method_question_resume(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    run_scenario(
        bin,
        out,
        scratch,
        "flow-method-question-resume",
        |w, exe| {
            let (f, file, input, _) = fixture(w)?;
            let file_arg = file.to_string_lossy();
            let (code, _) = flow(
                w,
                exe,
                &["method-question", "--args", &file_arg],
                Some("start method question"),
            )?;
            w.assertion(
                "the worker was cut as soon as the run became visible".into(),
                code == 75,
            )?;

            let flows = w.zhome.join("flows");
            let entries = fs::read_dir(&flows)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            let id = entries.into_iter().min().ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "no visible method-question run")
            })?;
            let run_id: &str = &id.to_string_lossy();
            let (code, _) = flow(
                w,
                exe,
                &["method-question", "--resume", run_id],
                Some("submit games 1"),
            )?;
            w.assertion(
                "the next process continued and cut after the second submission".into(),
                code == 75,
            )?;
            let journal = fs::read(flows.join(&id).join("run.json"))?;
            w.assertion(
                "the journal holds scrubbed input".into(),
                !String::from_utf8_lossy(&journal).contains(PRIVATE_WORD),
            )?;

            // serde_json's workspace configuration preserves object insertion order.
            let mut fields: Vec<_> = input
                .as_object()
                .expect("fixture arguments are an object")
                .iter()
                .collect();
            fields.reverse();
            let reversed = Value::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            fs::write(&file, serde_json::to_vec(&reversed)?)?;
            let (code, done) = flow(
                w,
                exe,
                &["method-question", "--resume", run_id, "--args", &file_arg],
                None,
            )?;
            w.assertion(
                "the next CLI continues the same run".into(),
                code == 0 && done["runId"] == run_id && done["outcome"] == "drafted",
            )?;
            w.assertion("each step ran once".into(), f.steps()? == STEPS)?;
            let two_answers = match &done["answers"] {
                Value::Array(items) => items.len() == 2,
                Value::String(text) => text.encode_utf16().count() == 2,
                Value::Null => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "missing research answers",
                    ))
                }
                value => value["length"].as_f64() == Some(2.0),
            };
            w.assertion("both research answers are available".into(), two_answers)?;

            let sheet_file = done["file"].as_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the draft receipt has no file path",
                )
            })?;
            let sheet = fs::read(sheet_file)?;
            let sheet = String::from_utf8_lossy(&sheet);
            w.assertion(
                "the sheet labels evidence and inference".into(),
                sheet.contains("**documented** Two supports")
                    && sheet.contains("**inferred** Model both"),
            )?;
            w.assertion(
                "the sheet names its sources".into(),
                sheet.contains("https://example.org/structure")
                    && sheet.contains("https://example.org/runtime"),
            )?;
            w.assertion(
                "the draft includes direct evidence and unresolved research".into(),
                sheet.contains("> Two supports carry the shelf.") && sheet.contains(CLEARANCE_GAP),
            )?;
            w.assertion(
                "the draft prints the trade-offs for the two choices".into(),
                sheet.contains("Fixed silhouette") && sheet.contains("Extra setup"),
            )?;

            let (_, status) = flow(w, exe, &["status", run_id], None)?;
            w.assertion(
                "status returns the exact receipt".into(),
                status["status"] == "finished" && status["result"]["sha256"] == done["sha256"],
            )?;
            let (code, replay) = flow(w, exe, &["method-question", "--resume", run_id], None)?;
            let steps = f.steps()?;
            w.assertion(
                "completed run is read without new calls".into(),
                code == 0 && replay["sha256"] == done["sha256"] && steps == STEPS,
            )
        },
    )
}

pub fn flow_method_question_validation(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    run_scenario(
        bin,
        out,
        scratch,
        "flow-method-question-validation",
        |w, exe| {
            let (f, file, _, mut sheet) = fixture(w)?;
            let file_arg = file.to_string_lossy();
            let args = ["method-question", "--args", &file_arg];
            let config = f.repo.join(".zodchi/workflows.json");
            fs::create_dir_all(f.repo.join(".zodchi"))?;
            let select = |domains: &[&str]| -> io::Result<()> {
                fs::write(&config, serde_json::to_vec(&json!({"domains": domains}))?)?;
                git(&f.repo, &["add", "--", ".zodchi/workflows.json"])?;
                fixture_commit(&f.repo, &["-qm", "configure workflow domains"])?;
                Ok(())
            };
            select(&[])?;
            let (code, _) = flow(w, exe, &args, None)?;
            let steps = f.steps()?;
            w.assertion(
                "a disabled domain spends no turns".into(),
                code == 2 && steps.is_empty(),
            )?;
            select(&["gamedev-unity"])?;

            let loose_claim = json!({
                "answer": "A loose claim.",
                "findings": [{"claim": "A loose claim.", "quote": "It might work.", "source": "unknown"}],
                "notFound": [],
            });
            f.answer("real 1", &loose_claim)?;
            let (code, invalid_source) = flow(w, exe, &args, None)?;
            let steps = f.steps()?;
            w.assertion(
                "the run stops before synthesis when a citation is untraceable".into(),
                code == 2
                    && invalid_source["stoppedAt"] == "invalid answer at real 1"
                    && steps == ["real 1"],
            )?;

            f.answer("real 1", &answer(STRUCTURE_CLAIM, "structure"))?;
            f.answer(
                "fold",
                &json!({"realFacts": [], "constructions": [], "follows": [], "unsettled": []}),
            )?;
            let (code, empty) = flow(w, exe, &args, None)?;
            let steps = f.steps()?;
            let expected = [&["real 1"][..], &STEPS].concat();
            w.assertion(
                "an empty answer cannot publish a sheet".into(),
                code == 2 && empty["stoppedAt"] == "invalid answer at fold" && steps == expected,
            )?;

            sheet["realFacts"] = json!([{"text": "Unsupported claim", "kind": "documented", "findings": ["missing.1"]}]);
            f.answer("fold", &sheet)?;
            let (code, blocked) = flow(w, exe, &args, None)?;
            let steps = f.steps()?;
            let expected = [&["real 1"][..], &STEPS, &STEPS].concat();
            w.assertion(
                "an invented citation blocks publication".into(),
                code == 2 && blocked["stoppedAt"] == "invalid answer at fold" && steps == expected,
            )?;

            let run_id = match blocked.get("runId") {
                Some(Value::String(id)) => id.clone(),
                Some(value) => value.to_string(),
                None => "undefined".to_owned(),
            };
            let draft = w
                .dir
                .join("method output")
                .join(format!("method-{run_id}"))
                .join("options.md");
            w.assertion(
                "the unsupported draft stays out of the output".into(),
                !draft.exists(),
            )
        },
    )
}
