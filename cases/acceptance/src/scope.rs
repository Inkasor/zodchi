use crate::lab::*;
use serde_json::{json, Value};
use std::path::Path;

const SCHEMA: &str = "gateway answer does not match the scope schema";
const STRICT: &str = "gateway answer is not strict JSON";

fn good() -> Value {
    json!({"steps":["change a"],"files":["src/a.mjs"],"create":["src/new.mjs"],"risk":false})
}

// A null value in the patch removes the key from the good answer.
fn answer(patch: Value) -> String {
    let mut value = good();
    let map = value.as_object_mut().unwrap();
    for (key, item) in patch.as_object().unwrap() {
        if item.is_null() {
            map.remove(key);
        } else {
            map.insert(key.clone(), item.clone());
        }
    }
    value.to_string()
}

fn fixture(create: bool) -> Lab {
    let lab = Lab::greeting("greeting");
    lab.write("src/a.mjs", "export const a = 1;\n");
    lab.write("src/b.mjs", "export const b = 2;\n");
    let mut profile = json!({
        "version": 1,
        "name": "work",
        "files": ["app/greet.js", "app/other.js", "src/a.mjs", "src/b.mjs"],
        "checks": [lab.probe("greeting", "greeting")]
    });
    if create {
        profile["create"] = json!(["src/new.mjs"]);
    }
    lab.write(PROFILE, profile.to_string());
    lab.commit();
    lab
}

fn scope(lab: &Lab, raw: &str) -> Out {
    lab.replies("scope", &[Value::String(raw.to_owned())]);
    let out = lab.phase("work", &["--prove", "greeting", "--stop-after", "plan"]);
    let calls = lab.calls();
    assert!(
        !calls.is_empty() && calls.iter().all(|role| role == "scope"),
        "unexpected calls {calls:?}: {}",
        out.stderr
    );
    assert!(lab.checks() >= 1, "baseline check did not run");
    assert_eq!(lab.read("app/greet.js"), GREET);
    lab.clean();
    out
}

fn collect_plans(value: &Value, plans: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if key == "plan" && item.get("risk").is_some() {
                    plans.push(item.clone());
                } else {
                    collect_plans(item, plans);
                }
            }
        }
        Value::Array(list) => list.iter().for_each(|item| collect_plans(item, plans)),
        _ => {}
    }
}

fn saved_plans(dir: &Path, plans: &mut Vec<Value>) {
    for entry in std::fs::read_dir(dir).expect("missing stage state") {
        let path = entry.unwrap().path();
        if path.is_dir() {
            saved_plans(&path, plans);
        } else if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                collect_plans(&value, plans);
            }
        }
    }
}

fn accept(create: bool, raw: &str, expected: &Value) {
    let lab = fixture(create);
    scope(&lab, raw).ok();
    assert_eq!(lab.calls(), ["scope"]);
    assert!(!lab.prompt("scope", 0).is_empty());
    let mut plans = Vec::new();
    saved_plans(&lab.store.join("project-staged"), &mut plans);
    assert!(!plans.is_empty(), "accepted plan was not saved");
    assert!(plans.iter().all(|plan| plan == expected), "{plans:?}");
}

fn reject(create: bool, raw: &str, message: &str) {
    let lab = fixture(create);
    let out = scope(&lab, raw);
    out.fail();
    assert!(
        out.stderr
            .contains("schema, gateway answer violates the schema"),
        "expected '{message}', got: {}",
        out.stderr
    );
    assert!(!out.stderr.contains("\n    at "), "{}", out.stderr);
    let detail = lab.api(
        "project-expert",
        "parseScope",
        json!([raw, json_file(lab.path(PROFILE))]),
    );
    assert_eq!(detail["error"], message, "{detail}");
}

pub fn run() {
    scenario("scope: a valid answer is returned whole", &[238], || {
        accept(true, &answer(json!({})), &good());
    });

    scenario("scope: an empty create list is accepted", &[239], || {
        let raw = answer(json!({"create":[]}));
        let mut expected = good();
        expected["create"] = json!([]);
        for create in [true, false] {
            accept(create, &raw, &expected);
        }
    });

    scenario(
        "scope: non-JSON, fenced and oversized answers are refused",
        &[240],
        || {
            let fenced = format!("```json\n{}\n```", answer(json!({})));
            for raw in ["plan", fenced.as_str(), ""] {
                reject(true, raw, STRICT);
            }
            reject(
                true,
                &" ".repeat((1 << 17) + 1),
                "gateway answer is oversized",
            );
        },
    );

    scenario("scope: wrong shapes are refused", &[241], || {
        for raw in [
            "[]".to_owned(),
            "null".to_owned(),
            "{}".to_owned(),
            answer(json!({"commands":[]})),
            answer(json!({"risk":null})),
        ] {
            reject(true, &raw, SCHEMA);
        }
    });

    scenario("scope: invalid steps are refused", &[242], || {
        for steps in [
            json!([]),
            json!(vec!["step"; 13]),
            json!([""]),
            json!(["  "]),
            json!(["x".repeat(2001)]),
            json!([1]),
            json!("step"),
        ] {
            reject(true, &answer(json!({ "steps": steps })), SCHEMA);
        }
    });

    scenario(
        "scope: invalid files, create and risk are refused",
        &[243],
        || {
            for patch in [
                json!({"files":[]}),
                json!({"files":["src/other.mjs"]}),
                json!({"files":["src/new.mjs"]}),
                json!({"files":["src/a.mjs","src/a.mjs"]}),
                json!({"create":["src/a.mjs"]}),
                json!({"create":["src/new.mjs","src/new.mjs"]}),
                json!({"create":"src/new.mjs"}),
                json!({"risk":"true"}),
            ] {
                reject(true, &answer(patch), SCHEMA);
            }
            reject(false, &answer(json!({})), SCHEMA);
        },
    );

    scenario("scope: duplicate keys are refused", &[244], || {
        let raw = answer(json!({})).replace("\"risk\":false", "\"risk\":true,\"risk\":false");
        assert!(raw.contains("\"risk\":true,\"risk\":false"));
        reject(true, &raw, "gateway answer contains duplicate keys");
    });
}
