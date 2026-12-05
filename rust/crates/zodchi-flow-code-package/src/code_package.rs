//! `code-package` v1 as a state machine. The engine alone decides every transition: gate, claim, write, apply,
//! cheap checks, verify, commit, review, close, and the stop rules. Models only propose a patch or judge a change.
//!
//! Every effect goes through the journal: a run that was cut is resumed by running the machine again from the start,
//! and each step either comes back from the journal (a recorded result or receipt), is reconciled (an interrupted
//! apply against its expected before/after blobs, an interrupted commit against the branch tip, a submitted model
//! call by polling its key), or runs. An outcome that none of them can settle stops the run with
//! `stoppedAt: "unknown outcome at <step>"` and keeps the claim.

mod auto_scope;
#[cfg(test)]
mod auto_scope_tests;
mod check_failure;
mod check_loop;
mod launch;
mod owner_io;
mod preview;
mod privacy;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_checks;
#[cfg(test)]
mod review_repair_checks_tests;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_commit;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_effects;
#[cfg(test)]
mod review_repair_effects_tests;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_episode;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_pin;
#[cfg(test)]
mod review_repair_plan_tests;
#[cfg(test)]
mod review_repair_prepare_tests;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_replies;
#[doc(hidden)]
pub use review_repair_replies::{checked_repair_answer, RecordedRepairAnswer};
#[cfg(feature = "repair-status-test-fixtures")]
pub use review_repair_replies::{checked_repair_answer_observed, status_fixtures};
#[cfg(test)]
mod review_repair_request_tests;
#[cfg(test)]
mod review_repair_review_prepare_tests;
#[cfg(test)]
mod review_repair_role_tests;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_writer;
#[allow(
    dead_code,
    reason = "reviewer repairs have no production caller until the opt-in round is wired"
)]
mod review_repair_writer_apply;
mod review_request;
mod review_rounds;
mod run_loop;
mod step_io;
pub mod tests_first;
mod worktree;
mod writer_agent;
mod writer_dispatch;
mod writer_setup;

pub use self::check_loop::check_fix_decision;
use self::check_loop::*;
pub(crate) use self::launch::start_run;
use self::launch::*;
pub use self::launch::{resume, start, start_child, start_detached};
use self::owner_io::*;
pub use self::owner_io::{choice_form, credits, handle_reply};
pub use self::preview::dry_run;
use self::preview::*;
use self::privacy::*;
pub(crate) use self::privacy::{
    input_allowance_digests, input_omissions, input_refusal, pin_input_allowances,
};
use self::review_request::*;
use self::review_rounds::*;
pub use self::review_rounds::{recorded_findings, review_round_action};
pub use self::run_loop::unknown_shutdown_files;
use self::run_loop::*;
pub use self::step_io::queue_remark;
use self::step_io::*;
pub use self::worktree::shutdown_candidate;
use self::worktree::*;
use self::writer_dispatch::*;

use crate::{automatic_branch, candidate};
use engine::{
    agent,
    answer_form::{AnswerForm, Choice, Field, FieldType},
    args::{self, is_protected, Args},
    boundary::{cut, Launch},
    catalog::ProjectGate,
    checks, claims, executor, gateway,
    git::Git,
    input_common::{args_digest, args_match, Scrubber, Withholding},
    journal::{self, application_status, candidate_workspace, Journal},
    models::{self, Pick},
    package_source,
    patch::{self, Patch, Refusal},
    review_contract::check_review,
    review_source::{self, FileLine},
    verify,
};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zodchi_core::config::Config;
use zodchi_core::job::{compose_prompt, LIMIT_PROMPT};
use zodchi_core::role::load_role;
use zodchi_core::role::Overrides;
use zodchi_core::util::{fail, iso, now_ms, parse_iso_ms, sha256_hex, GatewayError, Result};
use zodchi_flow_engine as engine;

pub use engine::boundary::{Exit, CUT_EXIT, REVIEWER_GATEWAY_ROLE, WORKFLOW, WRITER_GATEWAY_ROLE};
pub const VERSION: &str = "1";

