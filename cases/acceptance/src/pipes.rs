//! Read and write through a real job, including payloads above a pipe buffer.
use crate::lab::{gateway_client::claude, *};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
const MIB: usize = 1024 * 1024;

fn streamed(mode: &str, bytes: usize, seconds: f64) -> (Value, Duration) {
    let l = Lab::gateway();
    put(l.dir.join("stream-mode"), mode);
    let mut request = claude();
    request["role"]["timeoutMin"] = json!(seconds / 60.0);
    request["prompt"] = json!("i".repeat(bytes));
    l.queue("pipes", &request);
    let start = Instant::now();
    l.launch(&mut l.work_cmd("pipes", false), &[]).ok();
    let elapsed = start.elapsed();
    (json_file(l.job("pipes").join("final.json")), elapsed)
}
pub fn run() {
    scenario(
        "Fixture starts through an ordinary provider call",
        &[531],
        || {
            let l = Lab::gateway();
            assert_eq!(l.once().ok_json()["text"], "OK");
            assert_eq!(read(l.dir.join("answer.stdin")), "prompt");
        },
    );
    scenario(
        "Two MiB can be transmitted in both directions concurrently",
        &[532],
        || {
            let (job, _) = streamed("duplex", 2 * MIB, 20.0);
            assert_eq!(job["status"], "succeeded", "{}", job["error"]);
            let text = job["result"]["text"].as_str().unwrap();
            assert_eq!(text.bytes().filter(|&b| b == b'#').count(), 2 * MIB);
            assert!(text.ends_with(&format!("<received {}>", 2 * MIB)));
        },
    );
    scenario(
        "Nonzero exit rejects a reply even with stdout",
        &[533],
        || {
            let (job, _) = streamed("failure", 4, 20.0);
            assert_eq!(job["status"], "failed");
            assert_eq!(job["error"], "provider");
        },
    );
    scenario("Deadline also covers a blocked stdin", &[534], || {
        let (job, elapsed) = streamed("blocked", 2 * MIB, 0.5);
        assert_eq!(job["status"], "failed");
        assert_eq!(job["error"], "timeout");
        assert!(
            elapsed >= Duration::from_millis(500) && elapsed < Duration::from_secs(10),
            "{elapsed:?}"
        );
    });
    scenario(
        "Five MiB of output exceeds the four MiB limit before timeout",
        &[535],
        || {
            let (job, elapsed) = streamed("flood", 0, 20.0);
            assert_eq!(job["status"], "failed");
            assert_eq!(job["error"], "output_limit");
            assert!(elapsed < Duration::from_secs(20));
        },
    );
}
