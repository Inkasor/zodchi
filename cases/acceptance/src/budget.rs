//! Replay real policy through the public measurement evaluator at its two exact thresholds.
use crate::lab::*;
use serde_json::{json, Value};
pub fn run() {
    scenario(
        "The engine accepts 5s and 1s, then rejects the next millisecond separately",
        &[614],
        || {
            let lab = Lab::new();
            let root = source();
            let frames = json_file(root.join("config/frames.json"))["frames"].clone();
            let baseline = json_file(root.join("config/baseline.json"));
            for (compile, hot, fail) in [
                (5000, 1000, ""),
                (5001, 500, "edit_build_ms"),
                (4000, 1001, "hot_check_ms"),
            ] {
                let mut measured = baseline.clone();
                measured["edit_build_ms"] = json!(compile);
                // This fixture checks the legacy single measurement at its exact boundary.
                // Replaying the archive's unrelated three timings would replace this synthetic value.
                measured.as_object_mut().unwrap().remove("hot_check_runs");
                measured["hot_check_ms"] = json!(hot);
                let input = json!({"frames":frames,"baseline":baseline,"measured":measured,"row":{"baseline":true}});
                let mut c = lab.product("node");
                c.arg(root.join("scripts/gate.mjs"))
                    .arg("--evaluate")
                    .env("PATH", lab.minimal_path());
                let out = lab.launch(&mut c, input.to_string().as_bytes());
                let obj: Value = serde_json::from_str(&out.stdout).unwrap();
                if fail.is_empty() {
                    assert_eq!(out.code, 0);
                    assert_eq!(obj["verdict"], "green");
                } else {
                    assert_eq!(out.code, 1, "{fail} budget was not enforced");
                    assert_eq!(obj["verdict"], "refused");
                    assert_eq!(obj["breaches"][0]["frame"], fail);
                }
            }
        },
    );
}