const RULES: &str = include_str!("../flows/code-package/v1/rules.md");
const AGENT_RULES: &str = include_str!("../flows/code-package/v1/agent-rules.md");
const CHECK_RULES: &str = include_str!("../flows/code-package/v1/check-rules.md");
const WRITE: &str = include_str!("../flows/code-package/v1/write.md");
const FIX: &str = include_str!("../flows/code-package/v1/fix.md");
const EXPERT_FIX: &str = include_str!("../flows/code-package/v1/expert-fix.md");
const PRIVACY_REVISION: &str = "Step: {{step}} (code-package v1, run {{run}})\n\n{{failures}}\n\nFiles you may change, with blob IDs. The attachments contain placeholders for withheld lines. Use full replacement content for any file containing placeholders; preserve each unselected placeholder exactly once.\n{{files}}\n\n{{rules}}";
const CLOSE: &str = include_str!("../flows/code-package/v1/close.md");
const REVIEW: &str = include_str!("../flows/code-package/v1/review.md");
const PATCH_SCHEMA_V1: &str = include_str!("../flows/code-package/v1/patch.schema.json");
const PATCH_SCHEMA_V2: &str = include_str!("../flows/code-package/v2/patch.schema.json");
pub(crate) const REVIEW_SCHEMA: &str = include_str!("../flows/code-package/v1/review.schema.json");
const WAVE_INTEGRATION: &str = "wave-integration";
const WAVE_WRITER_RULE: &str =
    "The lead builds and runs end-to-end verification after wave integration.";
const WRITER_NO_PROGRESS: &str = "writer no progress";
const WRITER_LIMIT: &str = "writer continuation limit";
const CHECK_FIX_LIMIT: &str = "check fix limit";
const PRIVACY_GATE: &str = "candidate privacy choice";
const WRITER_PROGRESS_REPLIES: [&str; 2] = ["continue", "rerun"];
const MAX_STALLED_TURNS: u64 = 2;
const SCOPE_MAX_BYTES: usize = 32_768;

pub struct PinnedClaim<'a> {
    pub dir: PathBuf,
    label: &'a str,
}

// Include nearby locations because the first affected line can sit just outside the fix.
const FINDING_HUNK_DISTANCE: u64 = 3;

