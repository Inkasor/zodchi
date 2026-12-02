//! Pre-split observations taken through the public CLI. All repositories, accounts and answers are fixtures.
#[path = "characterization/child_recovery.rs"]
mod child_recovery;
#[path = "characterization/cli_contract.rs"]
mod cli_contract;
#[path = "characterization/harness.rs"]
mod harness;
#[path = "characterization/recovery.rs"]
mod recovery;
#[path = "characterization/start_matrix.rs"]
mod start_matrix;

use self::child_recovery::*;
use self::harness::*;
use self::recovery::*;
use self::start_matrix::*;

use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use zodchi_core::util::sha256_hex;
use zodchi_flow::{
    journal::{new_run_id, Journal},
    CUT_EXIT,
};

const STUB: &str = "export const clamp = (x, lo, hi) => x;\n";
const FIXED: &str = "export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n";

fn baseline() -> Value {
    serde_json::from_str(include_str!("fixtures/pre_split/journals.json")).unwrap()
}

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;
use fixture_binaries::binaries;

struct World {
    dir: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    codex: PathBuf,
}

impl Drop for World {
    fn drop(&mut self) {
        if !thread::panicking() {
            let _ = fs::remove_dir_all(&self.dir);
        } else {
            eprintln!("Fixture kept at {}", self.dir.display());
        }
    }
}

#[derive(Debug)]
struct Reply {
    code: i32,
    result: Value,
    err: String,
    out: String,
}

macro_rules! named_starts {
    ($($test:ident => $workflow:literal),+ $(,)?) => {
        $(#[test] fn $test() { check_start($workflow); })+
    };
}

named_starts! {
    start_code_package => "code-package",
    start_asset_round => "asset-round",
    start_branch_review => "branch-review",
    start_design_brief => "design-brief",
    start_incident_triage => "incident-triage",
    start_method_question => "method-question",
    start_ops_script => "ops-script",
    start_research => "research",
    start_rubric_probe => "rubric-probe",
    start_unity_check => "unity-check",
    start_workspace_audit => "workspace-audit",
    start_video => "video",
    start_voiceover => "voiceover",
    start_youtube_publish => "youtube-publish",
    start_candidate_acceptance => "candidate-acceptance",
    start_release_acceptance => "release-acceptance",
    start_player_acceptance => "player-acceptance",
}
