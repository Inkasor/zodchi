use super::*;
use std::{cell::Cell, fs};

#[test]
fn exact_first_submit_uses_the_pinned_value_and_never_submits_again() {
    const RUN: &str = "fixture-exact-review";
    const STEP: &str = "rr review 2.3";
    let root = checks::temp_dir("test", "exact-review-gateway").unwrap();
    let home = root.join("home");
    let jobs = root.join(".agent-tmp").join("gateway");
    fs::create_dir_all(&home).unwrap();
    let cfg = Config {
        root: Some(root.clone()),
        jobs_dir: Some(jobs.clone()),
        home,
        roles_dir: root.join("roles"),
        codex_bin: root.join("no-model-binary"),
        accounts: Vec::new(),
        max_parallel_jobs: 1,
        standalone: true,
    };
    let pick = Pick::from_json(&json!({
        "provider": "codex", "model": "fixture-reviewer", "effort": "medium"
    }));
    let key = base_key(RUN, STEP, 1);
    let body = json!({
        "role": {"name": "reviewer", "mode": "expert", "model": "fixture-reviewer",
                 "effort": "medium"},
        "prompt": "Screened café.\r\n\nBound remark, once.\n",
        "keepThread": false,
        "credits": true
    });
    let digest = sha256_hex(body.to_string());
    let answer = json!({"answer": "exact result"});
    {
        let mut journal = Journal::create(&cfg.home, RUN, &json!({"workflow": "fixture"})).unwrap();
        let _lock = journal.lock().unwrap();
        journal
            .append(json!({
                "kind": "rr review pin", "step": STEP, "round": 2, "attempt": 1
            }))
            .unwrap();
        let pin_seq = journal.last_event().unwrap()["seq"].as_u64().unwrap();
        let call = || Call {
            id: RUN,
            step: STEP,
            round: 2,
            role: REVIEWER_GATEWAY_ROLE,
            pick: &pick,
            schema: &Value::Null,
            prompt: String::new(),
            writer_workspace: None,
        };
        let exact = || ExactRequest {
            key: &key,
            pin_seq,
            digest: &digest,
            body: &body,
        };
        let validate = |value: &Value| {
            if value == &answer {
                Ok(())
            } else {
                Err("unexpected result".into())
            }
        };
        let calls = Cell::new(0);
        let submit = |_: &dyn Executor, seen_key: &str, sent: &Value| {
            calls.set(calls.get() + 1);
            assert_eq!(seen_key, key);
            assert_eq!(sent, &body);
            let dir = jobs.join(seen_key);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("final.json"),
                json!({
                    "key": seen_key, "status": "succeeded",
                    "finishedAt": "2000-01-01T00:00:00.000Z",
                    "result": {"data": answer}
                })
                .to_string(),
            )
            .unwrap();
            Ok(true)
        };
        let result = submit_exact_with(&mut journal, &cfg, call(), exact(), validate, submit);
        let Ok(result) = result else {
            panic!("exact call did not finish");
        };
        assert_eq!(result, answer);
        let before = journal.events().to_vec();
        assert_eq!(before.len(), 4);
        assert_eq!(before[1]["kind"], "intent");
        assert_eq!(before[1]["pinSeq"], pin_seq);
        assert_eq!(before[1]["digest"], digest);
        assert_eq!(before[1]["key"], key);
        let file = before[1]["request"].as_str().unwrap();
        assert_eq!(file, format!("requests/{}.json", slug(&key)));
        assert_eq!(journal.read_value(file).as_ref(), Some(&body));
        assert_eq!(before[2]["kind"], "submitted");
        assert_eq!(before[2]["created"], true);
        assert_eq!(before[3]["kind"], "done");
        assert_eq!(before[3]["result"], answer);

        assert!(matches!(
            submit_exact_with(&mut journal, &cfg, call(), exact(), validate, submit),
            Err(CallError::Stop { .. })
        ));
        assert_eq!(calls.get(), 1);
        assert_eq!(journal.events(), before.as_slice());
    }
    checks::remove(&root);
}
