use super::{observe, record_flow, Observations};
use crate::{
    flow_world::{fixture_commit, git, FlowWorld},
    harness::{real_path, World},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

const STEPS: [&str; 3] = ["real 1", "games 1", "fold"];
const PRIVATE_WORD: &str = "INTERNAL-LABEL-174";
const STRUCTURE_CLAIM: &str = "Two supports carry the shelf.";
const CLEARANCE_GAP: &str = "The clearance above the shelf is open.";

fn observe_file(
    w: &World,
    observations: &mut Observations,
    name: &str,
    path: &Path,
) -> io::Result<()> {
    observe(w, observations, name, json!(fs::read(path)?));
    Ok(())
}

fn entry_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn valid_run_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 22
        && bytes[8] == b'-'
        && bytes[15] == b'-'
        && bytes[..8]
            .iter()
            .chain(&bytes[9..15])
            .all(u8::is_ascii_digit)
        && bytes[16..]
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

fn validation_run(
    flows: &Path,
    seen: &mut BTreeSet<String>,
    receipt: Option<&Value>,
) -> io::Result<Vec<String>> {
    let mut current = BTreeSet::new();
    if entry_exists(flows)? {
        for entry in fs::read_dir(flows)? {
            current.insert(entry?.file_name().to_string_lossy().into_owned());
        }
    }
    let added: Vec<_> = current.difference(seen).cloned().collect();
    let matches = match (receipt, added.as_slice()) {
        (None, []) => true,
        (Some(receipt), [id]) => {
            receipt["runId"] == id.as_str()
                && valid_run_id(id)
                && fs::symlink_metadata(flows.join(id))?.is_dir()
        }
        _ => false,
    };
    if !matches || !seen.is_subset(&current) {
        return Err(io::Error::other(
            "method-question validation observed an unexpected run directory",
        ));
    }
    *seen = current;
    Ok(added)
}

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

pub fn flow_method_question_resume(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
) -> io::Result<()> {
    record_flow(
        bin,
        out,
        scratch,
        "flow-method-question-resume",
        "flow-method-question-resume",
        |w, exe, observations| {
            let (f, file, input, _) = fixture(w)?;
            let file_arg = file.to_string_lossy();
            let flows = w.zhome.join("flows");
            let output = w.dir.join("method output");
            let fresh = !entry_exists(&flows)? && !entry_exists(&output)?;
            observe(w, observations, "fresh", json!(fresh));
            if !fresh {
                return Err(io::Error::other(
                    "method-question scratch already contains run artifacts",
                ));
            }
            observe_file(w, observations, "initialArgs", &file)?;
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

            let entries = fs::read_dir(&flows)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect::<io::Result<Vec<_>>>()?;
            let run_ids = entries
                .iter()
                .map(|id| id.to_string_lossy())
                .collect::<Vec<_>>();
            observe(w, observations, "startRunIds", json!(run_ids));
            let [run_id] = run_ids.as_slice() else {
                return Err(io::Error::other("expected one visible method-question run"));
            };
            let run_id = run_id.as_ref();
            let journal = flows.join(run_id);
            let run_file = journal.join("run.json");
            if !valid_run_id(run_id)
                || !fs::symlink_metadata(&journal)?.is_dir()
                || !fs::symlink_metadata(&run_file)?.is_file()
                || real_path(&run_file)? != run_file
            {
                return Err(io::Error::other(
                    "the start cut did not create the expected run journal",
                ));
            }
            let started_journal = fs::read(&run_file)?;
            if serde_json::from_slice::<Value>(&started_journal)?["runId"] != run_id {
                return Err(io::Error::other(
                    "the start cut journal has a different run id",
                ));
            }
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
            if !fs::symlink_metadata(&run_file)?.is_file() || real_path(&run_file)? != run_file {
                return Err(io::Error::other(
                    "the submission cut replaced the pinned run journal",
                ));
            }
            let journal = fs::read(&run_file)?;
            if journal != started_journal {
                return Err(io::Error::other("the submission cut changed the run pin"));
            }
            observe(w, observations, "journalPath", json!(run_file));
            observe(w, observations, "journal", json!(journal));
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
            observe_file(w, observations, "reorderedArgs", &file)?;
            let draft_file = output.join(format!("method-{run_id}")).join("options.md");
            let exists = entry_exists(&draft_file)?;
            observe(
                w,
                observations,
                "draftBeforeResume",
                json!({"path": draft_file, "exists": exists}),
            );
            if exists {
                return Err(io::Error::other(
                    "the options sheet already exists before synthesis",
                ));
            }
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
            let steps = f.steps()?;
            observe(w, observations, "completedSteps", json!(steps));
            w.assertion("each step ran once".into(), steps == STEPS)?;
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
            if !fs::symlink_metadata(&draft_file)?.is_file()
                || real_path(&draft_file)? != draft_file
            {
                return Err(io::Error::other(
                    "the completed run did not publish its own options sheet",
                ));
            }
            let canonical_draft = fs::canonicalize(&draft_file)?;
            let receipt_path = Path::new(sheet_file);
            if receipt_path.as_os_str() != draft_file.as_os_str()
                && receipt_path.as_os_str() != canonical_draft.as_os_str()
            {
                return Err(io::Error::other(
                    "the draft receipt points to a different file",
                ));
            }
            let sheet = fs::read(receipt_path)?;
            observe(w, observations, "draftPath", json!(sheet_file));
            observe(w, observations, "draft", json!(sheet));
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
            observe(w, observations, "replayedSteps", json!(steps));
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
    record_flow(
        bin,
        out,
        scratch,
        "flow-method-question-validation",
        "flow-method-question-validation",
        |w, exe, observations| {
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
            let flows = w.zhome.join("flows");
            if entry_exists(&flows)? {
                return Err(io::Error::other(
                    "method-question scratch already contains runs",
                ));
            }
            let mut seen = BTreeSet::new();
            let mut validation_runs = Vec::new();
            observe_file(w, observations, "initialArgs", &file)?;
            let (code, _) = flow(w, exe, &args, None)?;
            validation_runs.push(validation_run(&flows, &mut seen, None)?);
            let steps = f.steps()?;
            observe(w, observations, "disabledSteps", json!(steps));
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
            validation_runs.push(validation_run(&flows, &mut seen, Some(&invalid_source))?);
            let steps = f.steps()?;
            observe(w, observations, "invalidSourceSteps", json!(steps));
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
            validation_runs.push(validation_run(&flows, &mut seen, Some(&empty))?);
            let steps = f.steps()?;
            observe(w, observations, "emptySheetSteps", json!(steps));
            let expected = [&["real 1"][..], &STEPS].concat();
            w.assertion(
                "an empty answer cannot publish a sheet".into(),
                code == 2 && empty["stoppedAt"] == "invalid answer at fold" && steps == expected,
            )?;

            sheet["realFacts"] = json!([{"text": "Unsupported claim", "kind": "documented", "findings": ["missing.1"]}]);
            f.answer("fold", &sheet)?;
            let (code, blocked) = flow(w, exe, &args, None)?;
            validation_runs.push(validation_run(&flows, &mut seen, Some(&blocked))?);
            observe(w, observations, "validationRuns", json!(validation_runs));
            let steps = f.steps()?;
            observe(w, observations, "unsupportedCitationSteps", json!(steps));
            let expected = [&["real 1"][..], &STEPS, &STEPS].concat();
            w.assertion(
                "an invented citation blocks publication".into(),
                code == 2 && blocked["stoppedAt"] == "invalid answer at fold" && steps == expected,
            )?;

            let run_id = blocked["runId"]
                .as_str()
                .filter(|id| valid_run_id(id))
                .ok_or_else(|| io::Error::other("the rejected draft receipt has no run id"))?;
            let draft = w
                .dir
                .join("method output")
                .join(format!("method-{run_id}"))
                .join("options.md");
            observe(
                w,
                observations,
                "unsupportedDraft",
                json!({"path": draft, "exists": entry_exists(&draft)?}),
            );
            w.assertion(
                "the unsupported draft stays out of the output".into(),
                !draft.exists(),
            )
        },
    )
}
