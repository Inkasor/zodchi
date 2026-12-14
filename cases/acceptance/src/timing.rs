//! Budget observations of the real local check/apply/run boundaries.
use crate::lab::*;
use serde_json::{json, Value};

fn measure(row: &Value) {
    let timing = &row["timing"];
    for key in ["prepareMs", "checksMs", "cleanupMs", "elapsedMs"] {
        assert!(
            timing[key].as_u64().is_some(),
            "expected a measured duration for {key}"
        );
    }
    let sum = ["prepareMs", "checksMs", "cleanupMs"]
        .iter()
        .map(|key| timing[key].as_u64().unwrap())
        .sum::<u64>();
    assert!(sum <= timing["elapsedMs"].as_u64().unwrap() + 2);
    assert!(timing["dependenciesMs"].is_null());
}

pub fn run() {
    scenario(
        "A manual check and ready patch measure clone, command and cleanup without a model",
        &[615],
        || {
            let l = Lab::greeting("valid");
            let check = l.project(&["check", PROFILE]).ok_json();
            assert_eq!(check["mode"], "check");
            measure(&check);
            let file = l.dir.join("ready.json");
            put(
                &file,
                json!({"edits":[{"file":"app/greet.js","old":"'hello'","new":"'hi'"}]}).to_string(),
            );
            let patch = l
                .project(&["apply", PROFILE, file.to_str().unwrap()])
                .ok_json();
            measure(&patch);
            assert_eq!(patch["mode"], "apply");
            assert!(patch["usage"].is_null());
            assert!(l.calls().is_empty());
            assert_eq!(l.read("app/greet.js"), GREET);
            l.clean();
        },
    );
    scenario(
        "Failed checks retain their own timings without reporting unexecuted phases",
        &[616],
        || {
            let l = Lab::greeting("greeting");
            let out = l.project(&["check", PROFILE]);
            out.fail();
            let row: Value = serde_json::from_str(out.stdout.trim()).unwrap();
            measure(&row);
            assert_eq!(row["failure"], "checks");
            assert_eq!(row["cleanup"], true);
            assert_eq!(row["ok"], false);
            assert!(!out.stdout.contains("hidden-log-text"));
            let bad = l.project(&[
                "apply",
                PROFILE,
                l.dir.join("absent-patch.json").to_str().unwrap(),
            ]);
            bad.fail();
            let row: Value = serde_json::from_str(bad.stdout.trim()).unwrap();
            assert!(row["timing"]["elapsedMs"].as_u64().is_some());
            for k in ["prepareMs", "checksMs", "cleanupMs", "dependenciesMs"] {
                assert!(row["timing"][k].is_null());
            }
            l.clean();
        },
    );
}
