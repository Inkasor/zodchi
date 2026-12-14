use crate::lab::gateway_client::*;
use crate::lab::*;
use serde_json::{json, Value};
use std::path::Path;

const SYSTEM: &str = "You answer one request using the text provided. You have no tools or workspace access. Follow the requested answer format.";
const JOB_SYSTEM: &str = "You answer one request using the text and images provided. You have no tools or workspace access. Follow the requested answer format.";
const WEB_SYSTEM: &str = "You answer one request using the text and images provided. Your only tools are WebSearch and WebFetch. You have no workspace access. Follow the requested answer format.";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbody";

fn answer(l: &Lab, content: impl AsRef<[u8]>) {
    put(l.dir.join("answer.reply"), content);
}

fn asked(result: Value) -> Value {
    let l = Lab::gateway();
    answer(&l, result.to_string());
    l.once().ok_json()
}

fn find<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|v| find(v, key))),
        Value::Array(list) => list.iter().find_map(|v| find(v, key)),
        _ => None,
    }
}

fn args(l: &Lab) -> Vec<String> {
    serde_json::from_value(json_file(l.dir.join("answer.args"))).unwrap()
}

fn has(args: &[String], name: &str, value: &str) -> bool {
    args.windows(2).any(|w| w[0] == name && w[1] == value)
}

fn attach(l: &Lab, key: &str, request: &mut Value, ext: &str, bytes: &[u8]) {
    put(l.job(key).join(format!("in-0.{ext}")), bytes);
    request["images"] = json!([image(0, ext, bytes)]);
}

fn stdin_row(l: &Lab) -> Value {
    serde_json::from_str(read(l.dir.join("answer.stdin")).trim())
        .expect("stdin must be one JSON row")
}

fn refused(out: &Out, error: &str) {
    out.fail();
    assert_eq!(out.json()["error"], json!(error));
}

fn once_input() -> String {
    json!({"provider":"claude","model":"sonnet","effort":"high","prompt":"prompt","timeout_ms":20000}).to_string()
}

