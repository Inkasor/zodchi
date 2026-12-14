//! The worker uses real journals. Its filesystem port injects OS error codes
//! and records requested delays without waiting two seconds per retry.
use crate::lab::{gateway_client::decisions, *};
use serde_json::json;

fn trace(error: i32, failures: Option<usize>) -> Vec<String> {
    let l = Lab::gateway();
    let mut data = json_file(l.path("sandbox.json"));
    data["error"] = json!(error);
    data["failures"] = json!(failures);
    l.write("sandbox.json", data.to_string());
    l.queue("try", &decisions());
    let out = l.launch(&mut l.work_cmd("try", true), &[]);
    let final_record = json_file(l.job("try").join("final.json"));
    if failures.is_some() {
        out.ok();
        assert_eq!(final_record["status"], "succeeded", "{final_record}");
    } else {
        out.fail();
        assert_eq!(final_record["status"], "failed");
        assert!(final_record["error"]
            .as_str()
            .unwrap()
            .contains(&format!("os error {error}")));
        assert!(!l.path("config.txt").exists());
    }
    l.read("renames.log").lines().map(str::to_string).collect()
}
pub fn run() {
    scenario(
        "Transient storage errors recover after eleven failures",
        &[491],
        || {
            for code in [5, 32, 33] {
                let mut expected = Vec::new();
                for ms in [10, 20, 40, 80, 160, 250, 250, 250, 250, 250, 250] {
                    expected.push(format!("error {code}"));
                    expected.push(format!("wait {ms}"));
                }
                expected.push(String::from("ok"));
                assert_eq!(trace(code, Some(11)), expected);
            }
        },
    );
    scenario(
        "Each failed journal write stops at two seconds",
        &[492],
        || {
            for code in [5, 32, 33] {
                let mut one = Vec::new();
                let mut left = 2000;
                let mut delay = 10;
                while left > 0 {
                    one.push(format!("error {code}"));
                    one.push(format!("wait {}", delay.min(left)));
                    left -= delay.min(left);
                    delay = (delay * 2).min(250);
                }
                one.push(format!("error {code}"));
                // Both the transition to running and the final record mirror fail.
                assert_eq!(trace(code, None), [one.clone(), one].concat());
            }
        },
    );
    scenario(
        "Hard storage errors never retry an individual write",
        &[493],
        || {
            for code in [2, 3, 17, 112] {
                assert_eq!(trace(code, None), vec![format!("error {code}"); 2]);
            }
        },
    );
}
