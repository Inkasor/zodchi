use crate::{flow_world::FlowWorld, harness::World};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const PICTURE: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\
    \x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\
    \x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xe8\xa9\x08\xf8\
    \x0f\x00\x05\x3c\x02\x54\x5f\x6c\x61\xf2\x00\x00\x00\x00\x49\x45\
    \x4e\x44\xae\x42\x60\x82";
// SHA-256 of the fixed fixture bytes, independent of the gateway request.
const PICTURE_SHA256: &str = "60938aeff26780721e4790e8cc7128438808c8976f544295be548ad6e18a6ad7";
const INCOMPLETE_PICTURE: &[u8] =
    b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x00\x00\x00\x00\x00";

struct ProbeFixture {
    flow: FlowWorld,
    frames: [PathBuf; 2],
    args: Value,
    args_file: PathBuf,
}

impl ProbeFixture {
    fn create(w: &mut World) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let roles = flow.repo.join(".zodchi").join("roles");
        fs::create_dir_all(&roles)?;
        fs::write(
            roles.join("upright.json"),
            serde_json::to_vec(&json!({
                "kind": "decisions",
                "mode": "expert",
                "model": "fixture-model",
                "questions": "upright.questions.json",
            }))?,
        )?;
        fs::write(
            roles.join("upright.questions.json"),
            serde_json::to_vec(&json!([{
                "name": "upright",
                "type": "predicate",
                "instructions": "Does the shelf look upright?",
                "expect": true,
            }]))?,
        )?;
        let frames = [w.dir.join("sound.png"), w.dir.join("defect.png")];
        for file in &frames {
            fs::write(file, PICTURE)?;
        }
        let args = json!({
            "repo": flow.repo,
            "tmp": w.dir.join("verdicts"),
            "label": "shelf",
            "role": "upright",
            "frames": [
                {"file": frames[0], "note": "The workshop shelf", "sound": true, "defects": []},
                {"file": frames[1], "note": "The workshop shelf", "sound": false, "defects": ["upright"]},
            ],
            "paid": true,
        });
        let fixture = Self {
            flow,
            frames,
            args,
            args_file: w.dir.join("args.json"),
        };
        fixture.write_args()?;
        Ok(fixture)
    }

    fn write_args(&self) -> io::Result<()> {
        fs::write(&self.args_file, serde_json::to_vec(&self.args)?)
    }

    fn start(
        &self,
        w: &mut World,
        exe: &Path,
        overrides: &[(&str, &str)],
    ) -> io::Result<(i32, Option<Value>)> {
        self.flow.command(
            w,
            exe,
            &[
                "rubric-probe".into(),
                "--args".into(),
                self.args_file.to_string_lossy().into_owned(),
            ],
            overrides,
        )
    }
}

pub fn flow_rubric_probe_guard(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_scenario(bin, out, scratch, "flow-rubric-probe-guard", |w, exe| {
        let mut fixture = ProbeFixture::create(w)?;
        fixture.args["paid"] = json!(false);
        fixture.write_args()?;
        let (code, unpaid) = fixture.start(w, exe, &[])?;
        w.assertion(
            "the caller explicitly authorizes the Decisions charge".into(),
            code == 2,
        )?;
        w.assertion(
            "the refusal names the required authority".into(),
            refusal_contains(&unpaid.unwrap_or(Value::Null)["refused"], "args.paid"),
        )?;

        fixture.args["paid"] = json!(true);
        fs::write(&fixture.frames[1], INCOMPLETE_PICTURE)?;
        fixture.write_args()?;
        let (code, invalid) = fixture.start(w, exe, &[])?;
        w.assertion(
            "all frames are checked before the first submission".into(),
            code == 2,
        )?;
        w.assertion(
            "the invalid frame is named".into(),
            refusal_contains(&invalid.unwrap_or(Value::Null)["refused"], "frames[1]"),
        )?;
        w.assertion(
            "no run or paid intent exists".into(),
            !w.zhome.join("flows").exists(),
        )
    })
}

