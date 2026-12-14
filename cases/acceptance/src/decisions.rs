use crate::lab::gateway_client::*;
use crate::lab::*;
use serde_json::{json, Value};

fn answers() -> String {
    reply(json!({"answers":[{},{}]}))
}
fn sandbox(l: &Lab, data: Value) {
    l.write("sandbox.json", data.to_string());
}
fn wire(l: &Lab, text: &str) {
    sandbox(l, json!({"wire": text}));
}
fn has(l: &Lab, text: &str) -> bool {
    l.read("config.txt").contains(text)
}
fn succeeded(done: &Value) {
    assert_eq!(done["status"], "succeeded");
}
fn failed(done: &Value) -> String {
    assert_eq!(done["status"], "failed");
    let error = done["error"].as_str().expect("error text");
    assert!(!error.is_empty());
    error.to_owned()
}
fn outage(l: &Lab, key: &str, env: Option<&str>) -> Value {
    l.queue(key, &decisions());
    let mut c = l.work_cmd(key, true);
    match env {
        Some(value) => c.env("OPENAI_API_KEY", value),
        None => c.env_remove("OPENAI_API_KEY"),
    };
    l.launch(&mut c, &[]).ok();
    json_file(l.job(key).join("final.json"))
}
fn unquote(line: &str) -> String {
    let inner = line
        .strip_prefix('"')
        .and_then(|l| l.strip_suffix('"'))
        .expect("quoted value");
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next().expect("escaped character") {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'v' => out.push('\u{b}'),
                other => out.push(other),
            },
            '"' => panic!("a bare quote ends the value early"),
            other => out.push(other),
        }
    }
    out
}
fn holds(value: &Value, text: &str) -> bool {
    match value {
        Value::String(s) => s.contains(text),
        Value::Array(a) => a.iter().any(|v| holds(v, text)),
        Value::Object(o) => o.values().any(|v| holds(v, text)),
        _ => false,
    }
}

