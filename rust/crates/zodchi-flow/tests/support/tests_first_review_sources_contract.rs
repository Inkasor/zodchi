use super::{fixture, manifest, red_ref, start_with_cut, writer_patch, IMPLEMENTATION, SOURCE};
use serde_json::json;
use std::fs;

#[test]
fn ready_red_source_is_attached_on_initial_and_same_candidate_reviews() {
    let (f, raw) = fixture(false, false);
    let id = start_with_cut(&f, &raw, "tests-first red ref");
    let red = f.git(&["rev-parse", &red_ref(&id)]);
    let test_path = "tests/contract.rs";
    fs::remove_file(f.root().join("artifacts").join("contract.rs")).unwrap();

    writer_patch(&f, &red, SOURCE, IMPLEMENTATION);
    for n in 1..=2 {
        f.answer(
            &format!("review {n}"),
            json!({
                "verdict": "blocked", "summary": "Need separate verification evidence",
                "findings": [], "notVerified": ["Separate verification"], "gaps": []
            }),
        );
    }
    let first = f.resume(&id).expect_code(2).json();
    assert_eq!(first["stoppedAt"], "review gaps");
    let run = manifest(&f, &id);
    assert_eq!(run["base"], red);
    assert_eq!(run["seed"], red);
    assert_eq!(run["inputs"]["args"]["files"], json!([SOURCE]));

    f.reply(&id, "g1-0: review again").expect_code(0);
    let second = f.resume(&id).expect_code(2).json();
    assert_eq!(second["stoppedAt"], "review gaps");

    let turns = f.turns();
    for step in ["review 1", "review 2"] {
        let turn = turns.iter().find(|turn| turn["step"] == step).unwrap();
        let prompt = turn["prompt"].as_str().unwrap();
        let mapping = format!("tests-first-context-1.txt: {test_path}");
        assert_eq!(prompt.matches(&mapping).count(), 1, "{step}");
        assert_eq!(
            prompt.matches("assert_eq!(fixture::answer(), 42);").count(),
            1,
            "{step}"
        );
    }
    assert_eq!(
        manifest(&f, &id)["automaticReviewContext"],
        run["automaticReviewContext"]
    );
}

#[test]
fn a_frozen_source_cannot_be_an_initial_write_claim() {
    let (f, mut raw) = fixture(false, false);
    let test_path = "tests/contract.rs";
    raw["files"] = json!([SOURCE, test_path]);
    let head = f.git(&["rev-parse", "HEAD"]);

    let out = f.start("code-package", raw);
    assert_ne!(out.code, 0);
    let result = out.json();
    assert!(result["refused"].as_str().is_some());
    assert!(result.get("runId").is_none());
    let flows = f.root().join("zodchi").join("flows");
    assert!(!flows.exists() || fs::read_dir(flows).unwrap().next().is_none());
    assert!(!f.root().join("codex").join("fake-turns.jsonl").exists());
    assert_eq!(f.git(&["rev-parse", "HEAD"]), head);
}
