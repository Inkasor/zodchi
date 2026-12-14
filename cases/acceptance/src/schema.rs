use crate::lab::gateway_client::*;
use crate::lab::*;
use serde_json::{json, Value};

// One real `work` job per variant, each in its own gateway lab.
fn work(schema: &Value, text: &str) -> (Lab, Value) {
    let l = Lab::gateway();
    let mut req = claude();
    req["role"]["outputSchema"] = schema.clone();
    put(l.dir.join("answer.reply"), success(text).to_string());
    let done = l.perform("case", &req);
    (l, done)
}

fn accepted(schema: &Value, text: &str) -> Value {
    let (_l, done) = work(schema, text);
    assert_eq!(done["status"], "succeeded", "{schema} {text}: {done}");
    done["result"].clone()
}

// Returns the error and whether the provider was asked, so that a case with a
// valid schema cannot pass on an early failure.
fn rejected(schema: &Value, text: &str) -> (String, bool) {
    let (l, done) = work(schema, text);
    assert_eq!(done["status"], "failed", "{schema} {text}: {done}");
    let error = done["error"].as_str().expect("error string").to_owned();
    assert!(!error.is_empty());
    assert!(done["result"]["data"].is_null());
    assert!(
        text.len() < 5 || !error.contains(text),
        "error echoes input"
    );
    (error, l.dir.join("answer.args").is_file())
}

pub fn run() {
    scenario("schema: absent schema yields null data", &[481], || {
        let result = accepted(&Value::Null, "plain text");
        assert_eq!(result.get("data"), Some(&Value::Null));
        assert_eq!(result["text"], "plain text");
    });

    scenario("schema: bare and single fenced JSON", &[482], || {
        let schema = json!({"type":"object"});
        for text in ["{}", "```json\n{}\n```", "```\n{}\n```"] {
            assert_eq!(accepted(&schema, text)["data"], json!({}));
        }
    });

    scenario(
        "schema: surrounding text and two fences refused",
        &[483],
        || {
            let schema = json!({"type":"object"});
            for text in ["here {}", "```json\n{}\n```\n```json\n{}\n```"] {
                assert!(rejected(&schema, text).1);
            }
        },
    );

    scenario("schema: object keywords", &[484], || {
        let schema = json!({
            "type":"object",
            "required":["a"],
            "properties":{"a":{"type":"integer"}},
            "additionalProperties":false
        });
        let data = accepted(&schema, r#"{"a":1}"#)["data"].clone();
        assert_eq!(data, json!({"a":1}));
        assert!(data["a"].is_i64());
        for text in ["{}", r#"{"a":1.5}"#, r#"{"a":1,"b":2}"#, "[]"] {
            assert!(rejected(&schema, text).1);
        }
    });

    scenario(
        "schema: typed extra properties and array items",
        &[485],
        || {
            let schema = json!({"additionalProperties":{"type":"array","items":{"type":"string"}}});
            assert_eq!(
                accepted(&schema, r#"{"a":["x"]}"#)["data"],
                json!({"a":["x"]})
            );
            assert!(rejected(&schema, r#"{"a":[1]}"#).1);
        },
    );

    scenario("schema: enum, const and type lists", &[486], || {
        let nullable = json!({"type":["string","null"]});
        assert_eq!(accepted(&nullable, "null").get("data"), Some(&Value::Null));
        for (schema, text) in [
            (nullable, "1"),
            (json!({"enum":[1]}), "2"),
            (json!({"const":1}), "2"),
        ] {
            assert!(rejected(&schema, text).1);
        }
    });

    scenario("schema: malformed schemas refused", &[487], || {
        for schema in [
            json!(false),
            json!(1),
            json!({"type":"unknown"}),
            json!({"enum":1}),
            json!({"required":"a"}),
            json!({"properties":[]}),
            json!({"additionalProperties":1}),
        ] {
            rejected(&schema, "{}");
        }
    });

    scenario("schema: errors never echo the answer", &[488], || {
        let schema = json!({"type":"object"});
        for text in ["private-marker", r#""private-marker""#] {
            let (error, asked) = rejected(&schema, text);
            assert!(asked);
            assert!(!error.contains("private-marker"));
        }
    });
}
