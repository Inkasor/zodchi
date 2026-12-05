use super::*;
use std::fs;

struct Fixture {
    cfg: Config,
    journal: Journal,
}

impl Fixture {
    fn new(level: Option<&str>) -> Self {
        let root = checks::temp_dir("test", "gateway-project-level").unwrap();
        let roles = root.join("roles");
        fs::create_dir_all(&roles).unwrap();
        let mut run = json!({"workflow": "research", "inputs": {}});
        if let Some(level) = level {
            run["inputs"]["projectLevel"] = json!(level);
        }
        let journal = Journal::create(&root, "level-fixture", &run).unwrap();
        let cfg = Config {
            root: Some(root.clone()),
            jobs_dir: Some(root.join("jobs")),
            home: root.clone(),
            roles_dir: roles,
            codex_bin: root.join("unused"),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: true,
        };
        Self { cfg, journal }
    }

    fn sidecar(&self, role: &str, text: &str) {
        fs::write(self.cfg.roles_dir.join(format!("{role}.levels.md")), text).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.cfg.home);
    }
}

fn pick() -> Pick {
    Pick {
        provider: "codex".into(),
        model: "fixture".into(),
        effort: "low".into(),
        account: String::new(),
    }
}

fn check_submission_error<T>(result: std::result::Result<T, CallError>) {
    match result {
        Err(CallError::Stop { reason, .. }) => assert_eq!(reason, "fixture submit"),
        _ => panic!("expected the fixture submission stop"),
    }
}

#[test]
fn ordinary_decision_freezes_one_block_and_saved_requests_ignore_new_wording() {
    let mut f = Fixture::new(Some("working"));
    f.sidecar(
        "observer",
        "## prototype\n\nNot selected.\n\n## working\n\nCheck the main path.\n",
    );
    let material = json!({"name": "observer", "mode": "expert", "kind": "decisions"});
    let selected = pick();
    let ask = || Call {
        id: "level-fixture",
        step: "decision",
        round: 1,
        role: "observer",
        pick: &selected,
        schema: &Value::Null,
        prompt: "Original request.".into(),
        writer_workspace: None,
    };
    let options = || CallOptions {
        decision: Some(Decision {
            role: &material,
            image: PathBuf::from("fixture.png"),
            sha256: "fixture-image",
        }),
        ..Default::default()
    };
    let expected_prompt = "Original request.\n\n<zodchi-project-level>\n\
                           Project level: working\nCheck the main path.\n\
                           </zodchi-project-level>";
    check_submission_error(run_call_with_submit(
        &mut f.journal,
        &f.cfg,
        ask(),
        options(),
        |_| Ok(()),
        |_, _, body| {
            assert_eq!(body["prompt"], expected_prompt);
            assert_eq!(body["role"], material);
            assert_eq!(
                body["decisionsImage"],
                json!({"file": "fixture.png", "sha256": "fixture-image"})
            );
            assert!(body.get("projectLevel").is_none());
            Err(GatewayError("fixture submit".into()))
        },
    ));
    let intent = f.journal.last("intent", "decision", 1).unwrap();
    let name = intent["request"].as_str().unwrap().to_owned();
    let stored = f.journal.read_value(&name).unwrap();
    assert_eq!(stored["prompt"], expected_prompt);
    assert_eq!(intent["digest"], sha256_hex(stored.to_string()));
    let bytes = fs::read(f.journal.file(&name)).unwrap();
    let events = f.journal.events().to_vec();

    f.sidecar("observer", "not a valid sidecar");
    let result = run_call_with_submit(
        &mut f.journal,
        &f.cfg,
        ask(),
        options(),
        |_| Ok(()),
        |_, _, _| panic!("lookup of the saved request is not a submission"),
    );
    match result {
        Err(CallError::Stop { at, reason }) => {
            assert_eq!(at, "unknown outcome at decision");
            assert!(reason.contains("only the intent was recorded"), "{reason}");
        }
        _ => panic!("expected lookup to find no fixture job"),
    }
    assert_eq!(f.journal.events(), events.as_slice());
    assert_eq!(fs::read(f.journal.file(&name)).unwrap(), bytes);
}

#[test]
fn exact_checks_the_incoming_digest_and_records_the_effective_body_digest() {
    for (level, wording, added) in [
        (None, Some("malformed sidecar"), false),
        (Some("working"), None, false),
        (
            Some("working"),
            Some("## prototype\n\nOther level.\n"),
            false,
        ),
        (
            Some("working"),
            Some("## working\n\nReview the change.\n"),
            true,
        ),
    ] {
        let mut f = Fixture::new(level);
        if let Some(wording) = wording {
            f.sidecar(REVIEWER_GATEWAY_ROLE, wording);
        }
        let selected = pick();
        let call = || Call {
            id: "level-fixture",
            step: "review",
            round: 1,
            role: REVIEWER_GATEWAY_ROLE,
            pick: &selected,
            schema: &Value::Null,
            prompt: String::new(),
            writer_workspace: None,
        };
        f.journal
            .append(json!({"kind": "pin", "step": "review", "round": 1, "attempt": 1}))
            .unwrap();
        let key = base_key("level-fixture", "review", 1);
        let file = format!("requests/{key}.json");
        let body = json!({"role": REVIEWER_GATEWAY_ROLE, "prompt": "Original review."});
        let request = |digest| ExactRequest {
            key: &key,
            pin_seq: 1,
            digest,
            body: &body,
        };
        let invalid = submit_exact_with(
            &mut f.journal,
            &f.cfg,
            call(),
            request("wrong digest"),
            |_| Ok(()),
            |_, _, _| panic!("an invalid exact digest must not submit"),
        );
        match invalid {
            Err(CallError::Stop { reason, .. }) => {
                assert_eq!(
                    reason,
                    "The exact gateway request is not a fresh pinned request."
                );
            }
            _ => panic!("expected the exact-request freshness stop"),
        }
        assert_eq!(f.journal.events().len(), 1);
        assert!(!f.journal.file(&file).exists());

        let mut expected = body.clone();
        if added {
            expected["prompt"] = json!(
                "Original review.\n\n<zodchi-project-level>\n\
                 Project level: working\nReview the change.\n</zodchi-project-level>"
            );
        }
        let digest = sha256_hex(body.to_string());
        check_submission_error(submit_exact_with(
            &mut f.journal,
            &f.cfg,
            call(),
            request(&digest),
            |_| Ok(()),
            |_, submitted_key, submission| {
                assert_eq!(submitted_key, key);
                assert_eq!(submission.to_string(), expected.to_string());
                Err(GatewayError("fixture submit".into()))
            },
        ));
        assert_eq!(
            f.journal.read_value(&file).unwrap().to_string(),
            expected.to_string()
        );
        let intent = f.journal.last("intent", "review", 1).unwrap();
        assert_eq!(intent["pinSeq"], 1);
        assert_eq!(intent["digest"], sha256_hex(expected.to_string()));
    }
}
