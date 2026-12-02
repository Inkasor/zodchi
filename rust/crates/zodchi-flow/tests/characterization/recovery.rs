use super::*;

pub(super) fn review() -> Value {
    json!({"verdict":"approved","summary":"Fixture approved","findings":[],"notVerified":[]})
}

pub(super) fn research_answer() -> Value {
    json!({"items":[{"text":"Use one support at each end.","group":"Supports","replaces":[]}],
        "assumptions":[],"facts":[]})
}

pub(super) fn research_args(w: &World) -> Value {
    w.put("zodchi/private-words.txt", "synthetic-private-word\n");
    let request = w.put("request.md", "A workshop shelf.\n");
    let question = w.put("question.md", "Where should the supports go?\n");
    w.answer(
        "constraints",
        json!({"complete":true,
        "constraints":[{"text":"Hold a small box.","status":"unconfirmed","decision":""}]}),
    );
    json!({"repo":w.repo,"tmp":w.dir.join("research"),"label":"workshop","request":request,
        "questions":[{"file":question,"title":"Supports"}]})
}

pub(super) fn package(w: &World) -> Value {
    let blob = w.git(&["rev-parse", "HEAD:src/math.mjs"]);
    w.answer("write", json!({"status":"done","summary":"Clamp the value","unverified":[],"questions":[],
        "changes":[{"op":"modify","path":"src/math.mjs","from":null,"baseBlob":blob,"content":FIXED,"edits":null}]}));
    w.answer("review 1", review());
    json!({"label":"clamp","brief":w.dir.join("brief.md"),"repo":w.repo,"files":["src/math.mjs"]})
}