pub fn run() {
    scenario(
        "decisions stored key wins over the environment fallback",
        &[455],
        || {
            let l = Lab::gateway();
            sandbox(&l, json!({"wire": answers(), "vault": fake_key(2)}));
            succeeded(&l.perform("stored", &decisions()));
            assert!(has(&l, &fake_key(2)));
            assert!(!has(&l, &fake_key(1)));
            assert!(l.read("inherited.txt").is_empty());
            for vault in [None, Some(" "), Some("fake\n")] {
                let l = Lab::gateway();
                sandbox(&l, json!({"wire": answers(), "vault": vault}));
                succeeded(&l.perform("fallback", &decisions()));
                assert!(has(&l, &fake_key(1)));
                assert!(l.read("inherited.txt").is_empty());
                failed(&outage(&l, "no-key", None));
            }
            let l = Lab::gateway();
            let broken = format!("{}\n", fake_key(1));
            failed(&outage(&l, "broken-env", Some(&broken)));
        },
    );

    scenario(
        "decisions key namespace hashes the canonical home path",
        &[456],
        || {
            let l = Lab::gateway();
            succeeded(&l.perform("namespace", &decisions()));
            assert_eq!(
                sha(b"abc"),
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
            let home = l.store.canonicalize().unwrap();
            assert_eq!(
                l.read("service.txt"),
                format!("zodchi-openai-{}", sha(home.to_string_lossy().as_bytes()))
            );
        },
    );

    scenario(
        "decisions slow key store is bounded and a quick one answers",
        &[457],
        || {
            let l = Lab::gateway();
            sandbox(
                &l,
                json!({"wire": answers(), "vault": fake_key(2), "delay": 15000}),
            );
            succeeded(&l.perform("slow", &decisions()));
            assert!(has(&l, &fake_key(1)));
            assert!(!has(&l, &fake_key(2)));
            let quick = Lab::gateway();
            sandbox(&quick, json!({"wire": answers(), "vault": fake_key(2)}));
            succeeded(&quick.perform("quick", &decisions()));
            assert!(has(&quick, &fake_key(2)));
        },
    );

    scenario(
        "decisions refuses secrets without the form of a key",
        &[458],
        || {
            let l = Lab::gateway();
            succeeded(&l.perform("valid", &decisions()));
            assert!(has(&l, &fake_key(1)));
            let zeros = "0".repeat(10);
            let bad_keys = [
                String::new(),
                ["sk-", "short"].concat(),
                format!("pk-{}", "0".repeat(24)),
                format!("sk-{zeros} {zeros}00"),
                format!("sk-{zeros}\"{zeros}00"),
            ];
            for (i, bad) in bad_keys.iter().enumerate() {
                let error = failed(&outage(&l, &format!("bad-{i}"), Some(bad)));
                assert!(!error.contains(&zeros));
                assert!(bad.is_empty() || !error.contains(bad.as_str()));
            }
        },
    );

    scenario(
        "decisions transport config quotes the body on one line",
        &[459],
        || {
            let l = Lab::gateway();
            let prompt = "a\"b\\c\nd\u{1}é\r\t\u{b}\"\\y";
            let mut request = decisions();
            request["prompt"] = json!(prompt);
            succeeded(&l.perform("quoted", &request));
            let text = l.read("config.txt");
            assert_eq!(text.lines().count(), 10);
            let data = text
                .lines()
                .find_map(|line| line.strip_prefix("data-binary = "))
                .expect("body line");
            let body: Value = serde_json::from_str(&unquote(data)).expect("JSON body");
            assert!(holds(&body, prompt));
            let key = fake_key(1);
            assert_eq!(text.lines().filter(|line| line.contains(&key)).count(), 1);
            assert!(has(
                &l,
                &format!("header = \"authorization: Bearer {key}\"")
            ));
            assert!(has(&l, "max-time = 300\n"));
        },
    );

    scenario(
        "decisions fractional minutes round up to seconds",
        &[460],
        || {
            let l = Lab::gateway();
            let mut request = decisions();
            let cases = [(0.001, 1), (1.5, 90), (2.51, 151), (100_000.0, 86_400)];
            for (i, (minutes, seconds)) in cases.into_iter().enumerate() {
                request["role"]["timeoutMin"] = json!(minutes);
                l.perform(&format!("time-{i}"), &request);
                assert!(has(&l, &format!("max-time = {seconds}\n")));
            }
            for (i, minutes) in [0.0, -1.5].into_iter().enumerate() {
                request["role"]["timeoutMin"] = json!(minutes);
                failed(&l.perform(&format!("refused-{i}"), &request));
            }
        },
    );

    scenario(
        "decisions reads the HTTP status after the body",
        &[461],
        || {
            let l = Lab::gateway();
            wire(&l, &answers());
            succeeded(&l.perform("ok", &decisions()));
            wire(&l, "{\"a\":1}\n200");
            let error = failed(&l.perform("object", &decisions()));
            assert!(error.contains("no answers") && error.contains("charged"));
            wire(&l, "line\nmore\n404");
            let error = failed(&l.perform("lines", &decisions()));
            assert!(error.contains("404") && error.contains("not JSON"));
            for (i, text) in ["000", ""].into_iter().enumerate() {
                wire(&l, text);
                let error = failed(&l.perform(&format!("none-{i}"), &decisions()));
                assert!(error.contains("no HTTP status"));
            }
        },
    );

    scenario(
        "decisions envelope keeps probabilities and tokens",
        &[462],
        || {
            let l = Lab::gateway();
            let full = json!({"model":"gpt-6-luna-2026",
            "answers":[{"id":"a","probability":0.1234567890123},
                {"id":"b","probabilities":{"yes":0.25,"no":0.75}}],
            "usage":{"input_tokens":120,"output_tokens":7,
                "input_tokens_details":{"cached_tokens":100,"cache_write_tokens":3}}});
            wire(&l, &reply(full));
            let done = l.perform("full", &decisions());
            succeeded(&done);
            let data = &done["result"]["data"];
            assert_eq!(data["answers"][0]["probability"], json!(0.1234567890123));
            assert_eq!(data["answers"][1]["probabilities"]["no"], json!(0.75));
            assert_eq!(data["model"], json!("gpt-6-luna-2026"));
            let again: Value =
                serde_json::from_str(done["result"]["text"].as_str().unwrap()).unwrap();
            assert_eq!(&again, &data["answers"]);
            assert_eq!(
                done["tokens"],
                json!({"inputTokens":120,"outputTokens":7,"cachedInputTokens":100,
                "cacheCreationInputTokens":3})
            );
            assert_eq!(done["actualModels"], json!(["gpt-6-luna-2026"]));
            wire(&l, &answers());
            let bare = l.perform("bare", &decisions());
            succeeded(&bare);
            assert_eq!(bare["actualModels"], json!([]));
            assert_eq!(bare["tokens"]["inputTokens"], json!(0));
        },
    );

    scenario("decisions envelope refuses broken answers", &[463], || {
        let l = Lab::gateway();
        let cases = [
            (r#"{"answers":[{"probability":1.5}]}"#, 1),
            (r#"{"answers":[{"p":{"probabilities":[0.5,-0.1]}}]}"#, 1),
            (r#"{"answers":[{}]}"#, 2),
            (r#"{"answers":[1]}"#, 1),
            (r#"{"model":"m"}"#, 1),
            (r#"{"answers":[{}],"usage":"x"}"#, 1),
            ("not json", 1),
        ];
        for (i, (text, count)) in cases.into_iter().enumerate() {
            wire(&l, &format!("{text}\n200"));
            let mut request = decisions();
            request["role"]["questions"]
                .as_array_mut()
                .unwrap()
                .truncate(count);
            let error = failed(&l.perform(&format!("broken-{i}"), &request));
            assert!(error.contains("charged"));
        }
    });

    scenario("decisions API errors never show the key", &[464], || {
        let l = Lab::gateway();
        let key = fake_key(1);
        let body = json!({"error":{"message":format!("bad {key}")}});
        wire(&l, &format!("{body}\n401"));
        let refused = failed(&l.perform("refused", &decisions()));
        assert!(refused.contains("401"));
        assert!(!refused.contains("sk-") && !refused.contains("bad"));
        let hint = ["sk", "-ab12...yz"].concat();
        let body = json!({"error":{"message":format!("broken {key} and {hint} end")}});
        wire(&l, &format!("{body}\n500"));
        let error = failed(&l.perform("server", &decisions()));
        assert!(error.contains("broken *** and *** end"));
        assert!(!error.contains("sk-"));
        wire(&l, "\n429");
        let error = failed(&l.perform("empty", &decisions()));
        assert!(error.contains("no message"));
    });
}
