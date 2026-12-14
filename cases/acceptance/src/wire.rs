use crate::lab::codex_client::request;
use crate::lab::*;
use serde_json::{json, Value};

const INVALID: &str = "codex: invalid frame";
const LIMIT: &str = "codex: output limit";
const EXITED: &str = "codex: process exited";
const SAFETY: &str = "This content was flagged for possible cybersecurity risk.";
const BAD: [&str; 6] = [
    "[]",
    "{",
    r#"{"id":"x","result":1}"#,
    r#"{"id":1}"#,
    r#"{"jsonrpc":"2.0"}"#,
    r#"{"method":5}"#,
];

fn frames(l: &Lab, stream: &str, limit: usize, total: usize) -> Vec<Value> {
    let events = l.observe(json!({"op":"frames","stream":stream,"limit":limit,"total":total}));
    events.as_array().unwrap().clone()
}

fn failed(l: &Lab, key: &str, dialogue: Value) -> String {
    let job = l.codex(key, &request(), dialogue);
    assert_eq!(job["status"], "failed", "{key}");
    job["error"].as_str().unwrap().to_owned()
}

fn succeeded(l: &Lab, key: &str, dialogue: Value) {
    let job = l.codex(key, &request(), dialogue);
    assert_eq!(job["status"], "succeeded", "{key}: {}", job["error"]);
    assert_eq!(job["result"]["text"], "OK");
}

pub fn run() {
    scenario(
        "codex frames are decoded by type and bad frames fail the job",
        &[442],
        || {
            let l = Lab::gateway();
            let valid = [
                (
                    r#"{"id":3,"result":{"ok":true}}"#,
                    json!({"id":3,"result":{"ok":true}}),
                ),
                (
                    r#"{"id":4,"result":null,"error":{"code":-32600}}"#,
                    json!({"id":4,"error":{"code":-32600}}),
                ),
                (
                    r#"{"id":"s1","method":"item/tool/call","params":{}}"#,
                    json!({"request":"item/tool/call","id":"s1"}),
                ),
                (
                    r#"{"id":null,"method":"turn/completed","params":{"turn":{"id":"t"}}}"#,
                    json!({"notice":"turn/completed","params":{"turn":{"id":"t"}}}),
                ),
            ];
            for (line, event) in valid {
                let got = frames(&l, &format!("{line}\n"), 1024, 4096);
                assert_eq!(got, vec![event, json!({"end":EXITED})], "{line}");
            }
            for (i, bad) in BAD.iter().enumerate() {
                let line = format!("{bad}\n");
                let got = frames(&l, &line, 1024, 4096);
                assert_eq!(got.last(), Some(&json!({"end":INVALID})), "{bad}");
                let error = failed(&l, &format!("bad-{i}"), json!({"raw":line}));
                assert_eq!(error, INVALID, "{bad}");
            }
            assert_eq!(failed(&l, "bad", json!({"raw":"garbage\n"})), INVALID);
        },
    );

    scenario("codex output lines are bounded", &[443], || {
        let l = Lab::gateway();
        for (stream, expected) in [
            ("ab\ncd", json!(["ab", "cd", null])),
            ("abcd\n", json!(["abcd", null])),
            ("abcdef\n", json!([{"error":LIMIT}])),
        ] {
            let got = l.observe(json!({"op":"lines","stream":stream,"limit":4}));
            assert_eq!(got, expected, "{stream:?}");
        }
        let long = "x".repeat((32 << 20) + 1);
        assert_eq!(failed(&l, "big", json!({"raw":long})), LIMIT);
        succeeded(&l, "ok", json!({}));
    });

    scenario("codex reader delivers frames and then ends", &[444], || {
        let l = Lab::gateway();
        let text = [
            r#"{"method":"a","params":{}}"#,
            "\r",
            r#"{"id":1,"result":{}}"#,
            "",
        ]
        .join("\n");
        assert_eq!(
            frames(&l, &text, 64, 1024),
            vec![
                json!({"notice":"a","params":{}}),
                json!({"id":1,"result":{}}),
                json!({"end":EXITED}),
            ]
        );
        let garbage = frames(&l, "garbage\n", 64, 1024);
        assert_eq!(garbage.last(), Some(&json!({"end":INVALID})));
        let text = [r#"{"method":"a"}"#, r#"{"method":"b"}"#, ""].join("\n");
        let over = frames(&l, &text, 64, 20);
        assert_eq!(over.last(), Some(&json!({"end":LIMIT})));
        succeeded(
            &l,
            "notes",
            json!({"notes":[
                {"method":"a","params":{}},
                {"method":"item/completed","params":{"threadId":"th","turnId":"tu","item":{"type":"agentMessage","text":"OK"}}}
            ]}),
        );
        assert_eq!(failed(&l, "garbage", json!({"raw":"garbage\n"})), INVALID);
    });

    scenario("codex requests are refused by the gateway", &[445], || {
        let l = Lab::gateway();
        succeeded(
            &l,
            "req",
            json!({"requests":[
                {"id":7,"method":"item/commandExecution/requestApproval","params":{}},
                {"id":"x","method":"item/tool/call","params":{}},
                {"id":8,"method":"anything/else","params":{}}
            ]}),
        );
        let replies = l.capture("req", "replies.json");
        assert_eq!(replies[0]["id"], 7);
        assert_eq!(replies[0]["result"], json!({"decision":"decline"}));
        assert_eq!(replies[1]["id"], "x");
        assert_eq!(
            replies[1]["result"],
            json!({"contentItems":[],"success":false})
        );
        assert_eq!(replies[2]["id"], 8);
        assert_eq!(replies[2]["error"]["code"], -32601);
    });

    scenario(
        "codex failures are classified without raw text",
        &[446],
        || {
            let l = Lab::gateway();
            let cases = [
                (
                    json!({"message":"x","codexErrorInfo":"usageLimitExceeded"}),
                    "codex: limited",
                    Some("limited"),
                ),
                (
                    json!({"codexErrorInfo":{"unauthorized":null}}),
                    "codex: auth_required",
                    Some("auth_required"),
                ),
                (
                    json!({"message":format!(" {SAFETY} more")}),
                    "codex: safety_blocked",
                    Some("safety_blocked"),
                ),
                (
                    json!({"message":"boom"}),
                    "codex: turn/start rejected (0)",
                    None,
                ),
                (
                    json!({"code":-32600,"message":"secret prompt"}),
                    "codex: turn/start rejected (-32600)",
                    None,
                ),
            ];
            for (n, (error, rejected, kind)) in cases.into_iter().enumerate() {
                let direct = failed(&l, &format!("rej-{n}"), json!({"reject":error}));
                assert_eq!(direct, rejected);
                let turn = failed(&l, &format!("err-{n}"), json!({"error":error}));
                assert!(turn.starts_with("codex: "), "{turn}");
                if let Some(kind) = kind {
                    assert!(turn.contains(kind), "{turn}");
                }
                for raw in ["secret", "boom", SAFETY] {
                    assert!(!direct.contains(raw) && !turn.contains(raw));
                }
            }
        },
    );
}
