// Сценарии вердикта: настоящий gateway с локальным транспортом вместо платного вызова.
use crate::lab::gateway_client::*;
use crate::lab::*;
use serde_json::{json, Value};

fn respond(l: &Lab, answers: &Value) {
    let wire = reply(json!({"answers": answers}));
    l.write("sandbox.json", json!({"wire": wire}).to_string());
}

fn ask(questions: Value) -> Value {
    let mut request = decisions();
    request["role"]["questions"] = questions;
    request
}

fn done(l: &Lab, key: &str, request: &Value) -> Value {
    let job = l.perform(key, request);
    assert_eq!(job["status"], json!("succeeded"), "{}", job["error"]);
    job["result"].clone()
}

fn body(l: &Lab) -> Value {
    let config = l.read("config.txt");
    let quoted = config
        .lines()
        .find_map(|line| line.strip_prefix("data-binary = "))
        .expect("no body sent");
    let text = serde_json::from_str::<String>(quoted).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn refused(l: &Lab, key: &str, request: &Value) -> String {
    let traces = ["config.txt", "inherited.txt"];
    for name in traces {
        let _ = std::fs::remove_file(l.path(name));
    }
    l.queue(key, request);
    l.launch(&mut l.work_cmd(key, true), &[]);
    let job = json_file(l.job(key).join("final.json"));
    assert_eq!(job["status"], json!("failed"), "{key}");
    for name in traces {
        assert!(!l.path(name).exists(), "{key}: transport was called");
    }
    job["error"].as_str().expect("no error text").to_owned()
}

pub fn run() {
    scenario(
        "verdict rates wrong, unknown and known answers",
        &[467],
        || {
            let l = Lab::gateway();
            let questions = json!([
                {"type": "predicate", "name": "wrong", "expect": true},
                {"type": "predicate", "name": "unknown", "expect": true},
                {"type": "predicate", "name": "known", "expect": true, "known": "open task"},
                {"type": "predicate", "name": "right", "expect": false},
                {"type": "predicate", "name": "unrated"}
            ]);
            let answers = json!([
                {"type": "predicate", "name": "wrong", "probability": 0.1},
                {"type": "predicate", "name": "unknown", "probability": 0.5},
                {"type": "predicate", "name": "known", "probability": 0.5},
                {"type": "predicate", "name": "right", "probability": 0.1},
                {"type": "predicate", "name": "unrated", "probability": 0.5}
            ]);
            respond(&l, &answers);
            let result = done(&l, "rates", &ask(questions));
            assert_eq!(
                result["data"]["verdict"],
                json!({"outcome": "fail", "questions": [
                    {"name": "wrong", "outcome": "fail", "expect": true, "agreement": 0.1},
                    {"name": "unknown", "outcome": "unclear", "expect": true, "agreement": 0.5},
                    {"name": "known", "outcome": "known", "expect": true, "agreement": 0.5,
                        "known": "open task"},
                    {"name": "right", "outcome": "pass", "expect": false, "agreement": 0.9}
                ]})
            );
            let text: Value = serde_json::from_str(result["text"].as_str().unwrap()).unwrap();
            assert_eq!(text, answers);

            respond(&l, &json!([{"name": "a"}]));
            let unrated = done(&l, "unrated", &ask(json!([{"name": "a"}])));
            assert!(unrated["data"].get("verdict").is_none());
        },
    );

    scenario(
        "verdict keeps missing answers unclear and sums choices",
        &[468],
        || {
            let l = Lab::gateway();
            let choices = json!([{"value": "x"}, {"value": "y"}, {"value": "z"}]);
            let questions = json!([
                {"type": "choice", "name": "sum", "choices": choices, "expect": ["x", "y"]},
                {"type": "choice", "name": "partial", "choices": choices, "expect": "x"},
                {"type": "predicate", "name": "absent", "expect": true},
                {"type": "predicate", "name": "open", "expect": true, "known": "open task"}
            ]);
            let answers = json!([
                {"type": "choice", "name": "sum", "probabilities": [
                    {"value": "x", "probability": 0.5},
                    {"value": "y", "probability": 0.4},
                    {"value": "z", "probability": 0.1}]},
                {"type": "choice", "name": "partial", "probabilities": [
                    {"value": "x", "probability": 1.0}]},
                {"type": "predicate", "name": "other", "probability": 1.0},
                {"type": "choice", "name": "open"}
            ]);
            respond(&l, &answers);
            let result = done(&l, "sums", &ask(questions));
            let verdict = &result["data"]["verdict"];
            assert_eq!(verdict["outcome"], json!("unclear"));
            assert_eq!(verdict["questions"][0]["outcome"], json!("pass"));
            assert_eq!(verdict["questions"][0]["agreement"], json!(0.9));
            for (index, outcome) in [(1, "unclear"), (2, "unclear"), (3, "known")] {
                assert_eq!(verdict["questions"][index]["outcome"], json!(outcome));
                assert_eq!(verdict["questions"][index]["agreement"], Value::Null);
            }
        },
    );

    scenario(
        "rubric fields are not sent to the decisions API",
        &[469],
        || {
            let l = Lab::gateway();
            let request = ask(json!([
                {"type": "predicate", "name": "a", "instructions": "A?",
                    "expect": true, "known": "open task"},
                {"type": "choice", "name": "b", "instructions": "B?",
                    "choices": [{"value": "x"}, {"value": "y"}], "expect": "x"}
            ]));
            let before = request.clone();
            done(&l, "rubric", &request);
            let sent = body(&l);
            assert_eq!(sent["model"], json!("gpt-6-luna"));
            assert_eq!(
                sent["questions"],
                json!([
                    {"type": "predicate", "name": "a", "instructions": "A?"},
                    {"type": "choice", "name": "b", "instructions": "B?",
                        "choices": [{"value": "x"}, {"value": "y"}]}
                ])
            );
            assert_eq!(request, before);
            assert_eq!(json_file(l.job("rubric").join("request.json")), before);
        },
    );

    scenario(
        "nothing is spent without paid, a decisions role or questions",
        &[470],
        || {
            let l = Lab::gateway();
            let mut unpaid = decisions();
            unpaid["paid"] = json!(false);
            let error = refused(&l, "unpaid", &unpaid);
            assert!(error.contains("--paid"), "{error}");

            let mut codex = decisions();
            codex["role"]["kind"] = json!("codex");
            let error = refused(&l, "codex", &codex);
            assert!(error.contains("ZODCHI_CODEX_BIN"), "{error}");
            let direct = l.observe(json!({"op":"decisions","request":codex}));
            assert!(direct["Err"].as_str().unwrap().contains("kind"));
            assert!(!l.path("config.txt").exists());
            assert!(!l.dir.join("answer.args").exists());

            let error = refused(&l, "silent", &ask(json!([])));
            assert!(error.contains("questions"), "{error}");
        },
    );

    scenario(
        "images travel as data URLs checked against the request",
        &[471],
        || {
            let l = Lab::gateway();
            let bytes = vec![137u8, 80, 78, 71, 1, 2, 3];
            let mut request = decisions();
            request["images"] = json!([image(0, "png", &bytes)]);
            request["role"]["instructions"] = json!("Judge.");
            put(l.job("image").join("in-0.png"), &bytes);
            done(&l, "image", &request);
            assert!(l
                .read("config.txt")
                .lines()
                .any(|line| line == "max-time = 300"));
            let sent = body(&l);
            assert_eq!(sent["input"][0]["role"], json!("developer"));
            assert_eq!(
                sent["input"][0]["content"],
                json!([{"type": "input_text", "text": "Judge."}])
            );
            let content = &sent["input"][1]["content"];
            assert_eq!(content[0], json!({"type": "input_text", "text": "Which?"}));
            assert_eq!(
                content[1]["image_url"],
                json!("data:image/png;base64,iVBORwECAw==")
            );
            assert_eq!(sent["questions"], request["role"]["questions"]);

            request["images"][0]["sha256"] = json!("0".repeat(64));
            put(l.job("digest").join("in-0.png"), &bytes);
            refused(&l, "digest", &request);
            request["images"][0]["ext"] = json!("exe");
            put(l.job("extension").join("in-0.png"), &bytes);
            refused(&l, "extension", &request);
        },
    );
}
