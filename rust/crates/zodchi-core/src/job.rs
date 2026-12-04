//! Jobs of the gateway. A job is one model call, made in the role the caller names and identified by a key inside
//! the repository it was made from. Repeating a key returns the same job and never spends twice. Nothing is retried
//! and no model is substituted. The folder of a job is `.agent-tmp/gateway/<key>/` with job.json, final.json,
//! request.json, worker.lock, actions.json, in-N/out-N images and codex-stderr.log, as in the reference gateway.

use crate::appserver::{image_type, AppServer, TurnFailed, TurnHooks};
use crate::config::{Account, Config};
use crate::decisions;
use crate::process::{alive, command_without_window, gone, process_start, stop_process};
use crate::role::check_role;
use crate::util::{
    fail, iso, merge, now_ms, parse_iso_ms, pause, pretty, publish, read_stored, sha256_hex,
    write_json_atomic, GatewayError, Result,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

pub const TERMINAL: [&str; 8] = [
    "succeeded",
    "suspect",
    "failed",
    "limited",
    "auth_required",
    "unknown",
    "timeout",
    crate::appserver::SAFETY_BLOCKED,
];
pub const LIMIT_PROMPT: usize = 512 * 1024;
pub const LIMIT_IMAGES: usize = 8;
pub const LIMIT_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const RETENTION_MS: i128 = 7 * 86_400_000;
const WORKER_START_MS: i128 = 60_000;
const GRACE_MS: u64 = 60_000;
const BEAT_MS: u64 = 5000;
const STALE_MS: i128 = 90_000;
const UNSPENT: &str = "the model was not asked and nothing was spent.";
pub const LOGIN_HINT: &str = "Codex is not signed in to a ChatGPT subscription. Sign in yourself: codex login (with CODEX_HOME set to the account's home).";

fn codex_auth_required(error: &TurnFailed) -> bool {
    error.code == "auth_required"
        || (error.code == "failed"
            && error.rpc.as_ref().is_some_and(|rpc| {
                [rpc, &rpc["data"]]
                    .into_iter()
                    .any(|error| crate::appserver::classify_error(error) == "auth_required")
            }))
}

pub fn is_terminal(status: &str) -> bool {
    TERMINAL.contains(&status)
}

#[cfg(test)]
mod suspect_tests {
    use super::*;

    #[test]
    fn claude_expert_rejects_none_effort() {
        let root = std::env::temp_dir();
        let cfg = Config {
            root: None,
            jobs_dir: Some(root.join("unused-jobs")),
            home: root.clone(),
            roles_dir: root.clone(),
            codex_bin: root.join("unused"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: true,
        };
        let req = Request {
            key: "example".into(),
            role: json!({ "name": "expert", "mode": "expert", "kind": "text", "model": "model", "effort": "none" }),
            prompt: "hello".into(),
            images: vec![],
            credits: false,
            paid: false,
            resume: None,
            keep_thread: None,
            fingerprint: None,
        };
        assert_eq!(
            submit_for(&cfg, &req, false, "claude").unwrap_err().0,
            "Claude effort is low, medium, high, xhigh or max."
        );
    }
    #[test]
    fn continuation_copies_the_original_recovery_input_across_jobs() {
        let root = std::env::temp_dir().join(format!(
            "recovery-input-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let jobs = root.join("jobs");
        let first = jobs.join("first");
        fs::create_dir_all(&first).unwrap();
        let cfg = Config {
            root: None,
            jobs_dir: Some(jobs.clone()),
            home: root.clone(),
            roles_dir: root.clone(),
            codex_bin: root.join("unused"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: true,
        };
        let role = json!({ "name": "worker", "mode": "work", "kind": "text", "model": "model", "effort": "medium", "sandbox": "read-only" });
        let completed = json!({ "status": "succeeded", "mode": "work", "keepThread": true,
            "threadId": "thread", "account": "account", "executionSettings": { "role": role } });
        fs::write(first.join("final.json"), pretty(&completed)).unwrap();
        fs::write(first.join("request.json"), pretty(&json!({ "prompt": "original task\n<attachment>screened</attachment>", "images": [{ "index": 0, "ext": "png" }] }))).unwrap();
        fs::write(first.join("in-0.png"), b"original image").unwrap();
        let request = |key: &str, previous: &str| Request {
            key: key.into(),
            role: role.clone(),
            prompt: "short follow-up".into(),
            images: vec![],
            credits: false,
            paid: false,
            resume: Some(previous.into()),
            keep_thread: None,
            fingerprint: None,
        };
        submit(&cfg, &request("second", "first"), false).unwrap();
        fs::write(jobs.join("second/final.json"), pretty(&completed)).unwrap();
        submit(&cfg, &request("third", "second"), false).unwrap();
        let recovery = read_stored(&jobs.join("third/recovery.json")).unwrap();
        assert_eq!(
            recovery["prompt"],
            "original task\n<attachment>screened</attachment>"
        );
        assert_eq!(
            fs::read(jobs.join("third/recovery-0.png"))
                .unwrap()
                .as_slice(),
            b"original image"
        );
        assert_eq!(
            read_stored(&jobs.join("third/request.json")).unwrap()["prompt"],
            "short follow-up"
        );
        fs::remove_file(jobs.join("second/recovery.json")).unwrap();
        submit(&cfg, &request("legacy-continuation", "second"), false).unwrap();
        let legacy = read_stored(&jobs.join("legacy-continuation/recovery.json")).unwrap();
        assert_eq!(
            legacy["prompt"],
            "original task\n<attachment>screened</attachment>"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn repository_job_index_is_local_first_and_cleans_up() {
        let base = std::env::temp_dir().join(format!(
            "gateway-index-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let home = base.join("home");
        let config = |name: &str| {
            let root = base.join(name);
            fs::create_dir_all(&root).unwrap();
            assert!(command_without_window("git")
                .arg("init")
                .arg("-q")
                .arg(&root)
                .status()
                .unwrap()
                .success());
            fs::write(root.join(".gitignore"), ".agent-tmp/\n").unwrap();
            Config {
                jobs_dir: Some(root.join(".agent-tmp/gateway")),
                root: Some(root),
                home: home.clone(),
                roles_dir: home.clone(),
                codex_bin: base.join("unused"),
                accounts: vec![],
                max_parallel_jobs: 1,
                standalone: false,
            }
        };
        let first = config("first");
        let second = config("second");
        let request = |key: &str| Request {
            key: key.into(),
            role: json!({ "name": "expert", "mode": "expert", "kind": "text", "model": "model", "effort": "medium" }),
            prompt: "hello".into(),
            images: vec![],
            credits: false,
            paid: false,
            resume: None,
            keep_thread: None,
            fingerprint: None,
        };
        let (created, is_new) = submit(&first, &request("shared"), false).unwrap();
        assert!(is_new);
        let index = index_file(&first, "shared").unwrap();
        let record = read_stored(&index).unwrap();
        assert_eq!(record["key"], "shared");
        assert_eq!(record["createdAt"], created["createdAt"]);
        let error = job(&second, "shared").unwrap_err().0;
        assert!(error.contains(&first.root.as_ref().unwrap().display().to_string()));
        assert!(error.contains("--root <dir>"));
        assert!(job(&second, "missing")
            .unwrap_err()
            .0
            .starts_with("No job missing in "));
        submit(&second, &request("shared"), false).unwrap();
        for cfg in [&first, &second] {
            assert_eq!(
                job(cfg, "shared").unwrap()["root"],
                cfg.root.as_ref().unwrap().display().to_string()
            );
        }
        fs::remove_dir_all(first.jobs_dir.as_ref().unwrap().join("shared")).unwrap();
        assert!(job(&first, "shared")
            .unwrap_err()
            .0
            .contains(&second.root.as_ref().unwrap().display().to_string()));
        assert!(!index.exists());

        let dir = second.jobs_dir.as_ref().unwrap().join("shared");
        let mut old = read_stored(&dir.join("job.json")).unwrap();
        old["status"] = json!("succeeded");
        old["finishedAt"] = json!("2000-01-01T00:00:00.000Z");
        write_job(&dir, &old).unwrap();
        let second_index = index_file(&second, "shared").unwrap();
        sweep_at(&second, now_ms());
        assert!(!dir.exists());
        assert!(!second_index.exists());

        let blocked_home = base.join("not-a-directory");
        fs::write(&blocked_home, "file").unwrap();
        let mut unwritable = first.clone();
        unwritable.home = blocked_home;
        assert!(submit(&unwritable, &request("unindexed"), false).unwrap().1);
        assert_eq!(job(&unwritable, "unindexed").unwrap()["key"], "unindexed");
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn short_question_requires_work_and_twenty_commands() {
        let role = json!({ "mode": "work" });
        let text = "I followed the instructions. What task should I do?";
        assert!(suspect_reason(&role, text, Some(20)).is_some());
        assert!(suspect_reason(&role, text, Some(19)).is_none());
        assert!(suspect_reason(&role, text, None).is_none());
        assert!(suspect_reason(&json!({ "mode": "expert" }), text, Some(20)).is_none());
        assert!(suspect_reason(&role, "Какую задачу выполнить？", Some(20)).is_some());
        assert!(suspect_reason(&role, &format!("{}?", "a".repeat(239)), Some(20)).is_some());
        assert!(suspect_reason(&role, &format!("{}?", "a".repeat(240)), Some(20)).is_none());
        assert!(suspect_reason(&role, "The work is complete.", Some(20)).is_none());
    }

    #[test]
    fn suspect_command_count_requires_an_audit_source() {
        assert_eq!(recorded_commands(&json!({})), None);
        assert_eq!(recorded_commands(&json!({ "actions": [] })), Some(0));
        assert_eq!(
            recorded_commands(&json!({ "actions": [
                { "type": "command" }, { "type": "fileChange" }, { "type": "command" }
            ] })),
            Some(2)
        );
    }

    #[test]
    fn work_retention_honors_explicit_caller_and_role_settings() {
        assert!(!retain_work_thread(true, false, None, &json!({})));
        assert!(retain_work_thread(
            true,
            false,
            None,
            &json!({ "keepThread": true })
        ));
        assert!(!retain_work_thread(true, false, Some(false), &json!({})));
        assert!(!retain_work_thread(
            true,
            false,
            None,
            &json!({ "keepThread": false })
        ));
        assert!(retain_work_thread(
            true,
            false,
            Some(true),
            &json!({ "keepThread": false })
        ));
        assert!(retain_work_thread(
            true,
            true,
            None,
            &json!({ "keepThread": false })
        ));
        assert!(!retain_work_thread(false, false, None, &json!({})));
    }

    #[test]
    fn only_conforming_schema_output_is_exempt() {
        let role = json!({ "mode": "work", "outputSchema": {
            "type": "object", "required": ["answer"],
            "properties": { "answer": { "type": "string" } }
        }});
        assert!(suspect_reason(&role, r#"{"answer":"What?"}"#, Some(20)).is_none());
        assert!(suspect_reason(&role, r#"{"answer":3,"question":"What?"}"#, Some(20)).is_some());
        assert!(suspect_reason(&role, "What task?", Some(20)).is_some());
    }

    #[test]
    fn updating_a_receipt_preserves_other_turns_without_duplicates() {
        let original = json!([{ "turnId": "one", "endReason": "completed" },
            { "turnId": "two", "endReason": "unknown" }]);
        let updated = json!({ "turnId": "two", "endReason": "failed" });
        let turns = upsert_turn(&original, updated.clone());
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0], original[0]);
        assert_eq!(turns[1], updated);
        assert_eq!(upsert_turn(&json!(turns), updated).len(), 2);
    }

    #[test]
    fn outer_timeout_marks_only_an_unfinished_accepted_turn() {
        let turns = json!([
            { "turnId": "first", "endReason": "completed" },
            { "turnId": "second", "endReason": "unknown" }
        ]);
        let marked = mark_timed_out_turns(&turns);
        assert_eq!(marked[0]["endReason"], "completed");
        assert_eq!(marked[1]["endReason"], "timed_out");
        assert!(mark_timed_out_turns(&json!([])).is_empty());
        assert_eq!(mark_timed_out_turns(&json!(marked.clone())), marked);
    }

    #[test]
    fn timeout_final_record_keeps_observed_usage_and_turn_receipt() {
        let dir = std::env::temp_dir().join(format!(
            "gateway-timeout-record-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir_all(&dir).unwrap();
        let state = JobState {
            dir: dir.clone(),
            current: Arc::new(Mutex::new(json!({ "status": "running", "turns": [] }))),
            decided: Arc::new(AtomicBool::new(false)),
        };
        state
            .save(json!({ "tokens": { "inputTokens": 17, "outputTokens": 4 } }))
            .unwrap();
        state
            .save_turn(
                json!({ "turnId": "turn", "endReason": "unknown", "compactions": 2,
            "toolRouterFailures": 3, "timeLimitWarning": true, "requestCount": 1,
            "inputUnits": 17, "cachedInputUnits": 8, "outputUnits": 4, "reasoningUnits": null,
            "usageSource": "thread/tokenUsage/updated", "unitKind": "tokens" }),
            )
            .unwrap();
        let mut current = state.get();
        let gaps = current["receiptEvidenceGaps"].as_array().unwrap();
        for field in [
            "requestCount",
            "inputUnits",
            "cachedInputUnits",
            "outputUnits",
            "usageSource",
            "unitKind",
        ] {
            assert!(!gaps.contains(&json!(field)));
        }
        assert!(gaps.contains(&json!("reasoningUnits")));
        current["turns"] = json!(mark_timed_out_turns(&current["turns"]));
        let result = finish(&dir, &current, "timeout", &json!({ "error": "cut off" })).unwrap();
        assert_eq!(result["tokens"]["inputTokens"], 17);
        assert_eq!(result["turns"][0]["compactions"], 2);
        assert_eq!(result["turns"][0]["toolRouterFailures"], 3);
        assert_eq!(result["turns"][0]["timeLimitWarning"], true);
        assert_eq!(result["turns"][0]["cachedInputUnits"], 8);
        assert_eq!(result["turns"][0]["endReason"], "timed_out");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn acceptance_is_durable_idempotent_and_requires_a_terminal_job() {
        let root = std::env::temp_dir().join(format!(
            "gateway-accept-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let jobs = root.join("jobs");
        let dir = jobs.join("done");
        fs::create_dir_all(&dir).unwrap();
        let cfg = Config {
            root: Some(root.clone()),
            jobs_dir: Some(jobs.clone()),
            home: root.clone(),
            roles_dir: root.clone(),
            codex_bin: root.join("unused"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: false,
        };
        let original = json!({ "key": "done", "status": "suspect", "threadId": "thread-1",
            "result": { "text": "What task?" }, "turns": [{ "turnId": "turn-1" }] });
        fs::write(dir.join("final.json"), pretty(&original)).unwrap();
        let first = accept(&cfg, "done").unwrap();
        assert!(first["acceptedAt"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(first["result"], original["result"]);
        assert_eq!(first["threadId"], original["threadId"]);
        assert_eq!(first["turns"], original["turns"]);
        let restarted = cfg.clone();
        assert_eq!(accept(&restarted, "done").unwrap(), first);
        assert_eq!(read_stored(&dir.join("final.json")).unwrap(), original);

        let pending = jobs.join("pending");
        fs::create_dir_all(&pending).unwrap();
        fs::write(
            pending.join("job.json"),
            pretty(&json!({ "key": "pending", "status": "queued", "createdAt": iso() })),
        )
        .unwrap();
        assert!(accept(&cfg, "pending").is_err());
        assert!(!pending.join("accepted.json").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn suspect_resume_retains_linkage_and_explicit_retention_is_honored() {
        let root = std::env::temp_dir().join(format!(
            "gateway-resume-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let jobs = root.join("jobs");
        let predecessor = jobs.join("previous");
        fs::create_dir_all(&predecessor).unwrap();
        let cfg = Config {
            root: None,
            jobs_dir: Some(jobs.clone()),
            home: root.clone(),
            roles_dir: root.clone(),
            codex_bin: root.join("unused"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: true,
        };
        let role = json!({ "name": "worker", "mode": "work", "kind": "text",
            "model": "model", "effort": "medium", "sandbox": "read-only" });
        fs::write(
            predecessor.join("final.json"),
            pretty(&json!({
                "key": "previous", "status": "suspect", "mode": "work", "keepThread": true,
                "threadId": "thread-1", "account": "account-1", "result": { "text": "What?" },
                "executionSettings": { "role": role, "credits": false, "paid": false, "keepThread": true }
            })),
        )
        .unwrap();
        fs::write(
            predecessor.join("accepted.json"),
            pretty(&json!({ "acceptedAt": iso() })),
        )
        .unwrap();
        let request = |key: &str, resume: Option<&str>, keep_thread: Option<bool>| Request {
            key: key.into(),
            role: role.clone(),
            prompt: "Continue the task".into(),
            images: vec![],
            credits: false,
            paid: false,
            resume: resume.map(String::from),
            keep_thread,
            fingerprint: None,
        };
        let (continued, created) =
            submit(&cfg, &request("next", Some("previous"), None), false).unwrap();
        assert!(created);
        assert_eq!(continued["resumedFrom"], "previous");
        assert_eq!(continued["keepThread"], true);
        assert!(continued["acceptedAt"].is_null());
        let stored = read_stored(&jobs.join("next").join("request.json")).unwrap();
        assert_eq!(stored["resume"]["threadId"], "thread-1");
        assert_eq!(stored["resume"]["account"], "account-1");
        let mut inherited = request("inherited", Some("previous"), None);
        inherited.role = json!({ "model": null, "effort": "high" });
        let (continued, _) = submit(&cfg, &inherited, false).unwrap();
        assert_eq!(continued["model"], "model");
        assert_eq!(continued["effort"], "high");
        assert_eq!(continued["role"], "worker");
        let settings = job_settings(&cfg, "inherited").unwrap();
        assert_eq!(settings["role"]["sandbox"], "read-only");
        assert_eq!(settings["role"]["effort"], "high");
        assert_eq!(settings["credits"], false);
        assert_eq!(settings["keepThread"], true);
        inherited.role = Value::Null;
        inherited.key = "all-inherited".into();
        let (all_inherited, _) = submit(&cfg, &inherited, false).unwrap();
        assert_eq!(all_inherited["model"], "model");
        assert_eq!(all_inherited["effort"], "medium");
        let mut invalid = read_stored(&predecessor.join("final.json")).unwrap();
        invalid["account"] = Value::Null;
        fs::write(predecessor.join("final.json"), pretty(&invalid)).unwrap();
        assert!(submit(
            &cfg,
            &request("missing-account", Some("previous"), None),
            false
        )
        .is_err());
        invalid["account"] = json!("account-1");
        invalid["status"] = json!("timeout");
        fs::write(predecessor.join("final.json"), pretty(&invalid)).unwrap();
        let (continued, _) =
            submit(&cfg, &request("timed-out", Some("previous"), None), false).unwrap();
        assert_eq!(continued["resumedFrom"], "previous");
        let resumed = read_stored(&jobs.join("timed-out/request.json")).unwrap();
        assert_eq!(resumed["resume"]["account"], "account-1");
        invalid["account"] = Value::Null;
        fs::write(predecessor.join("final.json"), pretty(&invalid)).unwrap();
        assert!(submit(
            &cfg,
            &request("timeout-no-account", Some("previous"), None),
            false
        )
        .is_err());
        invalid["account"] = json!("account-1");
        for status in ["failed", "cancelled"] {
            invalid["status"] = json!(status);
            fs::write(predecessor.join("final.json"), pretty(&invalid)).unwrap();
            let error = submit(&cfg, &request(status, Some("previous"), None), false).unwrap_err();
            assert!(error.0.contains(status), "{}", error.0);
        }
        let (ephemeral, _) = submit(&cfg, &request("ephemeral", None, None), false).unwrap();
        assert_eq!(ephemeral["keepThread"], false);
        let mut finished_ephemeral = ephemeral.clone();
        finished_ephemeral["status"] = json!("succeeded");
        fs::write(
            jobs.join("ephemeral/final.json"),
            pretty(&finished_ephemeral),
        )
        .unwrap();
        let refusal = submit(
            &cfg,
            &request("resume-ephemeral", Some("ephemeral"), None),
            false,
        )
        .unwrap_err();
        assert!(refusal
            .0
            .contains("Start the first job with --keep-thread to continue it later."));
        let (kept, _) = submit(&cfg, &request("kept", None, Some(true)), false).unwrap();
        assert_eq!(kept["keepThread"], true);
        assert!(submit(&cfg, &request("bad", Some("previous"), Some(false)), false).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn work_prompt_uses_the_effective_limit_for_new_and_resumed_calls() {
        assert_eq!(
            work_prompt("task\n", true, 3_600_000),
            "task\n\nThis call is cut off without an answer after 60 minutes."
        );
        assert_eq!(
            work_prompt("follow-up", true, 1_500_000),
            "follow-up\n\nThis call is cut off without an answer after 25 minutes."
        );
        assert_eq!(work_prompt("expert task", false, 3_600_000), "expert task");
    }
}

fn status_of(job: &Value) -> &str {
    job.get("status").and_then(Value::as_str).unwrap_or("")
}

/// An expert has no access to files, so the caller sends the text it must read inside the prompt.
pub fn compose_prompt(prompt: &str, attachments: &[(String, Vec<u8>)]) -> Result<String> {
    let mut parts = vec![prompt.trim_end().to_string()];
    for (name, bytes) in attachments {
        if bytes.contains(&0) {
            return fail(format!("Attachment {name} is not a text file."));
        }
        let text = String::from_utf8_lossy(bytes);
        parts.push(format!(
            "<attachment path=\"{name}\">\n{}\n</attachment>",
            text.trim_end()
        ));
    }
    Ok(parts.join("\n\n") + "\n")
}

fn work_prompt(prompt: &str, work: bool, timeout_ms: u64) -> String {
    if work {
        format!(
            "{}\n\nThis call is cut off without an answer after {} minutes.",
            prompt.trim_end(),
            timeout_ms as f64 / 60_000.0
        )
    } else {
        prompt.to_string()
    }
}

pub fn job_dir(cfg: &Config, key: &str) -> Result<PathBuf> {
    let Some(jobs) = &cfg.jobs_dir else {
        return fail("Run the gateway inside a Git repository, or pass --root <dir>.");
    };
    if !crate::util::is_key(key) {
        return fail("--key is 1-96 characters: A-Z a-z 0-9 . _ -");
    }
    Ok(jobs.join(key))
}

/// A job holds prompts, answers and the log of Codex. It must never reach Git, so Git has to say that the folder
/// of the jobs is ignored as a folder.
pub fn ensure_ignored(cfg: &Config) -> Result<()> {
    let root = cfg.root.as_ref().expect("root");
    let status = command_without_window("git")
        .arg("-C")
        .arg(root)
        .env("GIT_LITERAL_PATHSPECS", "0")
        .args(["check-ignore", "-q", "--", ".agent-tmp/gateway/"])
        .status();
    match status.ok().and_then(|s| s.code()) {
        Some(0) => Ok(()),
        Some(1) => fail(format!("{} does not ignore .agent-tmp/. Add \".agent-tmp/\" to its .gitignore before calling the gateway.", root.display())),
        _ => fail(format!("Git could not check the ignore rules of {}; the gateway works only inside a Git repository.", root.display())),
    }
}

/// The job as it ended, once it has, and as its worker wrote it last until then.
pub fn read_job(dir: &Path) -> Option<Value> {
    let mut job =
        read_stored(&dir.join("final.json")).or_else(|| read_stored(&dir.join("job.json")))?;
    job["acceptedAt"] = read_stored(&dir.join("accepted.json"))
        .and_then(|record| record.get("acceptedAt").cloned())
        .unwrap_or(Value::Null);
    if let Some(outcome) = read_stored(&dir.join("thread-deletion.json")) {
        if outcome["threadId"] == job["threadId"] && job["threadId"].is_string() {
            job["threadDeleted"] = outcome["threadDeleted"].clone();
            job["threadDeleteReason"] = outcome["threadDeleteReason"].clone();
        }
    }
    Some(job)
}

/// Attach the housekeeping outcome without changing the terminal result or acceptance.
pub fn record_thread_deletion(
    dir: &Path,
    thread_id: &str,
    deleted: bool,
    reason: &str,
) -> Result<()> {
    let found =
        read_job(dir).ok_or_else(|| GatewayError("The writer job is unavailable.".into()))?;
    if found["threadId"].as_str() != Some(thread_id) || found["keepThread"] != true {
        return fail("The writer job does not own this retained thread.");
    }
    let outcome = json!({
        "threadId": thread_id, "threadDeleted": deleted,
        "threadDeleteReason": if deleted { Value::Null } else { json!(reason) }
    });
    write_json_atomic(&dir.join("thread-deletion.json"), &outcome)?;
    // These are best-effort mirrors. The sidecar is authoritative if a worker is
    // concurrently finishing or a job has already been reclaimed.
    for name in ["final.json", "job.json"] {
        let path = dir.join(name);
        if let Some(mut stored) = read_stored(&path) {
            if stored["threadId"].as_str() == Some(thread_id) && stored["keepThread"] == true {
                stored["threadDeleted"] = outcome["threadDeleted"].clone();
                stored["threadDeleteReason"] = outcome["threadDeleteReason"].clone();
                let _ = write_json_atomic(&path, &stored);
            }
        }
    }
    Ok(())
}

fn write_job(dir: &Path, job: &Value) -> Result<Value> {
    write_json_atomic(&dir.join("job.json"), job)?;
    Ok(job.clone())
}

// Repository jobs alone are indexed: standalone server tenants share the Zodchi home and must not
// expose one another's jobs. The hashes make both the key and folder safe as file names.
fn index_jobs_path(jobs: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(jobs).or_else(|_| std::path::absolute(jobs))
}

fn index_file(cfg: &Config, key: &str) -> Option<PathBuf> {
    if cfg.standalone {
        return None;
    }
    let jobs = index_jobs_path(cfg.jobs_dir.as_ref()?).ok()?;
    Some(
        cfg.home
            .join("job-index")
            .join(sha256_hex(key.as_bytes()))
            .join(format!(
                "{}.json",
                sha256_hex(jobs.to_string_lossy().as_bytes())
            )),
    )
}

fn index_job(cfg: &Config, key: &str, created_at: &Value) {
    let Some(file) = index_file(cfg, key) else {
        return;
    };
    let (Some(root), Some(jobs), Some(parent)) = (&cfg.root, &cfg.jobs_dir, file.parent()) else {
        return;
    };
    let (Ok(root), Ok(jobs)) = (std::path::absolute(root), index_jobs_path(jobs)) else {
        return;
    };
    if fs::create_dir_all(parent).is_ok() {
        let _ = write_json_atomic(
            &file,
            &json!({ "key": key, "jobsDir": jobs, "root": root, "createdAt": created_at }),
        );
    }
}

fn other_job_root(cfg: &Config, key: &str) -> Option<PathBuf> {
    if cfg.standalone {
        return None;
    }
    let entries = fs::read_dir(cfg.home.join("job-index").join(sha256_hex(key.as_bytes()))).ok()?;
    let current = cfg
        .jobs_dir
        .as_ref()
        .and_then(|dir| index_jobs_path(dir).ok());
    let mut found = None;
    for entry in entries.flatten() {
        let Some(record) = read_stored(&entry.path()) else {
            continue;
        };
        if record["key"].as_str() != Some(key) {
            continue;
        }
        let (Some(jobs), Some(root)) = (record["jobsDir"].as_str(), record["root"].as_str()) else {
            continue;
        };
        let jobs = PathBuf::from(jobs);
        if !jobs.is_absolute() || !Path::new(root).is_absolute() {
            continue;
        }
        let dir = jobs.join(key);
        let absent = ["final.json", "job.json"].iter().all(|name| {
            fs::metadata(dir.join(name)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        });
        if absent {
            let _ = fs::remove_file(entry.path());
        } else if current.as_ref() != Some(&jobs)
            && read_job(&dir).is_some_and(|job| job["key"].as_str() == Some(key))
            && found.is_none()
        {
            found = Some(PathBuf::from(root));
        }
    }
    found
}

/// A job ends once: the first final.json stands, and whoever comes later gets that one. job.json follows it, and
/// only from what final.json holds.
fn finish(dir: &Path, job: &Value, status: &str, fields: &Value) -> Result<Value> {
    let mut ended = merge(job, &json!({ "status": status, "finishedAt": iso() }));
    ended = merge(&ended, fields);
    let file = dir.join("final.json");
    publish(&file, &pretty(&ended))?;
    let Some(last) = read_stored(&file) else {
        return fail(format!(
            "{} could not be read back after it was written.",
            file.display()
        ));
    };
    let _ = write_job(dir, &last);
    Ok(last)
}

struct WorkerLock {
    pid: Option<i64>,
    start: Option<String>,
    none: bool,
    beat_at: i128,
}

/// worker.lock belongs to the one worker of a job: its pid and start, touched for as long as it lives.
/// `none` marks the lock of a job that no worker came for.
fn worker_of(dir: &Path) -> Option<WorkerLock> {
    let file = dir.join("worker.lock");
    let text = match fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        // A lock that cannot be read at this moment decides nothing.
        Err(_) => {
            return Some(WorkerLock {
                pid: None,
                start: None,
                none: false,
                beat_at: now_ms(),
            })
        }
    };
    let beat_at = fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i128)
        .unwrap_or_else(now_ms);
    let owner: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Some(WorkerLock {
        pid: owner.get("pid").and_then(Value::as_i64),
        start: owner.get("start").and_then(|s| {
            s.as_str()
                .map(String::from)
                .or_else(|| s.as_i64().map(|n| n.to_string()))
        }),
        none: owner.get("none") == Some(&json!(true)),
        beat_at,
    })
}

/// A job whose worker is gone gets its honest final status. Nothing is decided about a job while its worker or its
/// Codex may still be alive.
fn settle(dir: &Path, job: Option<Value>) -> Result<Option<Value>> {
    let Some(job) = job else { return Ok(None) };
    if is_terminal(status_of(&job)) {
        return Ok(Some(job));
    }
    let Some(worker) = worker_of(dir) else {
        let created = job
            .get("createdAt")
            .and_then(Value::as_str)
            .and_then(parse_iso_ms)
            .unwrap_or_else(now_ms);
        if now_ms() - created <= WORKER_START_MS {
            return Ok(Some(job));
        }
        // No worker has come for the job. Taking the lock of the worker makes sure that none will.
        if !publish(&dir.join("worker.lock"), "{\"none\":true}").unwrap_or(false) {
            return Ok(Some(job));
        }
        return finish(
            dir,
            &job,
            "failed",
            &json!({ "error": format!("No worker started for the job; {UNSPENT}") }),
        )
        .map(Some);
    };
    if worker.none {
        return finish(
            dir,
            &job,
            "failed",
            &json!({ "error": format!("No worker started for the job; {UNSPENT}") }),
        )
        .map(Some);
    }
    if worker.pid.is_some_and(|p| p > 0 && alive(p as u32)) && now_ms() - worker.beat_at < STALE_MS
    {
        return Ok(Some(job));
    }
    // A silent worker may be frozen and not dead: it is stopped for certain before its place is given away.
    if !gone(stop_process(
        worker.pid.unwrap_or(0),
        worker.start.as_deref(),
    )) {
        return Ok(Some(job));
    }
    let last = read_job(dir).unwrap_or(job);
    if is_terminal(status_of(&last)) {
        return Ok(Some(last));
    }
    let child = last["codexPid"]
        .as_i64()
        .map(|pid| (pid, last["codexStart"].as_str()))
        .or_else(|| {
            last["providerPid"]
                .as_i64()
                .map(|pid| (pid, last["providerStart"].as_str()))
        });
    if let Some((pid, start)) = child {
        if !gone(stop_process(pid, start)) {
            return Ok(Some(last));
        }
    } else if last.get("codexSpawnAt").is_some_and(|v| !v.is_null()) {
        // The worker set out to create Codex and did not write what came of it: a Codex nobody can name may live.
        return Ok(Some(last));
    }
    if last.get("turnRequestedAt").is_none_or(Value::is_null) {
        return finish(
            dir,
            &last,
            "failed",
            &json!({ "error": format!("The worker stopped before the model call; {UNSPENT}") }),
        )
        .map(Some);
    }
    // The turn may have run and used the subscription: it is never rerun silently.
    finish(dir, &last, "unknown", &json!({ "error": "The worker stopped after it set out to ask for the model turn; whether the turn ran is unknown." })).map(Some)
}

pub fn job(cfg: &Config, key: &str) -> Result<Value> {
    let dir = job_dir(cfg, key)?;
    match settle(&dir, read_job(&dir))? {
        Some(found) => Ok(found),
        None => match other_job_root(cfg, key) {
            Some(root) => fail(format!("No job {key} in this repository. Job {key} was submitted in {}; run the command there or with --root <dir>.", root.display())),
            None => fail(format!(
                "No job {key} in {}.",
                cfg.jobs_dir.as_ref().unwrap().display()
            )),
        },
    }
}

/// Accept a terminal job: `accept(cfg: &Config, key: &str) -> Result<Value>`.
/// Acceptance is durable and idempotent, and leaves the final result and conversation intact.
pub fn accept(cfg: &Config, key: &str) -> Result<Value> {
    let found = job(cfg, key)?;
    if !is_terminal(status_of(&found)) {
        return fail(format!("Job {key} is not terminal and cannot be accepted."));
    }
    let dir = job_dir(cfg, key)?;
    publish(
        &dir.join("accepted.json"),
        &pretty(&json!({ "acceptedAt": iso() })),
    )?;
    job(cfg, key)
}

/// Return the settings stored for a job: `job_settings(cfg: &Config, key: &str) -> Result<Value>`.
/// The object contains the resolved `role`, `credits`, `paid`, and `keepThread` values.
pub fn job_settings(cfg: &Config, key: &str) -> Result<Value> {
    let found = job(cfg, key)?;
    if let Some(settings) = found.get("executionSettings").filter(|s| s.is_object()) {
        return Ok(settings.clone());
    }
    let dir = job_dir(cfg, key)?;
    let request = read_stored(&dir.join("request.json"))
        .ok_or_else(|| GatewayError(format!("Job {key} has no stored execution settings.")))?;
    if !request.get("role").is_some_and(Value::is_object) {
        return fail(format!("Job {key} has no stored role."));
    }
    Ok(
        json!({ "role": request["role"], "credits": request["credits"],
        "paid": request["paid"], "keepThread": request["keepThread"] }),
    )
}

fn all_job_dirs(cfg: &Config) -> Vec<PathBuf> {
    let Some(jobs) = &cfg.jobs_dir else {
        return vec![];
    };
    let Ok(entries) = fs::read_dir(jobs) else {
        return vec![];
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .collect()
}

type PendingResponses = BTreeMap<(String, u64), String>;

// Flow has already synced each intent before dispatching its key. A later receipt
// resolves that attempt. A retry intent resolves the prior, pre-turn failure.
fn observe_flow_event(pending: &mut PendingResponses, event: &Value) -> Option<()> {
    if !event.is_object() {
        return None;
    }
    let kind = event["kind"].as_str()?;
    if kind == "closed" {
        pending.clear();
    } else if kind == "rerun" {
        let step = event["step"].as_str()?;
        pending.retain(|(name, _), _| name != step);
    } else if kind == "intent"
        && (event["executor"] == "local-gateway"
            || (event["executor"].is_null()
                && matches!(event["effect"].as_str(), Some("expert job" | "acceptor"))))
    {
        let step = event["step"].as_str()?;
        let attempt = event["attempt"].as_u64()?;
        let key = event["key"]
            .as_str()
            .filter(|key| crate::util::is_key(key))?;
        let call = (step.to_owned(), attempt);
        if pending
            .get(&call)
            .is_some_and(|previous| previous != key && event["after"]["key"] != previous.as_str())
        {
            return None;
        }
        pending.insert(call, key.to_owned());
    } else if matches!(kind, "done" | "safety blocked" | "stop") {
        let observed = kind != "stop"
            || event["stoppedAt"].as_str().is_some_and(|at| {
                (at.starts_with("gateway ") && !at.starts_with("gateway unknown"))
                    || at.starts_with("invalid answer at ")
            });
        if observed {
            if let (Some(step), Some(attempt)) = (event["step"].as_str(), event["attempt"].as_u64())
            {
                let call = (step.to_owned(), attempt);
                if event["key"].is_null()
                    || pending
                        .get(&call)
                        .is_some_and(|key| event["key"] == key.as_str())
                {
                    pending.remove(&call);
                }
            }
        }
    }
    Some(())
}

/// Flow cleanup uses the same receipt rules before removing run-owned evidence.
pub fn has_unobserved_flow_responses(events: &[Value]) -> bool {
    let mut pending = PendingResponses::new();
    events
        .iter()
        .any(|event| observe_flow_event(&mut pending, event).is_none())
        || !pending.is_empty()
}

fn ordinary_metadata(path: &Path) -> io::Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    };
    #[cfg(not(windows))]
    let linked = meta.file_type().is_symlink();
    if linked {
        return Err(io::Error::other("linked gateway or Flow state"));
    }
    Ok(meta)
}

const MAX_SWEEP_JOURNAL: u64 = 16 * 1024 * 1024;

fn pending_flow_keys(flows: &Path, id: &str) -> Option<BTreeSet<String>> {
    let dir = flows.join(id);
    for path in [flows, dir.as_path()] {
        match ordinary_metadata(path) {
            Ok(meta) if meta.is_dir() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(BTreeSet::new()),
            _ => return None,
        }
    }
    let path = dir.join("events.jsonl");
    let meta = ordinary_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SWEEP_JOURNAL {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .ok()?;
    let mut reader = BufReader::new((&file).take(MAX_SWEEP_JOURNAL + 1));
    let mut remaining = MAX_SWEEP_JOURNAL;
    let mut pending = PendingResponses::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = reader.read_until(b'\n', &mut line).ok()?;
        if size == 0 {
            break;
        }
        remaining = remaining.checked_sub(size as u64)?;
        if line.last() != Some(&b'\n') {
            return None; // A concurrent append or a cut record decides nothing.
        }
        if !line.iter().all(u8::is_ascii_whitespace) {
            observe_flow_event(&mut pending, &serde_json::from_slice(&line).ok()?)?;
        }
    }
    // A complete line can be visible before the writer's sync_all(). Make the
    // observed prefix durable before letting a concurrent submit reclaim a job.
    file.sync_all().ok()?;
    Some(pending.into_values().collect())
}

struct FlowRetention {
    flows: PathBuf,
    home_hash: String,
    runs: HashMap<String, Option<BTreeSet<String>>>,
}

impl FlowRetention {
    fn local(cfg: &Config) -> Option<Self> {
        // A server tenant has no local repository/context and never consults
        // operator journals on behalf of a caller-supplied key.
        cfg.root.as_ref()?;
        let home = fs::canonicalize(&cfg.home).unwrap_or_else(|_| cfg.home.clone());
        Some(Self {
            flows: home.join("flows"),
            home_hash: sha256_hex(home.as_os_str().as_encoded_bytes()),
            runs: HashMap::new(),
        })
    }

    fn protects(&mut self, key: &str) -> bool {
        let Some(suffix) = key.strip_prefix("flow-") else {
            return false;
        };
        // Run ids and step slugs can both contain hyphens. Probe only possible
        // owning directories, and require the exact job key in a readable journal.
        suffix
            .match_indices('-')
            .filter(|&(end, _)| end <= 64 && end > 0 && end + 1 < suffix.len())
            .any(|(end, _)| {
                let id = &suffix[..end];
                if !id.as_bytes()[0].is_ascii_alphanumeric() {
                    return false;
                }
                self.runs
                    .entry(id.to_owned())
                    .or_insert_with(|| pending_flow_keys(&self.flows, id))
                    .as_ref()
                    .is_none_or(|keys| keys.contains(key))
            })
    }
}

/// Reclaim terminal jobs past the ordinary retention window. Unaccepted retained work and Flow's exact
/// outstanding keys stay readable until their disposition is recorded.
#[doc(hidden)]
pub fn sweep_at(cfg: &Config, now: i128) {
    let mut flow = FlowRetention::local(cfg);
    let cutoff = now.saturating_sub(RETENTION_MS);
    for dir in all_job_dirs(cfg) {
        let Some(key) = dir
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|key| crate::util::is_key(key))
        else {
            continue;
        };
        if !ordinary_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        let final_path = dir.join("final.json");
        let found = match ordinary_metadata(&final_path) {
            Ok(meta) if meta.is_file() => read_stored(&final_path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let path = dir.join("job.json");
                ordinary_metadata(&path)
                    .ok()
                    .filter(|meta| meta.is_file())
                    .and_then(|_| read_stored(&path))
            }
            _ => None,
        };
        let Some(found) = found else { continue };
        let finished = found["finishedAt"].as_str().and_then(parse_iso_ms);
        if found["key"] != key
            || !is_terminal(status_of(&found))
            || finished.is_none_or(|at| at >= cutoff)
        {
            continue;
        }
        if found["mode"] == "work"
            && found["keepThread"] == true
            && read_stored(&dir.join("accepted.json"))
                .and_then(|record| {
                    record
                        .get("acceptedAt")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .is_none()
        {
            continue;
        }
        if flow.as_mut().is_some_and(|flow| {
            found["flowJournalHome"]
                .as_str()
                .is_some_and(|home| home != flow.home_hash.as_str())
                || flow.protects(key)
        }) {
            continue;
        }
        if fs::remove_dir_all(&dir).is_ok() {
            if let Some(file) = index_file(cfg, key) {
                let _ = fs::remove_file(file);
            }
        }
    }
}

/// What a caller asks for.
pub struct Request {
    pub key: String,
    /// On resume, null or omitted fields in this object inherit the predecessor's resolved role,
    /// including model and effort. For a new job this must be a complete resolved role.
    pub role: Value,
    pub prompt: String,
    pub images: Vec<Vec<u8>>,
    pub credits: bool,
    pub paid: bool,
    pub resume: Option<String>,
    /// The caller's word for this call; None leaves it to the role.
    pub keep_thread: Option<bool>,
    /// The caller's own fingerprint of the request (the server's hash of the client request). When set it replaces
    /// the hash of the resolved request as the idempotency check of the key; the CLI leaves it None.
    pub fingerprint: Option<String>,
}

/// Stores a job and starts its worker. Returns the job and whether it was created now.
pub fn submit(cfg: &Config, req: &Request, spawn_worker: bool) -> Result<(Value, bool)> {
    submit_for(cfg, req, spawn_worker, "codex")
}

fn retain_work_thread(work: bool, resume: bool, caller: Option<bool>, role: &Value) -> bool {
    work && (resume
        || caller.unwrap_or_else(|| {
            role.get("keepThread")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        }))
}

pub fn submit_for(
    cfg: &Config,
    req: &Request,
    spawn_worker: bool,
    provider: &str,
) -> Result<(Value, bool)> {
    let dir = job_dir(cfg, &req.key)?;
    let role_input = if let Some(predecessor) = &req.resume {
        // Replaying an existing key must not depend on the predecessor still being retained.
        let prior = read_stored(&dir.join("request.json")).filter(|stored| {
            stored["resume"]["key"].as_str() == Some(predecessor.as_str())
                && stored["role"].is_object()
        });
        let mut inherited = match prior {
            Some(stored) => stored["role"].clone(),
            None => job_settings(cfg, predecessor)?["role"].clone(),
        };
        if !req.role.is_null() && !req.role.is_object() {
            return fail("A resume role must be an object or null.");
        }
        if let (Some(target), Some(overrides)) = (inherited.as_object_mut(), req.role.as_object()) {
            for (key, value) in overrides {
                if !value.is_null() {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
        inherited
    } else {
        req.role.clone()
    };
    let role = check_role(&role_input)?;
    let kind = role
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_string();
    let mode = role
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let work = mode == "work";
    match provider {
        "codex" => {}
        "claude"
            if kind == "text"
                && mode == "expert"
                && !req.credits
                && !req.paid
                && req.resume.is_none()
                && req.keep_thread.is_none() =>
        {
            if role["effort"] == "ultra" || role["effort"] == "none" {
                return fail("Claude effort is low, medium, high, xhigh or max.");
            }
        }
        "claude" => {
            return fail("Claude gateway jobs use a text expert role on the local subscription.")
        }
        _ => return fail("--provider must be codex or claude."),
    }
    if cfg.standalone && cfg.root.is_some() && work {
        return fail("A local gateway context accepts expert roles. Work roles require an ignored Git job directory.");
    }
    if req.keep_thread.is_some() && !work {
        return fail("--keep-thread is for a work call; an expert call never keeps a thread.");
    }
    if req.keep_thread == Some(false) && req.resume.is_some() {
        return fail("--resume continues a kept thread, and the call that continues it keeps it too; drop --no-keep-thread.");
    }
    let keep = retain_work_thread(work, req.resume.is_some(), req.keep_thread, &role_input);
    if kind == "decisions" {
        if role.get("questions").is_none_or(Value::is_null) {
            return fail("A decisions call needs questions: --questions <file.json>, or the questions file of the role.");
        }
        if req.credits {
            return fail("--credits is for a call on the subscription. A decisions call is paid for by the OpenAI API key: --paid.");
        }
        if !req.paid {
            return fail("A decisions call is paid for by the OpenAI API key, not by the subscription. --paid lets it spend, once its owner named the sum.");
        }
    } else if req.paid {
        return fail("--paid is for a decisions call. This role runs on the subscription and takes nothing from the API key.");
    }
    if req.prompt.trim().is_empty() || req.prompt.len() > LIMIT_PROMPT {
        return fail(format!(
            "The prompt is empty or larger than {} KB with its attachments.",
            LIMIT_PROMPT / 1024
        ));
    }
    if req.images.len() > LIMIT_IMAGES {
        return fail(format!("At most {LIMIT_IMAGES} images."));
    }
    let mut inputs = Vec::new();
    for (index, bytes) in req.images.iter().enumerate() {
        let Some(ext) = image_type(bytes).filter(|_| bytes.len() <= LIMIT_IMAGE_BYTES) else {
            return fail(format!(
                "Image {}: PNG, JPEG or WebP up to 20 MB.",
                index + 1
            ));
        };
        inputs.push(json!({ "index": index, "ext": ext, "bytes": bytes.len(), "sha256": sha256_hex(bytes) }));
    }
    let mut resumed = Value::Null;
    if let Some(resume) = &req.resume {
        if !work {
            return fail(
                "--resume continues a work call; an expert call has no thread to continue.",
            );
        }
        let stored = fs::read_to_string(dir.join("request.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|r| r.get("resume").cloned());
        if stored
            .as_ref()
            .and_then(|s| s.get("key"))
            .and_then(Value::as_str)
            == Some(resume.as_str())
        {
            resumed = stored.unwrap();
        } else {
            let earlier = job(cfg, resume)?;
            if earlier.get("mode").and_then(Value::as_str) == Some("work")
                && earlier.get("keepThread") == Some(&json!(false))
            {
                return fail(format!("Job {resume} was ephemeral: Codex kept no thread of it, so there is nothing to continue; nothing was spent. \
Submit the earlier request again under a new key with --keep-thread, or make a new call under a new key and attach the previous answer. Start the first job with --keep-thread to continue it later."));
            }
            let thread = earlier
                .get("threadId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty());
            if earlier.get("mode").and_then(Value::as_str) != Some("work") || thread.is_none() {
                return fail(format!("Job {resume} has no Codex thread to continue."));
            }
            if !is_terminal(status_of(&earlier)) && status_of(&earlier) != "cancelled" {
                return fail(format!(
                    "Job {resume} is still {}; wait for it before continuing its thread.",
                    status_of(&earlier)
                ));
            }
            if !matches!(status_of(&earlier), "succeeded" | "suspect" | "timeout") {
                return fail(format!("Job {resume} ended with status {}; its thread is not eligible for continuation.", status_of(&earlier)));
            }
            if earlier
                .get("account")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .is_none()
            {
                return fail(format!(
                    "Job {resume} has no recorded account for its thread; nothing was spent."
                ));
            }
            // The thread lives in the Codex home of the account that ran the earlier job; the continuation goes there.
            resumed = json!({ "key": resume, "threadId": thread, "account": earlier.get("account").cloned().unwrap_or(Value::Null), "threadArchived": earlier.get("threadArchived").cloned().unwrap_or(Value::Null) });
        }
    }
    let mut request = Map::new();
    request.insert("role".into(), role.clone());
    request.insert("prompt".into(), json!(req.prompt));
    request.insert("images".into(), Value::Array(inputs.clone()));
    request.insert("credits".into(), json!(req.credits));
    request.insert("paid".into(), json!(req.paid));
    request.insert("resume".into(), resumed.clone());
    if work {
        request.insert("keepThread".into(), json!(keep));
    }
    if provider == "claude" {
        request.insert("provider".into(), json!(provider));
    }
    let request = Value::Object(request);
    let request_sha = req
        .fingerprint
        .clone()
        .unwrap_or_else(|| sha256_hex(request.to_string()));

    if !dir.exists() && !cfg.standalone {
        ensure_ignored(cfg)?;
    }
    fs::create_dir_all(cfg.jobs_dir.as_ref().unwrap())?;
    if let Err(error) = fs::create_dir(&dir) {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error.into());
        }
        let mut found = read_job(&dir);
        for _ in 0..40 {
            if found.is_some() {
                break;
            }
            pause(50);
            found = read_job(&dir);
        }
        let Some(found) = found else {
            return fail(format!(
                "The folder of job {} exists without a job; use a new key.",
                req.key
            ));
        };
        let stored = found
            .get("requestSha256")
            .and_then(Value::as_str)
            .unwrap_or("");
        // A job stored before the gateway asked whether to keep the thread has no `keepThread`; one stored before
        // the kinds of call existed has no `kind`. The same request repeated under its key is still that job.
        let older = found.get("keepThread").is_none();
        if older && work && req.keep_thread == Some(false) {
            return fail(format!("Key {} already belongs to a different request: a work job stored before --no-keep-thread existed keeps its thread. A new request needs a new key.", req.key));
        }
        let mut unasked = request.as_object().cloned().unwrap_or_default();
        // shift_remove keeps the order of the other fields, as the reference's omission does.
        unasked.shift_remove("keepThread");
        let before = || {
            let mut rest = unasked.clone();
            rest.shift_remove("paid");
            let mut role_before = role.as_object().cloned().unwrap_or_default();
            role_before.shift_remove("kind");
            rest.insert("role".into(), Value::Object(role_before));
            sha256_hex(Value::Object(rest).to_string())
        };
        // A caller's fingerprint is the whole check; the older forms of the hash are those of the CLI's jobs.
        let same = stored == request_sha
            || (req.fingerprint.is_none()
                && older
                && stored == sha256_hex(Value::Object(unasked.clone()).to_string()))
            || (req.fingerprint.is_none()
                && found.get("kind").is_none()
                && kind == "text"
                && stored == before());
        if !same {
            return fail(format!(
                "Key {} already belongs to a different request. A new request needs a new key.",
                req.key
            ));
        }
        return Ok((settle(&dir, Some(found))?.unwrap_or(Value::Null), false));
    }
    // The folder is this call's from here until job.json stands: if anything fails before that, the folder goes, so
    // the key stays free and a retry is a fresh submit (a folder without a job would hold the key for good).
    let made = (|| -> Result<Value> {
        fs::write(dir.join("request.json"), pretty(&request))?;
        for (index, bytes) in req.images.iter().enumerate() {
            let ext = inputs[index]["ext"].as_str().unwrap();
            fs::write(dir.join(format!("in-{index}.{ext}")), bytes)?;
        }
        if let Some(predecessor) = &req.resume {
            // Older jobs have no recovery receipt. Walk their retained requests to the
            // beginning of the conversation, or to the first newer recovery receipt.
            let mut next = Some(predecessor.to_string());
            let mut visited = BTreeSet::new();
            let mut original = None;
            while let Some(key) = next {
                if !visited.insert(key.clone()) {
                    break;
                }
                let previous_dir = job_dir(cfg, &key)?;
                if let Some(saved) = read_stored(&previous_dir.join("recovery.json")) {
                    original = Some((previous_dir, saved, true));
                    break;
                }
                let Some(previous) = read_stored(&previous_dir.join("request.json")) else {
                    break;
                };
                next = previous["resume"]["key"].as_str().map(str::to_owned);
                original = Some((previous_dir, previous, false));
            }
            if let Some((previous_dir, source, saved)) = original {
                if let Some(prompt) = source["prompt"].as_str() {
                    let mut images = Vec::new();
                    if let Some(items) = source["images"].as_array() {
                        for (index, item) in items.iter().enumerate() {
                            let ext = item["ext"].as_str().unwrap_or("png");
                            let old_index = item["index"].as_u64().unwrap_or(index as u64);
                            let prefix = if saved { "recovery" } else { "in" };
                            let name = format!("recovery-{index}.{ext}");
                            fs::copy(
                                previous_dir.join(format!("{prefix}-{old_index}.{ext}")),
                                dir.join(&name),
                            )?;
                            images.push(json!({ "index": index, "ext": ext }));
                        }
                    }
                    fs::write(
                        dir.join("recovery.json"),
                        pretty(&json!({ "prompt": prompt, "images": images })),
                    )?;
                }
            }
        }
        let timeout_ms = role
            .get("timeoutMin")
            .and_then(Value::as_f64)
            .unwrap_or(30.0)
            * 60_000.0;
        // `receiptEvidenceGaps` names receipt fields that have not been observed.
        let mut job = json!({
            "key": req.key, "role": role["name"], "kind": kind, "mode": mode, "model": role["model"], "effort": role["effort"],
            "status": "queued", "requestSha256": request_sha, "timeoutMs": crate::role::js_number(timeout_ms),
            "writes": work && role.get("sandbox").and_then(Value::as_str) == Some("workspace-write"),
            "dir": dir.display().to_string(), "root": cfg.root.as_ref().map(|r| r.display().to_string()), "workerPid": null,
            "codexSpawnAt": null, "codexPid": null, "codexStart": null, "account": null, "accountsSkipped": [],
            "error": null, "resetsAt": null, "tokens": null, "result": null, "actions": null,
            "credits": { "allowed": req.credits, "limitUsedUp": null, "balanceBefore": null, "balanceAfter": null }, "paid": req.paid,
            "keepThread": keep, "threadId": null, "resumedFrom": resumed.get("key").cloned().unwrap_or(Value::Null), "servers": null, "acceptedAt": null, "turns": [], "compactionRecovery": null,
            "executionSettings": { "role": role, "credits": req.credits, "paid": req.paid, "keepThread": keep },
            "receiptEvidenceGaps": ["model", "actualEffort", "elapsedMs", "requestCount", "inputUnits", "cachedInputUnits", "outputUnits", "reasoningUnits", "usageSource", "unitKind", "compactions", "toolRouterFailures"],
            "createdAt": iso(), "startedAt": null, "turnRequestedAt": null, "turnStartedAt": null, "finishedAt": null,
        });
        if req.key.starts_with("flow-") {
            if let Some(mut flow) = FlowRetention::local(cfg) {
                if flow.protects(&req.key) {
                    job["flowJournalHome"] = json!(flow.home_hash);
                }
            }
        }
        if provider == "claude" {
            job["provider"] = json!(provider);
        }
        write_job(&dir, &job)
    })();
    let job = match made {
        Ok(job) => job,
        Err(error) => {
            let _ = fs::remove_dir_all(&dir);
            return Err(error);
        }
    };
    index_job(cfg, &req.key, &job["createdAt"]);
    sweep_at(cfg, now_ms());
    if spawn_worker {
        spawn_detached_worker(cfg, &req.key, &kind)?;
    }
    Ok((read_job(&dir).unwrap_or(job), true))
}

/// The worker outlives the command that submitted the job, so a caller's timeout never interrupts a model call.
fn spawn_detached_worker(cfg: &Config, key: &str, kind: &str) -> Result<()> {
    let scope = if cfg.standalone {
        "--context"
    } else {
        "--root"
    };
    let args: Vec<std::ffi::OsString> = vec![
        "work".into(),
        scope.into(),
        cfg.root.as_ref().unwrap().into(),
        "--key".into(),
        key.into(),
    ];
    // The API key reaches only the worker of a decisions job. The short-lived CLI does not wait for its worker.
    spawn_detached(&args, kind == "decisions").map(drop)
}

/// Windows creation flags of a worker: no console, its own process group, and out of the job object of the caller.
/// The shell of an agent runs inside a job object that ends its children when the shell ends; a worker that stays in
/// it dies with the shell, and the job it was running ends as `unknown`.
#[cfg(any(windows, test))]
pub const WORKER_FLAGS: u32 = 0x0000_0008 /* DETACHED_PROCESS */ | 0x0000_0200 /* CREATE_NEW_PROCESS_GROUP */ | WORKER_BREAKAWAY;
/// CREATE_BREAKAWAY_FROM_JOB: the child leaves the job object of its parent when that job allows it.
#[cfg(any(windows, test))]
pub const WORKER_BREAKAWAY: u32 = 0x0100_0000;

pub const FLOW_WINDOWS_DETACH_REFUSED: &str =
    "Windows did not allow the Flow worker to leave the caller's job object. Resume this run in the foreground or in another terminal.";

#[cfg(any(windows, test))]
fn spawn_windows_worker<T>(
    lifetime: WorkerLifetime,
    mut spawn: impl FnMut(u32) -> std::io::Result<T>,
) -> Result<T> {
    if matches!(lifetime, WorkerLifetime::HostOwned) {
        return Ok(spawn(WORKER_FLAGS & !WORKER_BREAKAWAY)?);
    }
    match spawn(WORKER_FLAGS) {
        Err(e) if e.raw_os_error() == Some(5) => match lifetime {
            WorkerLifetime::AllowJobFallback => Ok(spawn(WORKER_FLAGS & !WORKER_BREAKAWAY)?),
            WorkerLifetime::CallerIndependent => fail(FLOW_WINDOWS_DETACH_REFUSED),
            WorkerLifetime::HostOwned => unreachable!(),
        },
        result => Ok(result?),
    }
}
/// Temporarily prevent the caller's standard handles from being inherited as extra handles.
#[cfg(windows)]
struct StandardHandleInheritance(Vec<(*mut std::ffi::c_void, u32)>);

#[cfg(windows)]
impl StandardHandleInheritance {
    fn clear() -> std::io::Result<Self> {
        use std::ffi::c_void;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(which: u32) -> *mut c_void;
            fn GetHandleInformation(handle: *mut c_void, flags: *mut u32) -> i32;
            fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
        }
        let mut guard = Self(Vec::new());
        for which in [-10_i32, -11, -12] {
            // SAFETY: the handle belongs to this process and only its inheritance flag is changed.
            unsafe {
                let handle = GetStdHandle(which as u32);
                if handle.is_null()
                    || handle as isize == -1
                    || guard.0.iter().any(|(h, _)| *h == handle)
                {
                    continue;
                }
                let mut flags = 0;
                if GetHandleInformation(handle, &mut flags) == 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() == Some(6) {
                        continue;
                    }
                    return Err(error);
                }
                if flags & 1 != 0 {
                    if SetHandleInformation(handle, 1, 0) == 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    guard.0.push((handle, flags));
                }
            }
        }
        Ok(guard)
    }
}

#[cfg(windows)]
impl Drop for StandardHandleInheritance {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
        }
        for &(handle, flags) in &self.0 {
            // SAFETY: these are the process-owned handles changed by clear.
            unsafe {
                SetHandleInformation(handle, 1, flags & 1);
            }
        }
    }
}
/// Starts this program again with `args`, detached from the caller (its own session or process group, no console, no
/// stdio, out of the caller's job object on Windows). The OpenAI API key of the caller's environment reaches it only
/// with `keep_api_key`. A long-lived caller waits on the returned child (on a thread of its own) so that a finished
/// worker does not stay behind as a zombie.
pub fn spawn_detached(
    args: &[std::ffi::OsString],
    keep_api_key: bool,
) -> Result<std::process::Child> {
    start_detached(args, keep_api_key, WorkerLifetime::AllowJobFallback)
}

enum WorkerLifetime {
    CallerIndependent,
    AllowJobFallback,
    HostOwned,
}

/// Set once in a detached Flow worker: the workers it starts itself (a wave's packages) may stay in its job object.
static IN_FLOW_WORKER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Marks this process as a detached Flow worker. Its own breakaway already left the caller's job object as far as
/// Windows allowed; a job further out that forbids breakaway (a hosted CI runner nests one around the step's job)
/// still holds it, and refuses a second breakaway with ERROR_ACCESS_DENIED. A worker it starts then stays in that
/// job, which lives at least as long as this worker does.
pub fn mark_flow_worker() {
    IN_FLOW_WORKER.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// A Flow worker promises to stay alive when the requesting shell ends. Started by a shell, it must leave the
/// shell's job object or fail; started by another detached Flow worker, it may stay in that worker's job object.
/// An opted-in Windows host owns the worker lifetime and keeps its job open for the run.
pub fn spawn_flow_worker(
    args: &[std::ffi::OsString],
    keep_api_key: bool,
) -> Result<std::process::Child> {
    let lifetime = if cfg!(windows)
        && std::env::var_os("ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS").as_deref()
            == Some(std::ffi::OsStr::new("1"))
    {
        WorkerLifetime::HostOwned
    } else if IN_FLOW_WORKER.load(std::sync::atomic::Ordering::Relaxed) {
        WorkerLifetime::AllowJobFallback
    } else {
        WorkerLifetime::CallerIndependent
    };
    start_detached(args, keep_api_key, lifetime)
}

fn start_detached(
    args: &[std::ffi::OsString],
    keep_api_key: bool,
    lifetime: WorkerLifetime,
) -> Result<std::process::Child> {
    let exe = std::env::current_exe()?;
    let mut command = Command::new(exe);
    command.args(args);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if !keep_api_key {
        command.env_remove("OPENAI_API_KEY");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _standard_handles = StandardHandleInheritance::clear()?;
        spawn_windows_worker(lifetime, |flags| {
            command.creation_flags(flags);
            command.spawn()
        })
    }
    #[cfg(unix)]
    {
        let _ = lifetime;
        use std::os::unix::process::CommandExt;
        extern "C" {
            fn setsid() -> i32;
        }
        // A new session: the worker is its own process group leader and has no controlling terminal, so the hangup
        // that ends the caller's terminal does not reach it.
        // SAFETY: setsid is async-signal-safe and touches no memory of this process; it runs in the forked child.
        unsafe {
            command.pre_exec(|| {
                if setsid() < 0 {
                    Err(std::io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        Ok(command.spawn()?)
    }
}

/// createdAt is UTC ISO time with a fixed millisecond field, including in older job records.
fn queue_order(job: &Value) -> (&str, &str) {
    (
        job["createdAt"].as_str().unwrap_or(""),
        job["key"].as_str().unwrap_or(""),
    )
}

/// Enforce the configured limit and the single writer per checkout. Counting the running jobs and
/// becoming one of them is a single step for the whole repository, under `.claim.lock`.
fn claim(
    cfg: &Config,
    dir: &Path,
    current: &Value,
    interval_ms: u64,
    beat: &dyn Fn(),
) -> Result<Option<Value>> {
    let jobs = cfg.jobs_dir.as_ref().unwrap();
    let lock = jobs.join(".claim.lock");
    let mine = format!("{} {}", std::process::id(), dir.display());
    let holder = || fs::read_to_string(&lock).unwrap_or_default();
    let writes = current.get("writes") == Some(&json!(true));
    let room = || {
        let mut running = 0;
        for other in all_job_dirs(cfg)
            .into_iter()
            .filter(|d| d != dir)
            .filter_map(|d| read_job(&d))
        {
            match status_of(&other) {
                "queued" if queue_order(&other) < queue_order(current) => return false,
                "running" => {
                    running += 1;
                    if running >= cfg.max_parallel_jobs
                        || (writes && other["writes"].as_bool() == Some(true))
                    {
                        return false;
                    }
                }
                _ => {}
            }
        }
        true
    };
    let take = || -> Result<bool> {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
        {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(mine.as_bytes())?;
                Ok(true)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                // A worker that died inside the step leaves the lock behind.
                let pid: Option<u32> = holder()
                    .split_whitespace()
                    .next()
                    .and_then(|p| p.parse().ok());
                let old = fs::metadata(&lock)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(30));
                if pid.is_some_and(|p| !alive(p)) || old {
                    let _ = fs::remove_file(&lock);
                }
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    };
    loop {
        // A queued predecessor with a dead worker must also be settled before the next job can start.
        for other in all_job_dirs(cfg).into_iter().filter(|d| d != dir) {
            beat();
            let _ = settle(&other, read_job(&other));
        }
        while !take()? {
            pause(20 + rand::random::<u64>() % 40);
        }
        let outcome = (|| -> Result<Option<Option<Value>>> {
            if read_job(dir).map(|j| status_of(&j) == "queued") != Some(true) {
                return Ok(Some(None));
            }
            if room() {
                let running = write_job(
                    dir,
                    &merge(current, &json!({ "status": "running", "startedAt": iso() })),
                )?;
                // Of two that got in together, at least the later one sees the other and steps back.
                if room() {
                    return Ok(Some(Some(running)));
                }
                write_job(dir, current)?;
            }
            Ok(None)
        })();
        if holder() == mine {
            let _ = fs::remove_file(&lock);
        }
        if let Some(done) = outcome? {
            return Ok(done);
        }
        pause((interval_ms as f64 * (0.5 + rand::random::<f64>())) as u64);
    }
}

/// What the work call did, in numbers. The full list is in actions.json of the job.
fn summary(audit: &Value) -> Value {
    let actions = audit
        .get("actions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let commands: Vec<&Value> = actions
        .iter()
        .filter(|a| a.get("type").and_then(Value::as_str) == Some("command"))
        .collect();
    let failed = commands
        .iter()
        .filter(|a| {
            a.get("exitCode")
                .and_then(Value::as_i64)
                .is_some_and(|c| c != 0)
        })
        .count();
    let startup_failures = commands
        .iter()
        .filter(|a| a["environmentIssue"] == "windows-dll-initialization")
        .count();
    let mut changed: Vec<Value> = Vec::new();
    for a in actions
        .iter()
        .filter(|a| a.get("type").and_then(Value::as_str) == Some("fileChange"))
    {
        for f in a
            .get("files")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let p = f.get("path").cloned().unwrap_or(Value::Null);
            if !changed.contains(&p) {
                changed.push(p);
            }
        }
    }
    json!({ "commands": commands.len(), "failedCommands": failed, "startupFailures": startup_failures, "changedFiles": changed,
        "mcpCalls": actions.iter().filter(|a| a.get("type").and_then(Value::as_str) == Some("mcp")).count(),
        "refused": audit.get("refused").cloned().unwrap_or(json!([])) })
}

/// A missing audit source is not a measured zero commands.
fn recorded_commands(audit: &Value) -> Option<u64> {
    let actions = audit.get("actions")?.as_array()?;
    Some(
        actions
            .iter()
            .filter(|action| action.get("type").and_then(Value::as_str) == Some("command"))
            .count() as u64,
    )
}

/// Identify a short question after substantial work. Schema validity is limited to the
/// keywords checked by `claude::conforms`; other JSON Schema constraints are not checked.
fn suspect_reason(role: &Value, text: &str, commands: Option<u64>) -> Option<Value> {
    let count = commands?;
    let length = text.chars().count();
    if role.get("mode").and_then(Value::as_str) != Some("work")
        || count < 20
        || length > 240
        || !(text.contains('?') || text.contains('？'))
    {
        return None;
    }
    if let Some(schema) = role.get("outputSchema").filter(|s| !s.is_null()) {
        if serde_json::from_str::<Value>(text)
            .ok()
            .is_some_and(|value| crate::claude::conforms(&value, schema, "answer").is_ok())
        {
            return None;
        }
    }
    Some(
        json!({ "rule": "short_question_after_work", "commands": count,
        "minimumCommands": 20, "characters": length, "maximumCharacters": 240 }),
    )
}

fn upsert_turn(existing: &Value, turn: Value) -> Vec<Value> {
    let mut turns = existing.as_array().cloned().unwrap_or_default();
    if let Some(found) = turns
        .iter_mut()
        .find(|entry| entry["turnId"] == turn["turnId"])
    {
        *found = turn;
    } else {
        turns.push(turn);
    }
    turns
}

// The outer deadline can stop the server before its turn thread persists the final receipt.
// Only an already accepted turn may be marked; a request alone does not prove a turn existed.
fn mark_timed_out_turns(existing: &Value) -> Vec<Value> {
    let mut turns = existing.as_array().cloned().unwrap_or_default();
    if let Some(turn) = turns.last_mut() {
        if turn["endReason"] == "unknown" {
            turn["endReason"] = json!("timed_out");
        }
    }
    turns
}

/// The state a running job shares between the worker and the model call.
#[derive(Clone)]
pub struct JobState {
    dir: PathBuf,
    current: Arc<Mutex<Value>>,
    decided: Arc<AtomicBool>,
}

impl JobState {
    pub fn get(&self) -> Value {
        self.current.lock().unwrap().clone()
    }
    pub fn decided(&self) -> bool {
        self.decided.load(Ordering::SeqCst)
    }
    /// Written now; a failed write fails the call. Nothing changes once the outcome is decided.
    pub fn save(&self, fields: Value) -> Result<()> {
        if self.decided() {
            return Ok(());
        }
        let mut current = self.current.lock().unwrap();
        if self.decided() {
            return Ok(());
        }
        let next = merge(&current, &fields);
        write_job(&self.dir, &next)?;
        *current = next;
        Ok(())
    }
    /// Update a receipt under the same lock used to persist the job, preserving other turns.
    fn save_turn(&self, turn: Value) -> Result<()> {
        let mut current = self.current.lock().unwrap();
        if self.decided() {
            return Ok(());
        }
        let gaps: Vec<&str> = [
            "model",
            "actualEffort",
            "elapsedMs",
            "requestCount",
            "inputUnits",
            "cachedInputUnits",
            "outputUnits",
            "reasoningUnits",
            "usageSource",
            "unitKind",
            "compactions",
            "toolRouterFailures",
        ]
        .into_iter()
        .filter(|field| turn[*field].is_null())
        .collect();
        let turns = upsert_turn(&current["turns"], turn);
        let next = merge(
            &current,
            &json!({ "turns": turns, "receiptEvidenceGaps": gaps }),
        );
        write_job(&self.dir, &next)?;
        *current = next;
        Ok(())
    }
    /// A fact from the model's side: kept even when it cannot be written at this moment.
    pub fn keep(&self, fields: Value) {
        if self.decided() {
            return;
        }
        let mut current = self.current.lock().unwrap();
        *current = merge(&current, &fields);
        let _ = write_job(&self.dir, &current);
    }
}

/// Runs one queued job to its final status. Called in the detached worker process.
pub fn work(cfg: &Config, key: &str) -> Result<Option<Value>> {
    let dir = job_dir(cfg, key)?;
    let lock = dir.join("worker.lock");
    if !dir.exists() || lock.exists() {
        return Ok(read_job(&dir));
    }
    let me = std::process::id();
    let owner = json!({ "pid": me, "start": process_start(me) });
    if !publish(&lock, &owner.to_string())? {
        return Ok(read_job(&dir));
    }
    let beating = Arc::new(AtomicBool::new(true));
    let beat_lock = lock.clone();
    let beat_flag = Arc::clone(&beating);
    let beat_thread = thread::spawn(move || {
        while beat_flag.load(Ordering::SeqCst) {
            touch(&beat_lock);
            for _ in 0..(BEAT_MS / 100) {
                if !beat_flag.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    });
    let result = perform(cfg, &dir, &|| touch(&lock));
    beating.store(false, Ordering::SeqCst);
    let _ = beat_thread.join();
    result
}

fn touch(file: &Path) {
    if let Ok(f) = fs::OpenOptions::new().write(true).open(file) {
        let _ = f.set_modified(SystemTime::now());
    }
}

fn perform(cfg: &Config, dir: &Path, beat: &dyn Fn()) -> Result<Option<Value>> {
    let Some(current) = read_job(dir) else {
        return Ok(None);
    };
    if status_of(&current) != "queued" {
        return Ok(Some(current));
    }
    let current = write_job(
        dir,
        &merge(&current, &json!({ "workerPid": std::process::id() })),
    )?;
    let Some(current) = claim(cfg, dir, &current, 2000, beat)? else {
        return Ok(read_job(dir));
    };
    let mut request: Value = serde_json::from_str(&fs::read_to_string(dir.join("request.json"))?)
        .map_err(|e| GatewayError(e.to_string()))?;
    let timeout_ms = current
        .get("timeoutMs")
        .and_then(Value::as_f64)
        .unwrap_or(1_800_000.0) as u64;
    let prompt = work_prompt(
        request["prompt"].as_str().unwrap_or(""),
        request["role"]["mode"] == "work",
        timeout_ms,
    );
    request["prompt"] = json!(prompt);
    let state = JobState {
        dir: dir.to_path_buf(),
        current: Arc::new(Mutex::new(current)),
        decided: Arc::new(AtomicBool::new(false)),
    };
    if request["provider"] == "claude" {
        let (status, fields) = crate::claude::gateway_call(cfg, dir, &request, &state)
            .unwrap_or_else(|error| ("failed", json!({ "error": error.0 })));
        return finish(dir, &state.get(), status, &fields).map(Some);
    }
    let kind = request
        .get("role")
        .and_then(|r| r.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_string();
    let call = Call::new(cfg, dir, &request, state.clone());
    let (tx, rx) = channel();
    let runner = call.clone();
    thread::spawn(move || {
        let outcome = if kind == "decisions" {
            decisions::call(&runner)
        } else {
            runner.codex_call()
        };
        let _ = tx.send(outcome);
    });
    // The whole call, the steps before the model turn included, has a grace period beyond the time limit of the job.
    let (status, fields) = match rx.recv_timeout(Duration::from_millis(timeout_ms + GRACE_MS)) {
        Ok(Ok(fields)) => (
            if fields.get("suspectReason").is_some_and(|v| !v.is_null()) {
                "suspect"
            } else {
                "succeeded"
            }
            .to_string(),
            fields,
        ),
        Ok(Err(failed)) => (
            failed.code.to_string(),
            json!({ "error": failed.message, "resetsAt": failed.resets_at }),
        ),
        Err(_) => (
            "timeout".to_string(),
            json!({ "error": "The call did not end in its time and was stopped." }),
        ),
    };
    state.decided.store(true, Ordering::SeqCst);
    // The job keeps its place in the queue until nothing of the call is left: the final status is written after that.
    let extra = call.stop();
    let mut current = state.get();
    if status == "timeout" {
        current["turns"] = json!(mark_timed_out_turns(&current["turns"]));
    }
    finish(dir, &current, &status, &merge(&fields, &extra)).map(Some)
}

/// One model call of a job, shared between the worker thread and the call thread.
#[derive(Clone)]
pub struct Call {
    pub cfg: Config,
    pub dir: PathBuf,
    pub request: Value,
    pub role: Value,
    pub state: JobState,
    pub timeout_ms: u64,
    server: Arc<Mutex<Option<Arc<AppServer>>>>,
    pub abort: Arc<AtomicBool>,
    /// A helper process of the call other than Codex (curl for the Decisions API); stop() kills and reaps it.
    pub helper: Arc<Mutex<Option<std::process::Child>>>,
}

impl Call {
    fn new(cfg: &Config, dir: &Path, request: &Value, state: JobState) -> Call {
        let timeout_ms = state
            .get()
            .get("timeoutMs")
            .and_then(Value::as_f64)
            .unwrap_or(1_800_000.0) as u64;
        Call {
            cfg: cfg.clone(),
            dir: dir.to_path_buf(),
            request: request.clone(),
            role: request.get("role").cloned().unwrap_or(Value::Null),
            state,
            timeout_ms,
            server: Arc::new(Mutex::new(None)),
            abort: Arc::new(AtomicBool::new(false)),
            helper: Arc::new(Mutex::new(None)),
        }
    }

    fn work_mode(&self) -> bool {
        self.role.get("mode").and_then(Value::as_str) == Some("work")
    }

    /// A Codex process for one account, with the job's records of its pid and start.
    /// Installs the Codex process of the next account under the server lock. Call::stop sets `abort` before it takes
    /// that lock, so after cancellation no new process is installed; one installed just before is stopped by it,
    /// and its own start then refuses.
    fn server_for(&self, account: &Account) -> std::result::Result<Arc<AppServer>, TurnFailed> {
        let cwd = if self.work_mode() {
            self.cfg.root.clone().unwrap()
        } else {
            self.dir.clone()
        };
        let server = Arc::new(AppServer::new(
            &self.cfg.codex_bin,
            &account.codex_home,
            &cwd,
            Some(self.role.clone()),
            Some(self.dir.join("codex-stderr.log")),
        ));
        if self.work_mode() {
            let file = self.dir.join("actions.json");
            server.set_on_audit(Arc::new(move |seen| {
                let _ = fs::write(&file, pretty(&seen));
            }));
        }
        let mut slot = self.server.lock().unwrap();
        if self.abort.load(Ordering::SeqCst) {
            return Err(TurnFailed::new(
                "timeout",
                "The call was cut off before the model turn.",
            ));
        }
        if let Some(old) = slot.replace(Arc::clone(&server)) {
            old.stop();
        }
        Ok(server)
    }

    fn account_home(&self, account: &Account) -> PathBuf {
        if account.codex_home.is_absolute() {
            account.codex_home.clone()
        } else {
            let cwd = if self.work_mode() {
                self.cfg.root.as_ref().unwrap()
            } else {
                &self.dir
            };
            cwd.join(&account.codex_home)
        }
    }

    fn started(&self, server: &AppServer) -> std::result::Result<(), TurnFailed> {
        let state = self.state.clone();
        let state2 = self.state.clone();
        server.start(&mut || self.note_spawn(&state), &mut |pid| {
            Self::note_pid(&state2, pid)
        })
    }

    /// Written before a process of the call is created: a job with this mark and no pid may have a process nobody
    /// can name, and keeps its place. The pid and start of an earlier process of the call are cleared in the same write.
    pub fn note_spawn(&self, state: &JobState) -> std::result::Result<(), TurnFailed> {
        state
            .save(json!({ "codexSpawnAt": iso(), "codexPid": null, "codexStart": null }))
            .map_err(|e| TurnFailed::new("failed", e.0))
    }

    /// The pid and start of the process just created. A process the job could not take note of is not used.
    pub fn note_pid(state: &JobState, pid: Option<u32>) -> std::result::Result<(), TurnFailed> {
        let Some(pid) = pid else {
            return state
                .save(json!({ "codexSpawnAt": null }))
                .map_err(|e| TurnFailed::new("failed", e.0));
        };
        // Read while the child is not reaped, so the pid is still this process.
        let start = process_start(pid);
        state
            .save(json!({ "codexPid": pid, "codexStart": start }))
            .map_err(|e| TurnFailed::new("failed", e.0))
    }

    /// The subscriptions in the user's order: the first signed-in account whose limit is not used up takes the
    /// job. Every account passed over is written into the job with the reason. With --credits and no account left,
    /// the first account that has credits takes it.
    fn pick_account(&self) -> std::result::Result<(Arc<AppServer>, Value), TurnFailed> {
        let mut skipped: Vec<Value> = Vec::new();
        let mut credit_candidate: Option<Account> = None;
        let mut last_reset = Value::Null;
        // A continued thread lives in one Codex home: only that account may take the call.
        let only = match self.request.get("resume").filter(|r| !r.is_null()) {
            None => None,
            Some(resume) => Some(match resume.get("account").and_then(Value::as_str) {
                Some(name) => name.to_string(),
                // A resume record from before accounts were recorded: ask the earlier job, and with no answer there,
                // only a single configured account can be the owner. Otherwise the call stops before any process.
                None => {
                    let key = resume.get("key").and_then(Value::as_str).unwrap_or("");
                    let earlier = job(&self.cfg, key)
                        .ok()
                        .and_then(|j| j.get("account").and_then(Value::as_str).map(String::from));
                    match earlier {
                        Some(name) => name,
                        None if self.cfg.accounts.len() == 1 => self.cfg.accounts[0].name.clone(),
                        None => return Err(TurnFailed::new("failed", format!("It is not known which account holds the thread of job {key}; with several accounts listed the gateway does not guess. The model was not called."))),
                    }
                }
            }),
        };
        let candidates: Vec<Account> = match &only {
            Some(name) => match self.cfg.account(name) {
                Some(a) => vec![a.clone()],
                None => return Err(TurnFailed::new("auth_required", format!("The thread to continue belongs to the account {name}, which ~/.zodchi/accounts.json no longer lists; the model was not called."))),
            },
            None => self.cfg.accounts.clone(),
        };
        for account in &candidates {
            let server = self.server_for(account)?;
            self.started(&server)?;
            let info = match server.account() {
                Ok(info) => info,
                Err(error) if codex_auth_required(&error) => Value::Null,
                Err(error) => return Err(error),
            };
            if info.get("type").and_then(Value::as_str) != Some("chatgpt") {
                skipped.push(json!({ "account": account.name, "reason": "not signed in to a ChatGPT subscription" }));
                server.stop();
                continue;
            }
            let limits = server.rate_limits().ok();
            let allowed = limits
                .as_ref()
                .and_then(|l| l.get("ordinaryUsageAllowed"))
                .and_then(Value::as_bool);
            let wallet = limits
                .as_ref()
                .and_then(|l| l.get("rateLimits"))
                .and_then(|r| r.get("credits"))
                .cloned()
                .unwrap_or(Value::Null);
            match allowed {
                Some(true) => {
                    let _ = self.state.save(json!({ "account": account.name, "threadCodexHome": self.account_home(account), "accountsSkipped": skipped,
                        "credits": merge(&self.state.get()["credits"], &json!({ "limitUsedUp": false, "balanceBefore": wallet.get("balance").cloned().unwrap_or(Value::Null) })) }));
                    return Ok((server, wallet));
                }
                Some(false) => {
                    last_reset = limits
                        .as_ref()
                        .and_then(|l| l.get("rateLimits"))
                        .and_then(|r| r.get("primary"))
                        .and_then(|p| p.get("resetsAt"))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let has = wallet.get("hasCredits") == Some(&json!(true))
                        || wallet.get("unlimited") == Some(&json!(true));
                    if has && credit_candidate.is_none() {
                        credit_candidate = Some(account.clone());
                    }
                    skipped.push(json!({ "account": account.name, "reason": "the limit is used up", "resetsAt": last_reset }));
                }
                None => skipped.push(
                    json!({ "account": account.name, "reason": "the limits could not be read" }),
                ),
            }
            server.stop();
        }
        let _ = self.state.save(json!({ "accountsSkipped": skipped }));
        if self.request.get("credits") == Some(&json!(true)) {
            if let Some(account) = credit_candidate {
                let server = self.server_for(&account)?;
                self.started(&server)?;
                let wallet = server
                    .rate_limits()
                    .ok()
                    .and_then(|l| l.get("rateLimits").and_then(|r| r.get("credits")).cloned())
                    .unwrap_or(Value::Null);
                let _ = self.state.save(json!({ "account": account.name, "threadCodexHome": self.account_home(&account),
                    "credits": merge(&self.state.get()["credits"], &json!({ "limitUsedUp": true, "balanceBefore": wallet.get("balance").cloned().unwrap_or(Value::Null) })) }));
                return Ok((server, wallet));
            }
        }
        let all_unsigned = skipped
            .iter()
            .all(|s| s["reason"] == json!("not signed in to a ChatGPT subscription"));
        if all_unsigned {
            return Err(TurnFailed::new("auth_required", LOGIN_HINT));
        }
        let mut failed = TurnFailed::new(
            "limited",
            if self.request.get("credits") == Some(&json!(true)) {
                "The limit of every subscription is used up and none has credits."
            } else {
                "The limit of every subscription is used up. --credits lets a call spend ChatGPT credits."
            },
        );
        failed.resets_at = Some(last_reset);
        Err(failed)
    }

    /// A text or an image from Codex on a ChatGPT subscription.
    pub fn codex_call(&self) -> std::result::Result<Value, TurnFailed> {
        let (server, _) = self.pick_account()?;
        let keep_thread = self.work_mode()
            && self
                .request
                .get("keepThread")
                .and_then(Value::as_bool)
                .unwrap_or(true);
        let cwd = if self.work_mode() {
            self.cfg.root.clone().unwrap()
        } else {
            self.dir.clone()
        };
        let images: Vec<PathBuf> = self
            .request
            .get("images")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|i| {
                self.dir.join(format!(
                    "in-{}.{}",
                    i["index"],
                    i["ext"].as_str().unwrap_or("png")
                ))
            })
            .collect();
        let model = self.role["model"].as_str().unwrap_or("").to_string();
        let recovery = read_stored(&self.dir.join("recovery.json")).and_then(|saved| {
            let prompt = saved["prompt"].as_str()?;
            let mut input = vec![json!({ "type": "text", "text": prompt })];
            for item in saved["images"].as_array()? {
                let index = item["index"].as_u64()?;
                let ext = item["ext"].as_str()?;
                let path = self.dir.join(format!("recovery-{index}.{ext}"));
                let full = std::path::absolute(&path).unwrap_or(path);
                input.push(json!({ "type": "localImage", "path": full.display().to_string() }));
            }
            Some(input)
        });
        let effort = self.role["effort"].as_str().unwrap_or("medium").to_string();
        let resume = self
            .request
            .get("resume")
            .and_then(|r| r.get("threadId"))
            .and_then(Value::as_str)
            .map(String::from);
        server.set_resume_archived(self.request["resume"]["threadArchived"] == true);
        let state = self.state.clone();
        let mut on_thread = |id: &str, servers: &Value| {
            let mut fields = json!({ "threadId": if keep_thread { json!(id) } else { Value::Null }, "servers": servers });
            if keep_thread {
                fields["threadArchived"] = json!(false);
                fields["threadArchiveReason"] = json!("Turn did not end on a live connection.");
                fields["threadDeleted"] = json!(false);
                fields["threadDeleteReason"] = json!("Conversation is still retained.");
            }
            let _ = state.save(fields);
        };
        let state_r = self.state.clone();
        let mut on_turn_request = || -> std::result::Result<(), TurnFailed> {
            if state_r.decided() {
                return Err(TurnFailed::new(
                    "timeout",
                    "The call was cut off before the model turn.",
                ));
            }
            state_r
                .save(json!({ "turnRequestedAt": iso() }))
                .map_err(|e| TurnFailed::new("failed", e.0))
        };
        let state_s = self.state.clone();
        let mut on_turn_start = || state_s.keep(json!({ "turnStartedAt": iso() }));
        let state_receipt = self.state.clone();
        let job_key = self.state.get()["key"].clone();
        let mut on_turn_receipt = |turn: &Value| -> std::result::Result<(), TurnFailed> {
            let mut turn = turn.clone();
            turn["jobKey"] = job_key.clone();
            state_receipt
                .save_turn(turn)
                .map_err(|e| TurnFailed::new("failed", e.0))
        };
        let state_recovery = self.state.clone();
        let mut on_compaction_recovery =
            |note: Option<&str>| -> std::result::Result<(), TurnFailed> {
                state_recovery
                    .save(json!({ "compactionRecovery": note }))
                    .map_err(|e| TurnFailed::new("failed", e.0))
            };
        let state_tokens = self.state.clone();
        let mut on_tokens = |tokens: &Value| -> std::result::Result<(), TurnFailed> {
            state_tokens
                .save(json!({ "tokens": tokens }))
                .map_err(|e| TurnFailed::new("failed", e.0))
        };
        let result = server
            .run_turn(
                self.request["prompt"].as_str().unwrap_or(""),
                &self.role,
                &model,
                &effort,
                &cwd,
                &images,
                recovery.as_deref(),
                resume.as_deref(),
                keep_thread,
                Duration::from_millis(self.timeout_ms),
                TurnHooks {
                    on_thread: &mut on_thread,
                    on_turn_request: &mut on_turn_request,
                    on_turn_start: &mut on_turn_start,
                    on_turn_receipt: &mut on_turn_receipt,
                    on_compaction_recovery: &mut on_compaction_recovery,
                    on_tokens: &mut on_tokens,
                },
            )
            .map_err(|mut error| {
                if codex_auth_required(&error) {
                    error.code = "auth_required";
                }
                error
            });
        if let Some((archived, reason)) = server.archive_outcome() {
            let _ = self.state.save(json!({ "threadArchived": archived, "threadArchiveReason": if archived { Value::Null } else { json!(reason) } }));
        }
        let result = result?;
        // ChatGPT settles the balance some time after the call, so this figure may still be the old one.
        let after = server
            .rate_limits()
            .ok()
            .and_then(|l| {
                l.get("rateLimits")
                    .and_then(|r| r.get("credits"))
                    .and_then(|c| c.get("balance"))
                    .cloned()
            })
            .unwrap_or(Value::Null);
        let _ = self.state.save(json!({ "credits": merge(&self.state.get()["credits"], &json!({ "balanceAfter": after })) }));
        let commands = if self.work_mode() {
            recorded_commands(&server.snapshot())
        } else {
            None
        };
        let suspect = suspect_reason(&self.role, &result.text, commands);
        let mut data = Value::Null;
        if self.role.get("outputSchema").is_some_and(|s| !s.is_null()) {
            data = match serde_json::from_str(&result.text) {
                Ok(value) => value,
                Err(_) if suspect.is_some() => Value::Null,
                Err(_) => {
                    return Err(TurnFailed::new(
                        "failed",
                        "The model answered outside the JSON schema.",
                    ))
                }
            };
        }
        let mut images_out = Vec::new();
        for (index, (bytes, revised, generation)) in result.images.iter().enumerate() {
            let file = format!("out-{index}.{}", image_type(bytes).unwrap_or("png"));
            fs::write(self.dir.join(&file), bytes)
                .map_err(|e| TurnFailed::new("failed", e.to_string()))?;
            images_out.push(json!({ "index": index, "file": file, "bytes": bytes.len(), "sha256": sha256_hex(bytes), "revisedPrompt": revised, "generationId": generation }));
        }
        if self.role.get("kind").and_then(Value::as_str) == Some("image") && images_out.is_empty() {
            let said = if result.text.is_empty() {
                String::new()
            } else {
                format!(
                    " It answered: {}",
                    result.text.chars().take(400).collect::<String>()
                )
            };
            return Err(TurnFailed::new(
                "failed",
                format!("The model made no image. The turn ran and was spent.{said}"),
            ));
        }
        Ok(
            json!({ "tokens": result.tokens, "suspectReason": suspect, "result": { "text": result.text, "data": data, "images": images_out, "durationMs": result.duration_ms, "turns": self.state.get()["turns"] } }),
        )
    }

    /// Stops whatever of the call still runs and returns what it adds to the job.
    pub fn stop(&self) -> Value {
        self.abort.store(true, Ordering::SeqCst);
        // A helper that is not reaped yet still owns its pid: kill it with its tree and reap it.
        if let Some(mut child) = self.helper.lock().unwrap().take() {
            if let Ok(None) = child.try_wait() {
                crate::process::kill_tree(child.id());
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        let server = self.server.lock().unwrap().clone();
        let Some(server) = server else {
            return json!({});
        };
        server.stop();
        if !self.work_mode() {
            return json!({});
        }
        let audit = server.snapshot();
        let _ = fs::write(self.dir.join("actions.json"), pretty(&audit));
        json!({ "actions": summary(&audit) })
    }
}

/// Waits for the final status. Returning a job that is still running is not a failure: the worker goes on.
/// Polls start at 50 ms and double up to one second: a quick job is seen at once, a long one costs one read a second.
struct Backoff(u64);

impl Backoff {
    fn new() -> Self {
        Self(50)
    }

    fn pause(&mut self, deadline: std::time::Instant) {
        let left = deadline
            .saturating_duration_since(std::time::Instant::now())
            .as_millis() as u64;
        pause(self.0.min(left.max(1)));
        self.0 = (self.0 * 2).min(1000);
    }
}

pub fn wait(cfg: &Config, key: &str, timeout: Duration) -> Result<Value> {
    let deadline = std::time::Instant::now() + timeout;
    let mut backoff = Backoff::new();
    let mut current = job(cfg, key)?;
    while !is_terminal(status_of(&current)) && std::time::Instant::now() < deadline {
        backoff.pause(deadline);
        current = job(cfg, key)?;
    }
    Ok(current)
}

/// Reads all keys before the first pause and returns the ordered snapshot that met the condition or deadline.
pub fn wait_many(
    cfg: &Config,
    keys: &[String],
    all: bool,
    timeout: Duration,
) -> Result<Vec<Value>> {
    let started = std::time::Instant::now();
    let mut backoff = Backoff::new();
    loop {
        let jobs = keys
            .iter()
            .map(|key| job(cfg, key))
            .collect::<Result<Vec<_>>>()?;
        let finished = jobs
            .iter()
            .filter(|job| is_terminal(status_of(job)))
            .count();
        if (all && finished == jobs.len()) || (!all && finished > 0) || started.elapsed() >= timeout
        {
            return Ok(jobs);
        }
        backoff.pause(started + timeout);
    }
}

/// Copies the answer of a finished job: the image of an image job, or else the JSON by the schema, or the text.
/// A second and a third image go beside the first as <name>-2, <name>-3.
pub fn deliver(done: &Value, out: &Path) -> Result<Vec<String>> {
    if status_of(done) != "succeeded" {
        return Ok(vec![]);
    }
    let target = std::path::absolute(out)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let job_dir = PathBuf::from(done["dir"].as_str().unwrap_or(""));
    if done.get("kind").and_then(Value::as_str) == Some("image") {
        let stem = target
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image")
            .to_string();
        let ext = target
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let mut written = Vec::new();
        for (index, image) in done["result"]["images"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .enumerate()
        {
            let file = if index == 0 {
                target.clone()
            } else {
                target.with_file_name(format!("{stem}-{}{ext}", index + 1))
            };
            fs::copy(job_dir.join(image["file"].as_str().unwrap_or("")), &file)?;
            written.push(file.display().to_string());
        }
        return Ok(written);
    }
    let data = &done["result"]["data"];
    let text = if !data.is_null() {
        pretty(data) + "\n"
    } else {
        done["result"]["text"].as_str().unwrap_or("").to_string()
    };
    fs::write(&target, text)?;
    Ok(vec![target.display().to_string()])
}

/// An e-mail address as the gateway shows it: the first letter and the domain.
pub fn mask_email(email: Option<&str>) -> Value {
    match email {
        Some(e) if e.contains('@') => {
            let first: String = e.chars().take(1).collect();
            let domain = &e[e.find('@').unwrap()..];
            json!(format!("{first}***{domain}"))
        }
        Some(e) => json!(e),
        None => Value::Null,
    }
}

/// Every subscription in the user's order: signed in or not, its plan, limits and credits. No model call.
pub fn account(cfg: &Config) -> Value {
    let mut rows = Vec::new();
    for account in &cfg.accounts {
        let server = AppServer::new(
            &cfg.codex_bin,
            &account.codex_home,
            &std::env::temp_dir(),
            None,
            None,
        );
        let row = match server.account() {
            Ok(info) if info.get("type").and_then(Value::as_str) == Some("chatgpt") => {
                let limits = server.rate_limits().ok();
                let rl = limits
                    .as_ref()
                    .and_then(|l| l.get("rateLimits"))
                    .cloned()
                    .unwrap_or(Value::Null);
                json!({ "name": account.name, "codexHome": account.codex_home.display().to_string(), "connected": true,
                    "email": mask_email(info.get("email").and_then(Value::as_str)), "plan": info.get("planType").cloned().unwrap_or(Value::Null),
                    "ordinaryUsageAllowed": limits.as_ref().and_then(|l| l.get("ordinaryUsageAllowed")).cloned().unwrap_or(Value::Null),
                    "primary": rl.get("primary").cloned().unwrap_or(Value::Null), "secondary": rl.get("secondary").cloned().unwrap_or(Value::Null),
                    "credits": rl.get("credits").cloned().unwrap_or(Value::Null) })
            }
            Ok(_) => {
                json!({ "name": account.name, "codexHome": account.codex_home.display().to_string(), "connected": false, "hint": LOGIN_HINT })
            }
            Err(e) => {
                json!({ "name": account.name, "codexHome": account.codex_home.display().to_string(), "connected": false, "error": e.message })
            }
        };
        server.stop();
        rows.push(row);
    }
    // The first row also stands at the top level, in the shape of the reference gateway, for callers that read one.
    let first = rows.first().cloned().unwrap_or(json!({}));
    let usable = rows
        .iter()
        .find(|r| r["connected"] == json!(true) && r["ordinaryUsageAllowed"] != json!(false))
        .cloned();
    let mut top = usable.unwrap_or(first);
    if let Some(map) = top.as_object_mut() {
        map.insert("accounts".into(), Value::Array(rows));
    }
    top
}

/// Opens the thread of a role exactly as a job would and reports what the model would get. No turn is started.
pub fn check(cfg: &Config, role: &Value) -> Result<Value> {
    let Some(root) = &cfg.root else {
        return fail("Run the gateway inside a Git repository, or pass --root <dir>.");
    };
    let base = json!({ "role": role["name"], "kind": role["kind"], "mode": role["mode"], "model": role["model"], "effort": role["effort"] });
    if role["kind"] == json!("decisions") {
        let key_set = std::env::var("OPENAI_API_KEY")
            .map(|k| !k.is_empty())
            .unwrap_or(false);
        let questions = role["questions"].as_array().cloned().unwrap_or_default();
        let mut out = merge(
            &base,
            &json!({ "ok": key_set, "apiKey": if key_set { "set" } else { "not set" }, "questions": questions.len(),
            "expected": questions.iter().filter(|q| q.get("expect").is_some()).count() }),
        );
        if !key_set {
            out["error"] = json!("OPENAI_API_KEY is not set where the gateway runs.");
        }
        return Ok(out);
    }
    let account = cfg.accounts.first().expect("at least one account");
    let server = AppServer::new(
        &cfg.codex_bin,
        &account.codex_home,
        root,
        Some(role.clone()),
        None,
    );
    let out = match server.open_thread(role, role["model"].as_str().unwrap_or(""), root, true, None)
    {
        Ok(opened) => merge(
            &base,
            &json!({ "ok": true, "account": account.name, "sandbox": opened.sandbox, "approvalPolicy": opened.approval_policy,
            "servers": opened.servers, "instructionSources": opened.instruction_sources }),
        ),
        Err(e) => merge(
            &base,
            &json!({ "ok": false, "account": account.name, "error": e.message }),
        ),
    };
    server.stop();
    Ok(out)
}

#[cfg(test)]
mod detached_windows_tests;
