pub mod cli_commands;
pub mod flow_asset_round;
pub mod flow_budget;
pub mod flow_check_records;
pub mod flow_cleanup;
pub mod flow_edits_recovery;
pub mod flow_isolated;
pub mod flow_method_question;
pub mod flow_rubric_probe;
pub mod flow_wave;
pub mod flow_workspace_audit;
pub mod gateway_batch;
pub mod gateway_jobs;
pub mod gateway_wait_keys;
pub mod port_flow_acceptance_01;
pub mod port_flow_acceptance_02;
pub mod port_flow_agent_01;
pub mod port_flow_agent_02;
pub mod port_flow_agent_03;
pub mod port_flow_agent_04;
pub mod port_flow_branch_review_01;
pub mod port_flow_branch_review_02;
pub mod port_flow_check_slot_01;
pub mod port_flow_claude_01;
pub mod port_flow_claude_02;
pub mod port_flow_claude_experts_01;
pub mod port_flow_client_plugin_01;
pub mod port_flow_client_plugin_02;
pub mod port_flow_design_brief_01;
pub mod port_flow_design_brief_02;
pub mod port_flow_design_brief_03;
pub mod port_flow_entry_01;
pub mod port_flow_entry_02;
pub mod port_flow_incident_triage_01;
pub mod port_flow_incident_triage_02;
pub mod port_flow_incident_triage_03;
pub mod port_flow_isolated_01;
pub mod port_flow_isolated_02;
pub mod port_flow_ops_script_01;
pub mod port_flow_ops_script_02;
pub mod port_flow_project_verify_01;
pub mod port_flow_research_01;
pub mod port_flow_research_02;
pub mod port_flow_review_ledger_01;
pub mod port_flow_review_ledger_02;
pub mod port_flow_review_ledger_03;
pub mod port_flow_server_01;
pub mod port_flow_server_02;
pub mod port_flow_unity_check_01;
pub mod port_flow_video_01;
pub mod port_flow_wave_01;
pub mod port_flow_wave_02;
pub mod port_flow_wave_03;
pub mod port_flow_worker_01;
pub mod port_flow_writer_env_01;
pub mod port_gateway_cli_jobs_01;
pub mod port_inline_cli_01;
pub mod port_inline_cli_02;
pub mod port_inline_flow_01;
pub mod port_inline_flow_02;
pub mod port_inline_flow_03;
pub mod port_inline_server_01;
pub mod port_inline_server_02;
pub mod port_inline_server_03;
pub mod port_oracle_compare_01;
pub mod port_video_manifest_01;
pub mod port_video_manifest_02;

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
