use super::{attempt_output_places, CheckOutputStyle, Result};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use zodchi_flow_engine::{
    checks::{self, ProjectPaths},
    journal::Journal,
};

const TREE: &str = "0123456789abcdef0123456789abcdef01234567";
const ID: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    paths: ProjectPaths,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "package-check-output").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        let paths = ProjectPaths::from_top(&home, repo.to_str().unwrap()).unwrap();
        Self { root, home, paths }
    }

    fn journal(&self) -> Journal {
        Journal::create(&self.home, "package-check-output", &json!({})).unwrap()
    }

    fn storage(&self, lane: u32) -> [PathBuf; 2] {
        let slug = self.paths.cache.file_name().unwrap();
        if lane == 1 {
            [self.paths.check_root().join(slug), self.paths.cache.clone()]
        } else {
            [
                self.home
                    .join("flow-checks-slots")
                    .join(lane.to_string())
                    .join(slug)
                    .join("workspace"),
                self.home
                    .join("flow-cache-slots")
                    .join(lane.to_string())
                    .join(slug),
            ]
        }
    }

    fn base(&self) -> Vec<(String, &'static str)> {
        let mut places = vec![(self.home.display().to_string(), "<home>")];
        places.extend(self.paths.private_places());
        places
    }

    fn result(&self, log_name: &str) -> Value {
        json!({
            "ok": false,
            "tree": TREE,
            "checkout": self.storage(1)[0].join("checkout"),
            "evidence": [{
                "source": "checks", "command": "exit 1", "exitCode": 1,
                "log": self.root.join("logs").join(log_name),
            }],
        })
    }

    fn places(
        &self,
        journal: &Journal,
        step: Option<&str>,
        result: &Value,
        style: CheckOutputStyle,
    ) -> Result<Vec<(String, &'static str)>> {
        attempt_output_places(
            journal.events(),
            step,
            result,
            self.base(),
            &self.paths.private_places(),
            style,
            |step, attempt, tree| {
                self.paths
                    .recorded_check_paths(journal, step, attempt, tree)
            },
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn record(journal: &mut Journal, step: &str, attempt: u32, lane: Option<Value>, result: &Value) {
    let mut intent = json!({
        "kind": "intent", "step": step, "round": 1, "attempt": attempt,
        "effect": "run checks", "tree": TREE, "workspaceId": ID,
    });
    if let Some(lane) = lane {
        intent["workspaceSlot"] = lane;
    }
    journal.append(intent).unwrap();
    journal
        .append(json!({
            "kind": "done", "step": step, "round": 1, "attempt": attempt,
            "result": result,
        }))
        .unwrap();
}

#[test]
fn shared_preserves_place_order_and_both_checkout_aliases() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let result = f.result("checks-1.log");
    journal
        .append(json!({
            "kind": "check slot acquired", "step": "checks 1", "round": 1,
            "attempt": 3, "slot": 2,
        }))
        .unwrap();
    record(&mut journal, "checks 1", 3, None, &result);

    for (style, label) in [
        (CheckOutputStyle::OrdinaryFix, "<tmp>"),
        (CheckOutputStyle::Candidate, "<candidate>"),
    ] {
        let mut expected = f.base();
        expected.push((result["checkout"].as_str().unwrap().to_string(), label));
        assert_eq!(
            f.places(&journal, Some("checks 1"), &result, style)
                .unwrap(),
            expected
        );
    }
}

#[test]
fn historical_results_use_their_own_workspace_and_cache_without_a_checkout() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let old = f.result("checks-1.log");
    let next = f.result("checks-retry-2.log");
    record(&mut journal, "checks 1", 3, Some(json!(2)), &old);
    record(&mut journal, "checks 1", 7, Some(json!(3)), &next);

    let mut screened = Vec::new();
    for (result, lane) in [(&old, 2), (&next, 3)] {
        let [parent, cache] = f.storage(lane);
        let checkout = parent.join("checkout");
        let places = f
            .places(&journal, None, result, CheckOutputStyle::Candidate)
            .unwrap();
        let mut expected = vec![
            (checkout.display().to_string(), "<candidate>"),
            (parent.display().to_string(), "<check-workspace>"),
            (cache.display().to_string(), "<cache>"),
        ];
        expected.extend(f.base());
        assert_eq!(places, expected);

        let output = format!(
            "checkout {}\nworkspace {}\ncache {}",
            checkout.display(),
            parent.display(),
            cache.display()
        );
        let text = checks::sanitize(&output, &places);
        assert!(text.contains("checkout <candidate>"), "{text}");
        assert!(text.contains("workspace <check-workspace>"), "{text}");
        assert!(text.contains("cache <cache>"), "{text}");
        screened.push(text);

        assert!(!parent.exists());
        assert!(!cache.exists());
    }
    assert_eq!(screened[0], screened[1]);
}

#[test]
fn a_step_hint_disambiguates_receipts_but_invalid_lane_metadata_is_not_legacy() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let result = f.result("checks-1.log");
    record(&mut journal, "checks 1", 3, Some(json!(2)), &result);
    record(&mut journal, "checks 1.1", 7, Some(Value::Null), &result);

    assert!(f
        .places(&journal, None, &result, CheckOutputStyle::Candidate)
        .is_err());
    assert_eq!(
        f.places(
            &journal,
            Some("checks 1"),
            &result,
            CheckOutputStyle::Candidate,
        )
        .unwrap()[0],
        (
            f.storage(2)[0].join("checkout").display().to_string(),
            "<candidate>",
        )
    );
    for step in ["checks 1.1", "checks 1.2"] {
        assert!(f
            .places(&journal, Some(step), &result, CheckOutputStyle::Candidate)
            .is_err());
    }
}

#[test]
fn malformed_receipt_identity_does_not_reach_the_resolver() {
    let f = Fixture::new();
    let result = f.result("checks-1.log");

    for (step, attempt) in [
        ("", json!(1)),
        ("checks 1", json!("1")),
        ("checks 1", json!(1.0)),
        ("checks 1", json!(-1)),
        ("checks 1", json!(u64::from(u32::MAX) + 1)),
    ] {
        let events = [json!({
            "kind": "done", "step": step, "attempt": attempt, "result": result,
        })];
        assert!(attempt_output_places(
            &events,
            None,
            &result,
            f.base(),
            &f.paths.private_places(),
            CheckOutputStyle::Candidate,
            |_, _, _| panic!("invalid identity must not reach the resolver"),
        )
        .is_err());
    }
}

#[test]
fn a_result_without_command_evidence_keeps_its_existing_places() {
    let f = Fixture::new();
    let mut result = f.result("checks-1.log");
    result["evidence"] = json!([]);
    let mut expected = f.base();
    expected.push((
        result["checkout"].as_str().unwrap().to_string(),
        "<candidate>",
    ));
    assert_eq!(
        attempt_output_places(
            &[],
            None,
            &result,
            f.base(),
            &f.paths.private_places(),
            CheckOutputStyle::Candidate,
            |_, _, _| panic!("no command evidence needs no receipt lookup"),
        )
        .unwrap(),
        expected
    );
}