pub fn run() {
    scenario(
        "claude result text, model and usage are parsed",
        &[429],
        || {
            let out = asked(json!({
                "type": "result", "subtype": "success", "is_error": false, "result": "hello",
                "usage": {
                    "input_tokens": 3, "output_tokens": 4,
                    "cache_read_input_tokens": 0, "cache_creation_input_tokens": 5
                },
                "modelUsage": { "claude-sonnet-test": {} }
            }));
            assert_eq!(find(&out, "text"), Some(&json!("hello")));
            assert_eq!(find(&out, "model"), Some(&json!("claude-sonnet-test")));
            assert_eq!(
                find(&out, "usage"),
                Some(&json!({"input":3,"output":4,"cache_read":0,"cache_write":5}))
            );
        },
    );

    scenario("claude missing metrics remain null", &[430], || {
        let out = asked(json!({"type":"result","result":"hello","usage":{"input_tokens":"3"}}));
        assert_eq!(find(&out, "text"), Some(&json!("hello")));
        assert_eq!(find(&out, "model"), Some(&json!("sonnet")));
        assert_eq!(
            find(&out, "usage"),
            Some(&json!({"input":null,"output":null,"cache_read":null,"cache_write":null}))
        );
    });

    scenario("claude requested model family wins", &[431], || {
        let mut result = success("OK");
        result["modelUsage"] = json!({"claude-haiku-test":{},"claude-sonnet-test":{}});
        let out = asked(result);
        assert_eq!(find(&out, "model"), Some(&json!("claude-sonnet-test")));
    });

    scenario("claude bad results are provider errors", &[432], || {
        let l = Lab::gateway();
        let mut replies: Vec<String> = [
            json!({"type":"result","is_error":true,"result":"vendor text"}),
            json!({"type":"result","subtype":"error_max_turns","result":"x"}),
            json!({"type":"result","result":"  "}),
            json!({"type":"result"}),
            json!({"type":"assistant","result":"x"}),
        ]
        .iter()
        .map(Value::to_string)
        .collect();
        replies.push("not json".into());
        for reply in replies {
            answer(&l, reply);
            let out = l.once();
            assert_eq!(out.code, 2);
            assert_eq!(out.json(), json!({"ok":false,"error":"provider"}));
            assert!(!out.stdout.contains("vendor text"));
        }
    });

    scenario("claude accepts only subscription sign in", &[433], || {
        let good = Lab::gateway();
        good.once().ok();
        assert!(good.dir.join("answer.args").exists());
        for auth in [
            json!({"loggedIn":true,"authMethod":"api_key"}).to_string(),
            String::new(),
        ] {
            let l = Lab::gateway();
            put(l.dir.join("auth.reply"), auth);
            refused(&l.once(), "auth_required");
            assert!(!l.dir.join("answer.args").exists());
        }
    });

    scenario("claude child credentials are withheld", &[434], || {
        let l = Lab::gateway();
        let mut c = l.gw(&["once"]);
        for name in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            c.env(name, "marker");
        }
        l.launch(&mut c, once_input().as_bytes()).ok();
        for file in ["auth.env", "answer.env"] {
            let names: Vec<String> = serde_json::from_value(json_file(l.dir.join(file))).unwrap();
            let present = |name: &str| names.iter().any(|n| n.eq_ignore_ascii_case(name));
            assert!(!present("ANTHROPIC_API_KEY"));
            assert!(!present("CLAUDE_CODE_USE_BEDROCK"));
            assert!(present("CLAUDE_CODE_OAUTH_TOKEN"));
            assert!(present("PATH"));
        }
    });

    scenario("claude plain request keeps ask arguments", &[435], || {
        let l = Lab::gateway();
        l.once().ok();
        let got = args(&l);
        assert_eq!(got.len(), 17, "{got:?}");
        let head = [
            "-p",
            "--model",
            "sonnet",
            "--effort",
            "high",
            "--output-format",
            "json",
            "--tools",
            "",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--safe-mode",
            "--settings",
        ];
        assert_eq!(&got[..14], &head[..]);
        assert!(Path::new(&got[14]).ends_with("settings.json"));
        assert_eq!(&got[15..], &["--system-prompt", SYSTEM][..]);
        assert_eq!(read(l.dir.join("answer.stdin")), "prompt");
    });

    scenario("claude web search and image arguments", &[436], || {
        for web in [true, false] {
            let l = Lab::gateway();
            let mut request = claude();
            if web {
                request["role"]["webSearch"] = json!(true);
            }
            attach(&l, "web-image", &mut request, "png", PNG);
            answer(&l, format!("{}\n", success("OK")));
            let done = l.perform("web-image", &request);
            assert_eq!(done["status"], "succeeded", "{done}");
            let got = args(&l);
            assert!(has(&got, "--input-format", "stream-json"));
            assert!(has(&got, "--output-format", "stream-json"));
            if web {
                assert!(has(&got, "--tools", "WebSearch,WebFetch"));
                assert!(has(&got, "--allowedTools", "WebSearch,WebFetch"));
                assert!(has(&got, "--system-prompt", WEB_SYSTEM));
            } else {
                assert!(has(&got, "--tools", ""));
                assert!(has(&got, "--system-prompt", JOB_SYSTEM));
                assert!(!got.iter().any(|a| a.contains("WebSearch")));
            }
        }
    });

    scenario(
        "claude stream rows provide result and model",
        &[437],
        || {
            let l = Lab::gateway();
            let rows = [
                json!({"type":"system"}),
                json!({"type":"assistant","message":{"model":"claude-sonnet-test"}}),
                json!({"type":"result","subtype":"success","result":"ok","usage":{"input_tokens":2}}),
            ];
            answer(
                &l,
                rows.iter()
                    .map(|row| format!("{row}\n"))
                    .collect::<String>(),
            );
            let mut request = claude();
            attach(&l, "stream", &mut request, "png", PNG);
            let done = l.perform("stream", &request);
            assert_eq!(done["status"], "succeeded", "{done}");
            assert_eq!(done["result"]["text"], "ok");
            assert_eq!(done["actualModels"], json!(["claude-sonnet-test"]));
            assert_eq!(done["tokens"]["inputTokens"], json!(2));
            answer(&l, "{}\n");
            let mut request = claude();
            attach(&l, "empty-row", &mut request, "png", PNG);
            let done = l.perform("empty-row", &request);
            assert_eq!(done["status"], "failed", "{done}");
            assert_eq!(done["error"], "provider");
        },
    );

    scenario(
        "claude output schema is part of the message",
        &[438],
        || {
            let l = Lab::gateway();
            let mut request = claude();
            request["role"]["instructions"] = json!(" frame ");
            request["role"]["outputSchema"] = json!({"type":"object"});
            answer(&l, success("{}").to_string());
            let done = l.perform("schema", &request);
            assert_eq!(done["status"], "succeeded", "{done}");
            let text = read(l.dir.join("answer.stdin"));
            assert!(
                text.starts_with("frame\n\nprompt\n\n# The answer"),
                "{text}"
            );
            assert!(text.ends_with("}\n"), "{text}");
            answer(&l, success("OK").to_string());
            let done = l.perform("plain", &claude());
            assert_eq!(done["status"], "succeeded", "{done}");
            assert_eq!(read(l.dir.join("answer.stdin")), "prompt");
        },
    );

    scenario("claude image kinds are sniffed from bytes", &[439], || {
        let cases: [(&str, &[u8], Option<&str>); 3] = [
            ("jpg", b"\xff\xd8\xff\xe0", Some("image/jpeg")),
            ("webp", b"RIFF0000WEBPVP8 ", Some("image/webp")),
            ("png", b"GIF89a", None),
        ];
        for (ext, bytes, media) in cases {
            let l = Lab::gateway();
            let mut request = claude();
            attach(&l, "kind", &mut request, ext, bytes);
            let done = l.perform("kind", &request);
            if let Some(media) = media {
                assert_eq!(done["status"], "succeeded", "{done}");
                assert_eq!(
                    stdin_row(&l)["message"]["content"][1]["source"]["media_type"],
                    media
                );
            } else {
                assert_eq!(done["status"], "failed", "{done}");
                assert!(!l.dir.join("answer.args").exists());
            }
        }
    });

    scenario("claude attachments must match the request", &[440], || {
        let good = Lab::gateway();
        let mut request = claude();
        request["prompt"] = json!("look");
        attach(&good, "good", &mut request, "png", PNG);
        let done = good.perform("good", &request);
        assert_eq!(done["status"], "succeeded", "{done}");
        assert_eq!(
            stdin_row(&good)["message"]["content"][1]["source"]["media_type"],
            "image/png"
        );

        let bad = Lab::gateway();
        attach(&bad, "bad", &mut request, "png", PNG);
        request["images"][0]["sha256"] = json!("0".repeat(64));
        let done = bad.perform("bad", &request);
        assert_eq!(done["status"], "failed", "{done}");
        assert!(!bad.dir.join("answer.args").exists());

        let empty = Lab::gateway();
        let done = empty.perform("empty", &claude());
        assert_eq!(done["status"], "succeeded", "{done}");
        assert_eq!(read(empty.dir.join("answer.stdin")), "prompt");
        assert!(!args(&empty).iter().any(|a| a == "--input-format"));
    });

    scenario(
        "claude relative or absent program is missing",
        &[441],
        || {
            for program in [None, Some("claude.exe")] {
                let l = Lab::gateway();
                let mut c = l.gw(&["once"]);
                match program {
                    Some(path) => c.env("ZODCHI_CLAUDE_BIN", path),
                    None => c.env_remove("ZODCHI_CLAUDE_BIN"),
                };
                refused(&l.launch(&mut c, once_input().as_bytes()), "missing_cli");
                assert!(!l.dir.join("auth.args").exists());
                assert!(!l.dir.join("answer.args").exists());
            }
        },
    );
}