const REVIEW_GAPS: &str = "review gaps";
const NOT_CONVERGING: &str = "not-converging";
const REVIEW_ROUND_LIMIT: &str = "review round limit";
const EXPERT_ROLE: &str = "hardWriter";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFixAction {
    RunWriter,
    Stop,
    WaitForFix { max: u32 },
    WaitForExpert,
    WaitForClose,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CheckFixReply {
    Grant {
        turns: u32,
        direction: Option<String>,
    },
    Expert {
        model: Option<String>,
        direction: Option<String>,
    },
}

#[derive(Debug, PartialEq)]
pub enum ReviewAction<'a> {
    Wait {
        expert_used: bool,
    },
    Expert {
        role: &'static str,
        answer: &'a Value,
    },
    Accept,
    Approve,
    Stop(&'static str),
    CloseFindings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GapOption {
    Accept,
    Attach,
    ReviewAgain,
}

impl GapOption {
    const ALL: [Self; 3] = [Self::Accept, Self::Attach, Self::ReviewAgain];
}

struct GapDecision {
    id: String,
    option: GapOption,
    material: String,
}

pub struct ReplyInput<'a> {
    pub id: &'a str,
    pub config: &'a Config,
    pub run: &'a Value,
    pub file: Option<&'a str>,
    pub allow_files: Option<&'a str>,
    pub answered: Option<&'a str>,
    pub no_new_decisions: bool,
}

/// Shared owner-input operations supplied by the facade.
pub struct ReplyHooks {
    pub check_reply_open: fn(&Journal, &str) -> Result<()>,
    pub no_scope_wait: fn(&str) -> GatewayError,
    pub read_input: fn(&str, bool) -> Result<String>,
    pub private_places: fn(&Config, &Value) -> [(String, &'static str); 2],
    pub record_answer: fn(&mut Journal, &str, Value, Option<Value>) -> Result<Exit>,
    pub max_chars: usize,
    pub max_bytes: usize,
}

/// Named text attachments of a request: (name, bytes).
type Attachments = Vec<(String, Vec<u8>)>;

/// Why the machine stopped early; the result already says it.
struct Halt;
type Step<T> = std::result::Result<T, Halt>;

struct GapEvidence {
    what: String,
    why: String,
    writer_closeable: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GapState {
    Open,
    Finding,
    Accepted,
    ContextAttached,
    ReviewAgain,
    Superseded,
}

struct ReviewGap {
    id: String,
    evidence: GapEvidence,
    state: GapState,
}

struct GapReply {
    seq: u64,
    decisions: Vec<GapDecision>,
}

struct ReviewRound<'a> {
    n: u32,
    candidate: &'a str,
    summary: &'a str,
    unverified: &'a [String],
    verification: &'a Value,
    checks: &'a Value,
    commit: &'a Value,
}

enum ScreenedPrompt {
    Prompt(String),
    Withheld(Vec<String>),
}

struct RoundVerdict {
    review: Value,
    findings: Vec<String>,
    important: Vec<String>,
    verdict: &'static str,
}

struct Run {
    scrubber: Scrubber,
    id: String,
    args: Args,
    cfg: Config,
    git: Git,
    project: Option<Git>,
    journal: Journal,
    base: String,
    seed: String,
    history: Value,
    branch: String,
    brief: String,
    allowed_input_digests: HashSet<String>,
    review_md: Option<String>,
    patch_schema: &'static str,
    verify_plan: verify::Plan,
    levels: Option<verify::levels::Policy>,
    check_paths: checks::ProjectPaths,
    browser: Value,
    writer: Pick,
    reviewer: Pick,
    review_number: u32,
    gaps: Vec<ReviewGap>,
    claims_dir: PathBuf,
    claimed: Vec<String>,
    head: String,
    out: Map<String, Value>,
    keep_claim: bool,
    claim_status: &'static str,
    questions: Vec<String>,
    changed: Vec<String>,
    /// Written paths that are executable (from the applied plans): the candidate tree keeps their mode.
    exec: Vec<String>,
    step: String,
}

// ------------------------------------------------------------------------------------------------- start, resume

#[derive(Clone, Copy)]
pub(crate) enum StartMode<'a> {
    Foreground,
    Detached(Launch),
    Child(&'a str),
    DryRun,
}

// ------------------------------------------------------------------------------------------------- the machine

impl Run {
    // --------------------------------------------------------------------------------------------- journal helpers

    // --------------------------------------------------------------------------------------------- model calls

    // --------------------------------------------------------------------------------------------- apply

    // --------------------------------------------------------------------------------------------- checks

    // --------------------------------------------------------------------------------------------- commit

    // --------------------------------------------------------------------------------------------- review
}

#[cfg(test)]
mod tests {
    use super::writer_agent::{continuation_snapshot_changes, writer_effort_label};
    use super::{
        advance_findings_ledger, changed_line_in_diff, finding_location, findings_ledger,
        not_converging, open_important, package_review_schema, preview_server, Pick,
    };
    use serde_json::{json, Value};
    use zodchi_core::claude::conforms;

    #[test]
    fn continuation_snapshots_only_ignore_absent_missing_paths() {
        let absent = json!({"same": "content"});
        let missing = json!({"same": "content", "new": "missing"});
        let first = json!({"same": "content", "new": "first"});
        let second = json!({"same": "content", "new": "second"});
        let also_first = json!({"same": "content", "new": "first"});
        let null = json!({"same": "content", "new": null});
        for (left, right, expected) in [
            (&absent, &missing, false),
            (&missing, &absent, false),
            (&first, &missing, true),
            (&missing, &first, true),
            (&first, &absent, true),
            (&absent, &first, true),
            (&first, &second, true),
            (&second, &first, true),
            (&first, &also_first, false),
            (&missing, &missing, false),
            (&null, &absent, true),
        ] {
            let changes = continuation_snapshot_changes(
                left.as_object().unwrap(),
                right.as_object().unwrap(),
            );
            assert_eq!(
                changes,
                if expected {
                    vec!["new".to_owned()]
                } else {
                    vec![]
                }
            );
        }
    }

    #[test]
    fn check_rules_display_allowed_path_spelling() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let args = super::args::parse(&json!({
            "label": "paths", "brief": "brief.md", "repo": repo, "files": ["Cargo.toml"],
            "allowCheckChanges": ["test/MixedCase.test.mjs", "TEST/mixedcase.test.mjs"]
        }))
        .unwrap();
        let rules = super::check_rules(&args, &super::verify::Plan::legacy(&args));
        assert!(rules.contains("\"test/MixedCase.test.mjs\""));
        assert!(!rules.contains("test/mixedcase.test.mjs"));
    }

    #[test]
    fn writer_effort_distinguishes_measured_and_selected() {
        assert_eq!(
            writer_effort_label(Some("high"), Some("medium")),
            "actual high"
        );
        assert_eq!(
            writer_effort_label(None, Some("medium")),
            "medium (selected, not verified actual)"
        );
        assert_eq!(writer_effort_label(None, None), "unavailable");
    }

    #[test]
    fn ledger_tracks_open_closed_and_deferred_findings() {
        let finding =
            |id, location| json!({ "id": id, "severity": "important", "location": location });
        let first = advance_findings_ledger(&[], 1, &[finding("F1", "a:1")], |_| false);
        let second = advance_findings_ledger(
            &first,
            2,
            &[
                finding("F1", "a:1"),
                finding("F2", "b:2"),
                finding("F3", "a:3"),
                json!({ "id": "F4", "severity": "important", "location": "b:4", "blocker": { "reason": "boundary" } }),
            ],
            |location| location == "a:3",
        );
        assert_eq!(second[1]["deferred"], true);
        assert_eq!(second[2]["deferred"], false);
        assert_eq!(second[3]["deferred"], false);
        let third = advance_findings_ledger(&second, 3, &[finding("F2", "b:2")], |_| true);
        assert_eq!(third[0]["history"][2]["state"], "closed");
        assert_eq!(third[1]["history"][1]["state"], "open");
        assert_eq!(third[1]["deferred"], true);
        assert_eq!(
            findings_ledger(&[json!({ "kind": "findings ledger", "findings": third })]),
            third
        );
    }

    #[test]
    fn latest_fix_changed_lines_use_new_hunk_ranges() {
        let diff = "@@ -10,2 +10,3 @@\n@@ -30,2 +31,0 @@\n";
        for line in [7, 10, 12, 13, 14, 15, 28, 31, 34] {
            assert!(changed_line_in_diff(diff, line), "{line}");
        }
        for line in [6, 16, 27, 35] {
            assert!(!changed_line_in_diff(diff, line), "{line}");
        }
        assert_eq!(finding_location("src/a.rs:9"), Some(("src/a.rs", Some(9))));
        assert_eq!(
            finding_location("src/a.rs:9:2"),
            Some(("src/a.rs", Some(9)))
        );
        assert_eq!(
            finding_location("src/a.rs:13-14"),
            Some(("src/a.rs", Some(13)))
        );
        assert_eq!(
            finding_location("src/a.rs:20,"),
            Some(("src/a.rs", Some(20)))
        );
        assert_eq!(finding_location("src/a.rs:0"), Some(("src/a.rs", None)));
        assert_eq!(
            finding_location("src/a.rs:some_symbol"),
            Some(("src/a.rs", None))
        );
        assert_eq!(finding_location("src/a.rs"), Some(("src/a.rs", None)));
        assert_eq!(finding_location(""), None);

        let findings: Vec<_> = [
            "src/a.rs:13",
            "src/a.rs:14",
            "src/a.rs:15",
            "src/a.rs:16",
            "src/a.rs",
            "src/b.rs",
            "src/a.rs:13-14",
            "src/a.rs:20-25",
            "src/a.rs:20,",
        ]
        .iter()
        .enumerate()
        .map(|(n, location)| {
            json!({
                "id": format!("F{n}"), "severity": "important", "location": location,
            })
        })
        .collect();
        let ledger = advance_findings_ledger(&[], 2, &findings, |location| {
            finding_location(location).is_some_and(|(path, line)| {
                path == "src/a.rs" && line.is_none_or(|line| changed_line_in_diff(diff, line))
            })
        });
        for (entry, deferred) in ledger
            .iter()
            .zip([false, false, false, true, false, true, false, true, true])
        {
            assert_eq!(entry["deferred"], deferred);
        }
        assert_eq!(super::open_important(&ledger).len(), 5);
    }

    #[test]
    fn convergence_requires_two_consecutive_non_decreases() {
        let snapshot = |round, count| {
            json!({ "kind": "findings ledger", "round": round,
            "findings": (0..count).map(|id| json!({ "id": id, "severity": "important", "deferred": false,
                "history": [{ "round": round, "state": "open" }] })).collect::<Vec<_>>() })
        };
        assert!(not_converging(
            &[snapshot(1, 1), snapshot(2, 1), snapshot(3, 2)],
            3
        ));
        assert!(!not_converging(
            &[snapshot(1, 2), snapshot(2, 1), snapshot(3, 1)],
            3
        ));
        assert!(!not_converging(&[snapshot(1, 1), snapshot(2, 1)], 3));
        let mut gap = snapshot(3, 1);
        gap["assessed"] = json!(false);
        assert!(!not_converging(&[snapshot(1, 1), snapshot(2, 1), gap], 3));
    }

    #[test]
    fn repeated_finding_uses_latest_severity() {
        let first =
            advance_findings_ledger(&[], 1, &[json!({"id":"F1", "severity":"nit"})], |_| false);
        let raised = advance_findings_ledger(
            &first,
            2,
            &[json!({"id":"F1", "severity":"important"})],
            |_| false,
        );
        assert_eq!(open_important(&raised).len(), 1);
        let lowered =
            advance_findings_ledger(&raised, 3, &[json!({"id":"F1", "severity":"nit"})], |_| {
                false
            });
        assert!(open_important(&lowered).is_empty());
    }

    #[test]
    fn review_schema_requires_nullable_blocker_only_for_structured_output() {
        let pick = |provider: &str| Pick {
            provider: provider.into(),
            model: String::new(),
            effort: String::new(),
            account: String::new(),
        };
        let strict = package_review_schema(&pick("codex"));
        let text = package_review_schema(&pick("claude"));
        let mut answer = json!({"verdict":"changes_requested", "summary":"s", "findings":[{"id":"F1", "severity":"important", "location":"a:1", "problem":"p", "consequence":"c", "fix":"f"}], "notVerified":[], "gaps":[]});
        assert!(conforms(&answer, &strict, "answer").is_err());
        assert!(conforms(&answer, &text, "answer").is_ok());
        answer["findings"][0]["blocker"] = Value::Null;
        assert!(conforms(&answer, &strict, "answer").is_ok());
    }

    #[test]
    fn the_flow_schemas_are_checked() {
        let patch: Value =
            serde_json::from_str(include_str!("../flows/code-package/v1/patch.schema.json"))
                .unwrap();
        let ok = json!({ "status": "done", "summary": "s", "unverified": [], "questions": [],
            "changes": [{ "op": "modify", "path": "a", "from": null, "baseBlob": "b", "content": "c" }] });
        assert!(conforms(&ok, &patch, "answer").is_ok());
        let mut bad = ok.clone();
        bad["changes"][0]["op"] = json!("chmod");
        assert!(conforms(&bad, &patch, "answer")
            .unwrap_err()
            .contains("answer.changes[0].op"));
    }

    #[test]
    fn server_preview_routes() {
        let cases = [
            (
                "https://gw.example.org",
                "https://gw.example.org",
                "https://gw.example.org",
            ),
            (
                "https://gw.example.org/prefix/route",
                "https://gw.example.org/prefix/route",
                "https://gw.example.org",
            ),
            (
                "http://[::1]:8080/?a=1#b",
                "http://[::1]:8080/",
                "http://[::1]:8080",
            ),
            (
                concat!(
                    "https://fixture:pass",
                    "@",
                    "gw.example.org:8443/prefix?query#fragment"
                ),
                "https://gw.example.org:8443/prefix",
                "https://gw.example.org:8443",
            ),
            (
                "https://gw.example.org?query",
                "https://gw.example.org",
                "https://gw.example.org",
            ),
            (
                "https://gw.example.org#fragment",
                "https://gw.example.org",
                "https://gw.example.org",
            ),
        ];
        for (url, endpoint, origin) in cases {
            assert_eq!(preview_server(url), Some((endpoint.into(), origin.into())));
        }
        let user_info = format!("https://fixture:{}@/", "pass");
        let escaped_at = format!("https://bad\\{}example.org", "@");
        for url in [
            "",
            "ftp://gw.example.org",
            "https:///prefix",
            user_info.as_str(),
            escaped_at.as_str(),
        ] {
            assert_eq!(preview_server(url), None);
        }
    }
}
