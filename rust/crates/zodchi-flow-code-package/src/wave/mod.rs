use std::path::Path;
use zodchi_core::util::{GatewayError, Result};
use zodchi_flow_engine::boundary::Exit;

mod journal;
pub mod plan;
mod run;
pub mod state;
pub use run::{
    accept, amend, amend_expert, land, prepare_resume, reconcile_locked, retry, retry_final, skip, start, status, wait,
    Hooks,
};

pub fn validate_wave(path: &str) -> Result<Exit> {
    let plan = plan::load(Path::new(path)).map_err(GatewayError)?;
    Ok(Exit {
        code: 0,
        result: serde_json::json!({"frontier": plan.layers.first().cloned().unwrap_or_default(), "layers": plan.layers}),
    })
}
