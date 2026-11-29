use crate::{
    flow_world::{FlowWorld, FIXED, STUB},
    harness::World,
};
use serde_json::{json, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

// The asset run records a hash of the input ledger, including its whitespace.
const EMPTY_LEDGER: &str = r#"{
 "method": "timber",
 "rounds": []
}
"#;
const LOOK_LEDGER: &str = r#"{
 "method": "timber",
 "lookMethod": {
  "afterRound": 1,
  "name": "split wood"
 },
 "rounds": [
  {
   "n": 1,
   "owner": "accepted blockout"
  },
  {
   "n": 2,
   "owner": "revise"
  },
  {
   "n": 3,
   "owner": "revise"
  },
  {
   "n": 4,
   "owner": "revise"
  }
 ]
}
"#;
const UNJUDGED_LEDGER: &str = r#"{
 "method": "timber",
 "rounds": [
  {
   "n": 1,
   "owner": null
  }
 ]
}
"#;

struct AssetFixture {
    flow: FlowWorld,
    args: PathBuf,
    ledger: PathBuf,
    plan: Value,
}

impl AssetFixture {
    fn create(w: &mut World) -> io::Result<Self> {
        let flow = FlowWorld::create(w)?;
        let ledger = flow.repo.join("asset.ledger.json");
        let package = w.dir.join("args-00000000-0000-4000-8000-000000000001.json");
        flow.args(&package, &json!({}))?;
        let plan = json!({
            "repo": flow.repo,
            "ledger": ledger,
            "tmp": w.dir.join("asset-output"),
            "label": "shelf",
            "stage": 1,
            "summary": "Make the shelf support check explicit",
            "package": package,
        });
        let mut fixture = Self {
            flow,
            args: w.dir.join("asset.json"),
            ledger,
            plan,
        };
        fixture.write(EMPTY_LEDGER, 1)?;
        Ok(fixture)
    }

    fn write(&mut self, ledger: &str, stage: u8) -> io::Result<()> {
        self.plan["stage"] = json!(stage);
        fs::write(&self.ledger, ledger)?;
        fs::write(&self.args, serde_json::to_vec(&self.plan)?)
    }

    fn read(&self) -> io::Result<Value> {
        Ok(serde_json::from_slice(&fs::read(&self.ledger)?)?)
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
                "asset-round".into(),
                "--args".into(),
                self.args.to_string_lossy().into_owned(),
            ],
            overrides,
        )
    }
}

pub fn flow_asset_round_resume(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_scenario(
        bin,
        out,
        scratch,
        "flow-asset-round-resume",
        |w, exe, observations| {
            let fixture = AssetFixture::create(w)?;
            let flow = &fixture.flow;
            flow.answer(
                "write",
                &FlowWorld::patch(
                    vec![flow.modify_from("src/math.mjs", STUB, FIXED)?],
                    "clamp keeps x in range",
                ),
            )?;
            flow.answer("review 1", &FlowWorld::review("approved", vec![]))?;

            let (code, _) = fixture.start(w, exe, &[("ZODCHI_FLOW_CUT", "asset ledger")])?;
            w.assertion(
                "the parent stopped just after recording the ledger row".into(),
                code == 75,
            )?;
            observations["ledgerAfterCut"] = fixture.read()?;
            let original = first_round(&observations["ledgerAfterCut"])?;
            w.assertion(
                "one round awaits its owner".into(),
                original["n"].as_f64() == Some(1.0) && original["owner"].is_null(),
            )?;
            let id = original["runId"]
                .as_str()
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing asset run ID"))?
                .to_owned();
            let resume = ["asset-round".into(), "--resume".into(), id.clone()];
            let (code, waiting) = flow.command(w, exe, &resume, &[])?;
            w.assertion(
                "another CLI process sees the same pending round".into(),
                code == 2 && waiting.unwrap_or(Value::Null)["status"] == "waiting",
            )?;
            let steps = flow.steps()?;
            observations["stepsWhileWaiting"] = json!(steps);
            w.assertion(
                "the child model steps ran once".into(),
                steps == ["write", "review 1"],
            )?;

            let answer = w.dir.join("owner.txt");
            fs::write(&answer, "accepted shelf support\n")?;
            let (code, _) = flow.command(
                w,
                exe,
                &[
                    "reply".into(),
                    id,
                    "--file".into(),
                    answer.to_string_lossy().into_owned(),
                ],
                &[],
            )?;
            w.assertion(
                "the owner verdict is attached to this run".into(),
                code == 0,
            )?;
            let (code, done) = flow.command(w, exe, &resume, &[])?;
            observations["ledgerAfterAcceptance"] = fixture.read()?;
            let rounds = observations["ledgerAfterAcceptance"]["rounds"]
                .as_array()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "missing asset ledger rounds")
                })?;
            w.assertion(
                "owner acceptance closes exactly one round".into(),
                code == 0 && done.unwrap_or(Value::Null)["approved"] == true && rounds.len() == 1,
            )?;
            let ledger = fixture.read()?;
            observations["ownerAfterAcceptance"] = first_round(&ledger)?["owner"].clone();
            w.assertion(
                "the ledger holds the exact verdict".into(),
                observations["ownerAfterAcceptance"] == "accepted shelf support",
            )?;
            let steps = flow.steps()?;
            observations["stepsAfterAcceptance"] = json!(steps);
            w.assertion(
                "acceptance never starts the child again".into(),
                steps == ["write", "review 1"],
            )
        },
    )
}

pub fn flow_asset_round_gate(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    run_scenario(
        bin,
        out,
        scratch,
        "flow-asset-round-gate",
        |w, exe, observations| {
            let mut fixture = AssetFixture::create(w)?;
            fixture.write(EMPTY_LEDGER, 2)?;
            let (code, _) = fixture.start(w, exe, &[])?;
            w.assertion(
                "the look stage needs a selected look method".into(),
                code == 2,
            )?;

            fixture.write(LOOK_LEDGER, 2)?;
            let (code, limited) = fixture.start(w, exe, &[])?;
            w.assertion(
                "an earlier acceptance does not reset the limit under a new method".into(),
                code == 2,
            )?;
            w.assertion(
                "the refusal identifies the current method".into(),
                mentions_round_limit(&limited.unwrap_or(Value::Null)["refused"]),
            )?;

            fixture.write(UNJUDGED_LEDGER, 1)?;
            let (code, _) = fixture.start(w, exe, &[])?;
            let steps = fixture.flow.steps()?;
            observations["stepsAfterRefusal"] = json!(steps);
            w.assertion(
                "an unjudged prior round spends no model turns".into(),
                code == 2 && steps.is_empty(),
            )
        },
    )
}

fn first_round(ledger: &Value) -> io::Result<&Value> {
    ledger["rounds"]
        .get(0)
        .filter(|row| !row.is_null())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing first asset ledger row"))
}

fn mentions_round_limit(refused: &Value) -> bool {
    // The Node assertion searches String(refused), including comma-joined array values.
    match refused {
        Value::String(text) => text.contains("Three rounds"),
        Value::Array(items) => items.iter().any(mentions_round_limit),
        _ => false,
    }
}

fn run_scenario(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    run: impl FnOnce(&mut World, &Path, &mut Value) -> io::Result<()>,
) -> io::Result<()> {
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let mut observations = json!({});
    let (result, root, commands, assertions) = match World::for_scenario(out, scratch, id) {
        Ok(mut w) => {
            let result = run(&mut w, &exe, &mut observations);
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
            "observations": observations,
        }))?,
    )?;
    result
}
