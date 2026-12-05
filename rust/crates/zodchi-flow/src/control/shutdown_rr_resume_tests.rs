use super::resume_shutdown_with_claim;
use serde_json::json;
use std::{fs, path::PathBuf};
use zodchi_flow_code_package::{VERSION, WORKFLOW};
use zodchi_flow_engine::journal::{new_run_id, Journal, SHUTDOWN_REQUEST};

struct Scratch(PathBuf);

impl Scratch {
    fn new(id: &str) -> Self {
        let root = std::env::temp_dir().join(format!("zodchi-rr-4d-shutdown-{id}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        }
        #[cfg(not(unix))]
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rr_4d_uncertain_shutdown_resume_keeps_the_claim_and_durable_state() {
    let id = new_run_id();
    let scratch = Scratch::new(&id);
    let home = scratch.0.join("home");
    let run = json!({
        "runId": id, "workflow": WORKFLOW, "version": VERSION,
        "inputs": {"args": {"reviewRepair": true}},
    });
    let mut journal = Journal::create(&home, &id, &run).unwrap();
    let claim = journal.file("fixture-claim.json");
    let approved = json!({"approved": true, "verdict": "approved", "openFindings": []});
    {
        let _lock = journal.lock().unwrap();
        journal.load().unwrap();
        journal
            .append(json!({
                "kind": "intent", "effect": "apply patch", "step": "rr apply 1",
                "round": 1, "attempt": 1, "paths": ["code.txt"],
            }))
            .unwrap();
        journal
            .append(json!({
                "kind": "intent", "effect": "gateway job", "step": "rr fix 1.1",
                "round": 1, "attempt": 1,
            }))
            .unwrap();
        journal
            .write_value(
                SHUTDOWN_REQUEST,
                &json!({
                    "kind": "close requested", "cancel": false,
                    "at": "2026-01-01T00:00:00Z", "reason": "owner stopped",
                }),
            )
            .unwrap();
        journal.write_value("result.json", &approved).unwrap();
        journal
            .write_value("worker-result.json", &json!({"status": "stopped"}))
            .unwrap();
        journal
            .write_value(
                "fixture-claim.json",
                &json!({"runId": id, "status": "open"}),
            )
            .unwrap();
        journal
            .write_text("tmp/recovery.txt", "keep recovery data\n")
            .unwrap();
    }

    let paths = [
        journal.file("events.jsonl"),
        journal.file(SHUTDOWN_REQUEST),
        journal.file("result.json"),
        journal.file("worker-result.json"),
        claim.clone(),
        journal.file("tmp/recovery.txt"),
    ];
    let read_bytes = || {
        paths
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect::<Vec<_>>()
    };
    let before = read_bytes();

    for _ in 0..2 {
        let (mut reopened, pinned) = Journal::open(&home, &id).unwrap();
        let exit = resume_shutdown_with_claim(
            &mut reopened,
            &pinned,
            &id,
            None,
            |_, seen_id| {
                assert_eq!(seen_id, id.as_str());
                Ok(claim.clone())
            },
            |path| Some(path.as_path()),
            |_, _, _, _| panic!("uncertain repair shutdown reached legacy shutdown"),
        )
        .expect("resume the pending shutdown")
        .expect("uncertain shutdown must return a hold");

        assert_eq!(exit.code, 2);
        assert_eq!(exit.result["status"], "stopped");
        assert_eq!(exit.result["verdict"], "blocked");
        assert_eq!(exit.result["reason"], "owner stopped");
        assert_eq!(exit.result["stoppedAt"], "review repair shutdown");
        assert_eq!(
            exit.result["infra"],
            "Repair shutdown has unresolved effects."
        );
        assert_eq!(exit.result["unknownOutcome"], "rr apply 1");
        assert_eq!(exit.result["unknownOutcomeFiles"], json!(["code.txt"]));
        assert_eq!(exit.result["unknownModelOutcome"], "rr fix 1.1");
        assert_eq!(exit.result["claimLeftOpen"], claim.display().to_string());
        assert_eq!(exit.result["previousResult"], approved);
        assert_eq!(read_bytes(), before);
    }
}