pub fn flow_rubric_probe_resume(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_scenario(bin, out, scratch, "flow-rubric-probe-resume", |w, exe| {
        let fixture = ProbeFixture::create(w)?;
        let (code, _) = fixture.start(w, exe, &[("ZODCHI_FLOW_CUT", "submit frame 1")])?;
        w.assertion(
            "the CLI interrupted after submitting the first fixture frame".into(),
            code == 75,
        )?;
        let run_id = fs::read_dir(w.zhome.join("flows"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?
            .into_iter()
            .min()
            .map_or_else(
                || "undefined".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            );
        fs::write(&fixture.frames[1], "new content from a neighboring editor")?;

        let gateway = fixture.flow.repo.join(".agent-tmp").join("gateway");
        let run_key = format!("flow-{run_id}");
        let resume = ["rubric-probe".into(), "--resume".into(), run_id.clone()];
        for (n, outcome, agreement) in [(1, "pass", 0.98), (2, "fail", 0.04)] {
            let key = format!("{run_key}-frame-{n}");
            let (_, stdout, _) = w.command(
                exe,
                &[
                    "wait".into(),
                    "--key".into(),
                    key.clone(),
                    "--wait-sec".into(),
                    "30".into(),
                ],
                &fixture.flow.repo,
            )?;
            let response: Value = serde_json::from_str(&stdout).unwrap_or(Value::Null);
            w.assertion(
                "this isolated test has no API key and makes no network call".into(),
                response["job"]["status"] == "auth_required",
            )?;
            let folder = gateway.join(key);
            let request: Value = serde_json::from_slice(&fs::read(folder.join("request.json"))?)?;
            let image = request["images"]
                .get(0)
                .filter(|value| !value.is_null())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "missing request image")
                })?;
            w.assertion(
                "the job reads the pinned bytes even after an original changes".into(),
                image["sha256"] == PICTURE_SHA256,
            )?;

            // Feed the recorded provider result through the gateway's normal read path.
            let final_file = folder.join("final.json");
            let mut receipt: Value = serde_json::from_slice(&fs::read(&final_file)?)?;
            let fields = receipt.as_object_mut().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected a gateway receipt object",
                )
            })?;
            fields.insert("status".into(), json!("succeeded"));
            fields.insert("error".into(), json!(""));
            fields.insert("tokens".into(), json!({"inputTokens": 10}));
            fields.insert(
                "result".into(),
                json!({"data": {"verdict": {"questions": [
                    {"name": "upright", "outcome": outcome, "agreement": agreement}
                ]}}}),
            );
            fs::write(final_file, serde_json::to_vec(&receipt)?)?;
            if n == 1 {
                let (code, _) = fixture.flow.command(
                    w,
                    exe,
                    &resume,
                    &[("ZODCHI_FLOW_CUT", "submit frame 2")],
                )?;
                w.assertion(
                    "the next CLI advances to the second frame".into(),
                    code == 75,
                )?;
            }
        }

        let (code, result) = fixture.flow.command(w, exe, &resume, &[])?;
        let result = result.unwrap_or(Value::Null);
        w.assertion(
            "the exact run merges the two frame results".into(),
            code == 0 && result["runId"] == run_id && result["inputTokens"].as_f64() == Some(20.0),
        )?;
        let verdict = result["verdicts"]
            .get(0)
            .filter(|value| !value.is_null())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing first verdict"))?;
        w.assertion(
            "the rubric detects the known defect and passes the sound frame".into(),
            verdict["verdict"] == "keep",
        )?;
        let answers = verdict["answers"].as_array().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "missing rubric answer rows")
        })?;
        let paths = answers
            .iter()
            .map(|row| {
                if row.is_null() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "null answer row",
                    ));
                }
                Ok(&row["frame"])
            })
            .collect::<io::Result<Vec<_>>>()?;
        w.assertion(
            "the matrix identifies the exact supplied paths".into(),
            json!(paths) == json!(fixture.frames),
        )?;
        let entries = fs::read_dir(gateway)?.collect::<io::Result<Vec<_>>>()?;
        w.assertion(
            "resume submits each frame once".into(),
            entries
                .iter()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(&run_key))
                .count()
                == 2,
        )
    })
}

fn refusal_contains(value: &Value, needle: &str) -> bool {
    // The oracle searches String(refused). Neither needle can span an array's comma separator.
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(values) => values.iter().any(|value| refusal_contains(value, needle)),
        _ => false,
    }
}

fn record_scenario(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    run: impl FnOnce(&mut World, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let (result, root, commands, assertions) = match World::for_scenario(out, scratch, id) {
        Ok(mut w) => {
            let result = run(&mut w, &exe);
            (result, Some(w.root), w.commands, w.assertions)
        }
        Err(error) => (Err(error), None, vec![], vec![]),
    };
    let verdict = match &result {
        Ok(()) => "pass",
        Err(error) if error.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::create_dir_all(out)?;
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
