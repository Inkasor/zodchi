use crate::lab::codex_client::request;
use crate::lab::gateway_client::*;
use crate::lab::*;
use serde_json::{json, Value};

const PNG16: &str = "iVBORw0KGgoAAAAAAAAAAA==";

fn role(value: Value) -> Value {
    let mut req = request();
    req["role"] = value;
    req
}

fn kind_role(kind: &str, web: bool) -> Value {
    role(json!({"kind":kind,"model":"m1","effort":"high","timeoutMin":0.5,"webSearch":web}))
}

fn generated(data: &str) -> Value {
    json!({"notes":[{"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"imageGeneration","status":"completed","result":data}}}]})
}

fn succeeded(job: &Value) {
    assert_eq!(job["status"], "succeeded", "{job}");
}

fn refused(job: &Value, error: &str) {
    assert_eq!(job["status"], "failed", "{job}");
    assert!(
        job["error"].as_str().is_some_and(|e| e.contains(error)),
        "{job}"
    );
}

fn args(l: &Lab, key: &str) -> Vec<String> {
    serde_json::from_value(l.capture(key, "client.json")).unwrap()
}

fn has(all: &[String], wanted: &str) -> bool {
    all.iter().any(|s| s == wanted)
}

pub fn run() {
    scenario("codex settings keep tools closed", &[447], || {
        let l = Lab::gateway();
        succeeded(&l.codex("close-text", &kind_role("text", false), json!({})));
        let text = args(&l, "close-text");
        for wanted in [
            r#"web_search="disabled""#,
            r#"approval_policy="never""#,
            "features.shell_tool=false",
            "features.image_generation=false",
        ] {
            assert!(has(&text, wanted), "missing {wanted}");
        }
        succeeded(&l.codex("close-image", &kind_role("image", true), generated(PNG16)));
        let image = args(&l, "close-image");
        assert!(has(&image, r#"web_search="live""#));
        assert!(has(&image, "features.image_generation=true"));
        assert!(!has(&image, "features.image_generation=false"));
    });

    scenario("codex timeout is measured in minutes", &[448], || {
        let l = Lab::gateway();
        let time = |r: Value| l.observe(json!({"op":"codex-time","role":r}));
        for (r, nanos) in [
            (json!({}), 1_800_000_000_000u64),
            (json!({"timeoutMs":5}), 1_800_000_000_000),
            (json!({"timeoutMin":0}), 0),
            (json!({"timeoutMin":0.0078125}), 468_750_000),
            (json!({"timeoutMin":1.5}), 90_000_000_000),
            (json!({"timeoutMin":1440}), 86_400_000_000_000),
        ] {
            assert_eq!(time(r), json!({"Ok":nanos}));
        }
        let invalid = [
            json!(null),
            json!("5"),
            json!(true),
            json!(-0.001),
            json!(1440.001),
        ];
        for (i, value) in invalid.iter().enumerate() {
            assert_eq!(
                time(json!({"timeoutMin":value})),
                json!({"Err":"codex: invalid timeout"})
            );
            let req = role(json!({"kind":"text","model":"m1","effort":"high","timeoutMin":value}));
            let job = l.codex(&format!("bad-time-{i}"), &req, json!({}));
            refused(&job, "codex: invalid timeout");
        }
        succeeded(&l.codex("good-time", &request(), json!({})));
    });

    scenario(
        "codex generation is enabled only for image kind",
        &[449],
        || {
            let l = Lab::gateway();
            let enabled = |key: &str| -> Vec<String> {
                args(&l, key)
                    .into_iter()
                    .filter(|s| s.ends_with("=true"))
                    .collect()
            };
            let others = [
                json!({"model":"m1","effort":"high","timeoutMin":0.5}),
                json!({"kind":null,"model":"m1","effort":"high","timeoutMin":0.5}),
                json!({"kind":"text","webSearch":true,"model":"m1","effort":"high","timeoutMin":0.5}),
                json!({"kind":"Image","model":"m1","effort":"high","timeoutMin":0.5}),
                json!({"kind":["image"],"model":"m1","effort":"high","timeoutMin":0.5}),
            ];
            for (i, other) in others.into_iter().enumerate() {
                let key = format!("other-kind-{i}");
                l.codex(&key, &role(other), json!({}));
                assert!(enabled(&key).is_empty());
                assert!(has(&args(&l, &key), "features.image_generation=false"));
            }
            succeeded(&l.codex("image-kind", &kind_role("image", false), generated(PNG16)));
            assert_eq!(
                enabled("image-kind"),
                [
                    "features.image_generation=true",
                    "features.code_mode_host=true"
                ]
            );
        },
    );

    scenario("codex outcome keeps only the current turn", &[450], || {
        let l = Lab::gateway();
        let note = |method: &str, params: Value| json!({"method":method,"params":params});
        let notes = vec![
            note(
                "item/completed",
                json!({"threadId":"th","turnId":"tu","item":{"type":"agentMessage","text":"yes"}}),
            ),
            note(
                "item/completed",
                json!({"threadId":"th","turnId":"other","item":{"type":"agentMessage","text":"no"}}),
            ),
            note(
                "item/completed",
                json!({"threadId":"th","turnId":"tu","item":{"type":"agentMessage","phase":"commentary","text":"draft"}}),
            ),
            note(
                "thread/tokenUsage/updated",
                json!({"threadId":"th","turnId":"tu","tokenUsage":{"total":{"inputTokens":10,"cachedInputTokens":4,"outputTokens":3}}}),
            ),
            note(
                "model/rerouted",
                json!({"threadId":"th","turnId":"tu","toModel":"m2"}),
            ),
        ];
        let job = l.codex("outcome", &request(), json!({"notes":notes}));
        succeeded(&job);
        assert_eq!(job["result"]["text"], "yes");
        assert_eq!(
            &job["tokens"],
            &json!({
                "inputTokens":10,
                "outputTokens":3,
                "cachedInputTokens":4,
                "cacheWriteInputTokens":null,
                "reasoningOutputTokens":null,
                "totalTokens":null,
                "cacheCreationInputTokens":null
            })
        );
        assert_eq!(&job["actualModels"], &json!(["m1", "m2"]));
        let turn = &job["result"]["turns"][0];
        assert_eq!(turn["turnId"], "tu");
        assert_eq!(turn["model"], "m2");
        assert_eq!(turn["requestCount"], 1);
        assert_eq!(turn["inputUnits"], 10);
        assert_eq!(turn.get("reasoningUnits"), Some(&Value::Null));
    });

    scenario(
        "codex attachments and image bytes are checked",
        &[451],
        || {
            let l = Lab::gateway();
            let attached = |images: Value| {
                let mut req = request();
                req["images"] = images;
                req
            };
            succeeded(&l.codex("no-images", &attached(Value::Null), json!({})));
            let turn = l.capture("no-images", "turn.json");
            assert_eq!(turn["input"].as_array().map(Vec::len), Some(1));
            put(l.job("exe-image").join("in-0.exe"), b"invalid");
            let exe = attached(json!([image(0, "exe", b"invalid")]));
            refused(
                &l.codex("exe-image", &exe, json!({})),
                "codex: invalid image type",
            );
            let object = attached(json!({}));
            refused(
                &l.codex("object-images", &object, json!({})),
                "codex: invalid images",
            );

            let mut png = vec![0x89u8, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
            png.resize(16, 0);
            put(l.job("png-input").join("in-0.png"), &png);
            let req = attached(json!([image(0, "png", &png)]));
            succeeded(&l.codex("png-input", &req, json!({})));
            let turn = l.capture("png-input", "turn.json");
            assert!(turn["input"].as_array().unwrap().iter().any(|item| {
                item["type"] == "localImage"
                    && item["path"]
                        .as_str()
                        .is_some_and(|p| p.ends_with("in-0.png"))
            }));

            let output = kind_role("image", false);
            succeeded(&l.codex("png-output", &output, generated(PNG16)));
            let short = l.codex("short-output", &output, generated("iVBORw0KGgo="));
            refused(&short, "codex: image content unreachable");
        },
    );
}