#[test]
pub(super) fn archived_journals_keep_their_status_and_handoff() {
    let w = World::new();
    let corpus = baseline();
    for (name, fixture) in corpus["runs"].as_object().unwrap() {
        let id = fixture["run"]["runId"].as_str().unwrap();
        let dir = w.run(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("run.json"),
            serde_json::to_vec(&fixture["run"]).unwrap(),
        )
        .unwrap();
        let text = fixture["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| format!("{e}\n"))
            .collect::<String>();
        fs::write(dir.join("events.jsonl"), text).unwrap();
        let status = w.flow(&["status", id]);
        assert_eq!(status.code(0).result["workflow"], *name);
        for key in ["version", "release", "repo"] {
            assert_eq!(
                status.result[key], fixture["run"][key],
                "archived {name} {key}"
            );
        }
        for key in ["status", "step", "event"] {
            assert_eq!(
                status.result[key], fixture["start"][key],
                "archived {name} {key}"
            );
        }
        let handoff = w.flow(&["status", id, "--handoff"]);
        assert_eq!(handoff.code(0).result["runId"], id);
        for key in ["workflow", "version", "step", "status"] {
            assert_eq!(
                handoff.result[key], status.result[key],
                "archived {name} handoff {key}"
            );
        }
    }
}

#[test]
pub(super) fn worker_and_resume_reuse_the_interrupted_local_write() {
    let w = World::new();
    let args = package(&w);
    w.start("code-package", &args, Some("submit write"))
        .code(CUT_EXIT);
    let id = w.one_run("code-package");
    let dir = w.run(&id);
    let events = dir.join("events.jsonl");
    let before = jsonl(&events);
    let intent = before.last().unwrap();
    assert_eq!(intent["kind"], "intent");
    assert_eq!(intent["step"], "write");
    assert_eq!(intent["key"], format!("flow-{id}-write"));
    let request = dir.join(intent["request"].as_str().unwrap());
    let frozen = fs::read(&request).unwrap();
    w.flow(&["research", "--resume", &id])
        .wrong(&format!("Run {id} belongs to \"code-package\""));
    let mut different = args;
    different["label"] = json!("different fixture");
    let different = w.write("different.json", &different);
    w.flow(&[
        "code-package",
        "--resume",
        &id,
        "--args",
        different.to_str().unwrap(),
    ])
    .wrong(&format!(
        "The args differ from those run {id} started with."
    ));
    assert_eq!(jsonl(&events), before);

    let worker = w.flow(&["_worker", &id]);
    assert_eq!(worker.code(0).result["runId"], id);
    assert_eq!(worker.result["approved"], true);
    assert_eq!(worker.result, read_json(&dir.join("worker-result.json")));
    let resumed = w.flow(&["code-package", "--resume", &id]);
    assert_eq!(resumed.code(0).result, worker.result);
    assert_eq!(fs::read(request).unwrap(), frozen);
    assert_eq!(w.steps(), ["write", "review 1"]);
    let after = jsonl(&events);
    assert!(after.starts_with(&before));
    let write_events: Vec<_> = after
        .iter()
        .filter(|e| e["step"] == "write")
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(write_events, ["intent", "done", "writer saved"]);
    let review_events: Vec<_> = after.iter().filter(|e| e["step"] == "review 1").collect();
    assert_eq!(
        review_events
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        // 1.0.8: each review records its findings ledger.
        ["intent", "submitted", "done", "findings ledger"]
    );
    let review_request = dir.join(review_events[0]["request"].as_str().unwrap());
    let mut schema = read_json(&review_request)["role"]["outputSchema"].clone();
    schema.sort_all_objects();
    // 1.0.8: the review schema gained the `blocker` field of the findings ledger, so its hash is the 1.0.8 one,
    // recorded in the baseline in place of the 1.0.4 value.
    // 1.0.11: a gap gained the optional `candidateFiles` field; the baseline holds the 1.0.11 hash.
    assert_eq!(
        sha256_hex(schema.to_string()),
        baseline()["codePackageReviewSchemaSha256"]
            .as_str()
            .unwrap()
    );
    assert_eq!(
        fs::read_to_string(w.repo.join("src/math.mjs")).unwrap(),
        FIXED
    );
}

#[test]
pub(super) fn screened_claude_submit_cut_reuses_the_receipt() {
    let w = World::new();
    let mut args = research_args(&w);
    args["models"] = json!({"researchExpert":{
        "candidates":[{"provider":"claude","model":"opus","effort":"high"}]}});
    let args = w.write("claude-research.json", &args);
    w.write("zodchi/flow.json", &json!({"claude":true}));
    let auth = w.write("claude/fake-auth.json", &json!({}));
    w.write("claude/answers/ask-q1.json", &research_answer());
    let fake = checkout().join("scripts/e2e/fake-claude.mjs");
    let extra = [
        ("ZODCHI_CLAUDE_BIN", fake.to_str().unwrap()),
        ("FAKE_CLAUDE_HOME", auth.parent().unwrap().to_str().unwrap()),
        ("ZODCHI_FLOW_CUT", "submit ask q1"),
    ];
    w.flow_env(&["research", "--args", args.to_str().unwrap()], &extra)
        .code(CUT_EXIT);
    let id = w.one_run("research");
    let dir = w.run(&id);
    let events = dir.join("events.jsonl");
    let before = jsonl(&events);
    let intent = before
        .iter()
        .find(|row| row["step"] == "ask q1" && row["kind"] == "intent")
        .unwrap();
    assert_eq!(intent["executor"], "claude");
    let key = intent["key"].as_str().unwrap();
    let receipt = dir.join("claude").join(key).join("final.json");
    let saved = fs::read(&receipt).unwrap();
    assert_eq!(read_json(&receipt)["status"], "succeeded");
    assert!(!before
        .iter()
        .any(|row| row["step"] == "ask q1" && row["kind"] == "done"));
    let resumed = w.flow_env(&["research", "--resume", &id], &extra[..2]);
    assert_eq!(resumed.code(2).result["status"], "waiting");
    assert_eq!(fs::read(receipt).unwrap(), saved);
    let turns: Vec<_> = jsonl(&w.dir.join("claude/calls.jsonl"))
        .into_iter()
        .filter(|row| row["kind"] == "call")
        .map(|row| row["step"].clone())
        .collect();
    assert_eq!(turns, ["preflight", "ask q1"]);
    assert_eq!(w.steps(), ["constraints"]);
    let after = jsonl(&events);
    assert_eq!(
        after
            .iter()
            .filter(|row| row["step"] == "ask q1" && row["kind"] == "intent")
            .count(),
        1
    );
    assert_eq!(
        after
            .iter()
            .filter(|row| row["step"] == "ask q1" && row["kind"] == "done")
            .count(),
        1
    );
}
