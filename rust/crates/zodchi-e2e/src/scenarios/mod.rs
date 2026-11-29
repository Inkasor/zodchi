pub mod cli_commands;
pub mod flow_asset_round;
pub mod flow_budget;
pub mod flow_edits_recovery;
pub mod flow_isolated;
pub mod flow_wave;
pub mod gateway_batch;
pub mod gateway_jobs;
pub mod gateway_wait_keys;

use crate::harness::World;
use serde_json::{json, Value};
use std::{fs, io, path::Path};

type Observations = Vec<Value>;

fn observe(w: &World, observations: &mut Observations, name: &str, value: Value) {
    observations.push(json!({
        "fixture": w.dir.file_name().and_then(|name| name.to_str()),
        "afterCommands": w.commands.len(),
        "name": name,
        "value": value,
    }));
}

fn record_flow(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    id: &str,
    first_fixture: &str,
    run: impl FnOnce(&mut World, &Path, &mut Observations) -> io::Result<()>,
) -> io::Result<()> {
    let exe = bin.join(if cfg!(windows) {
        "zodchi.exe"
    } else {
        "zodchi"
    });
    let mut observations = Vec::new();
    let (result, root, commands, assertions) =
        match World::for_scenario(out, scratch, first_fixture) {
            Ok(mut w) => {
                let result = run(&mut w, &exe, &mut observations);
                (result, Some(w.root), w.commands, w.assertions)
            }
            Err(error) => (Err(error), scratch.map(Path::to_path_buf), vec![], vec![]),
        };
    // The scenario verdict describes the runner. Expected Flow refusals stay in the command records.
    let verdict = match &result {
        Ok(()) => "pass",
        Err(error) if crate::startup_blocked(error) => "blocked",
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
            "observations": observations,
            "verdict": verdict,
        }))?,
    )?;
    result
}
