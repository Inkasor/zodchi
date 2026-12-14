use crate::lab::{
    gateway_client::{claude, success},
    *,
};
use serde_json::{json, Value};

pub fn run() {
    scenario(
        "Claude results have the common receipt and token fields",
        &[472],
        || {
            let l = Lab::gateway();
            let mut response = success("OK");
            response["usage"] =
                json!({"input_tokens":1,"output_tokens":2,"cache_read_input_tokens":3});
            put(l.dir.join("answer.reply"), response.to_string());
            let job = l.perform("answer", &claude());
            assert_eq!(job["status"], "succeeded");
            let mut result = job["result"].clone();
            assert!(result
                .as_object_mut()
                .unwrap()
                .remove("durationMs")
                .unwrap()
                .is_u64());
            assert_eq!(result, json!({"text":"OK","data":null}));
            assert_eq!(
                job["tokens"],
                json!({"inputTokens":1,"outputTokens":2,"cachedInputTokens":3,"cacheCreationInputTokens":null})
            );
            assert_eq!(job["actualModels"], json!(["sonnet"]));
        },
    );
    scenario(
        "Claude jobs use positive durations in minutes and reject invalid values",
        &[473],
        || {
            let l = Lab::gateway();
            for (i, (value, ns)) in [
                (None, 1_800_000_000_000_u64),
                (Some(json!(0.5)), 30_000_000_000),
                (Some(json!(1.5)), 90_000_000_000),
                (Some(json!(1440)), 86_400_000_000_000),
                (Some(json!(1e-300)), 1),
            ]
            .into_iter()
            .enumerate()
            {
                let mut request = claude();
                let role = &mut request["role"];
                if let Some(value) = value {
                    role["timeoutMin"] = value;
                } else {
                    role.as_object_mut().unwrap().remove("timeoutMin");
                }
                assert_eq!(
                    l.observe(json!({"op":"claude-time","role":role})),
                    json!({"Ok":ns})
                );
                let job = l.perform(&format!("valid-{i}"), &request);
                if ns == 1 {
                    assert_eq!(job["error"], "timeout");
                } else {
                    assert_eq!(job["status"], "succeeded", "{job}");
                }
            }
            for (i, v) in [
                json!(0),
                json!(-1),
                json!(1440.5),
                json!(1e300),
                json!("5"),
                Value::Null,
            ]
            .into_iter()
            .enumerate()
            {
                let mut request = claude();
                request["role"]["timeoutMin"] = v;
                let job = l.perform(&format!("invalid-{i}"), &request);
                assert_eq!(job["status"], "failed");
                assert!(job["error"].as_str().unwrap().contains("timeoutMin"));
            }
        },
    );
    scenario(
        "Claude work requires explicit Boolean permission",
        &[474],
        || {
            for (data, grant) in [
                (json!({"claudeExperts":true}), true),
                (json!({"claude":true}), true),
                (json!({"claude":"true"}), false),
                (json!({}), false),
            ] {
                let l = Lab::gateway();
                put(l.store.join("flow.json"), data.to_string());
                let job = l.perform("permission", &claude());
                assert_eq!(l.dir.join("answer.args").exists(), grant);
                if grant {
                    assert_eq!(job["status"], "succeeded");
                } else {
                    assert_eq!(job["status"], "failed");
                    assert_eq!(job["error"], "claude is not enabled in flow.json");
                }
            }
        },
    );
}
