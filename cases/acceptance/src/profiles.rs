use crate::lab::*;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::fs;
use std::path::Path;

pub fn run() {
    scenario(
        "profile reader enforces tool slot bindings",
        &[284],
        slot_bindings,
    );
    scenario(
        "profile reader accepts a one-line purpose and refuses anything else",
        &[285],
        purpose_line,
    );
    scenario(
        "profile exports are synchronous and throw Error",
        &[286],
        synchronous_exports,
    );
    scenario(
        "recommend selects only a single tracked profile and runs nothing",
        &[287],
        recommend_single_profile,
    );
    scenario(
        "recommend reports missing Git and first commit without changes",
        &[288],
        recommend_without_git_or_commit,
    );
}

fn profile(checks: Value) -> Value {
    json!({"version":1,"name":"work","files":["app/greet.js","app/other.js"],"checks":checks})
}

fn read_profile(l: &Lab, path: &str) -> Value {
    l.api("project-profile", "readProfile", json!([l.repo, path]))
}

fn thrown(result: &Value, what: &str) {
    assert_eq!(result["type"], "Error", "{what}: {result}");
    assert!(result["error"].is_string(), "{what}: {result}");
}

fn slot_bindings() {
    let l = Lab::greeting("valid");
    l.write(
        "tools/slot.test.mjs",
        r"import test from 'node:test';test('slot',()=>{});",
    );
    for (file, tool) in [
        ("profiles/slot-good.json", "node"),
        ("profiles/slot-bad.json", "cargo"),
    ] {
        let mut value = profile(
            json!([{"name":"test","argv":["node","--test","tools/slot.test.mjs"],"timeoutMs":60000,"slot":"test"}]),
        );
        value["tools"] = json!({"test":tool});
        l.write(file, value.to_string());
    }
    l.commit();
    l.project(&["check", "profiles/slot-good.json"]).ok();
    l.project(&["check", "profiles/slot-bad.json"]).fail();
    l.clean();

    let good = read_profile(&l, "profiles/slot-good.json");
    assert_eq!(good["value"]["tools"]["test"], "node", "{good}");
    assert_eq!(good["async"], false);
    thrown(&read_profile(&l, "profiles/slot-bad.json"), "slot-bad");
}

fn purpose_line() {
    let l = Lab::greeting("valid");
    let purpose = "Fixture product: greets people.";
    let bad = [
        json!(""),
        json!(" "),
        json!(" padded"),
        json!("padded "),
        json!(7),
        Value::Null,
        json!(["text"]),
        json!("two\nlines"),
        json!("two\rlines"),
        json!("a\tb"),
        json!("a\u{0}b"),
        json!("a\u{7f}b"),
        json!("a\u{85}b"),
        json!("a\u{2028}b"),
        json!("a\u{2029}b"),
    ];
    let base = profile(json!([l.probe("test", "valid")]));
    let save = |file: &str, purpose: &Value| {
        let mut value = base.clone();
        value["purpose"] = purpose.clone();
        l.write(file, value.to_string());
    };
    save("profiles/purpose.json", &json!(purpose));
    for (index, value) in bad.iter().enumerate() {
        save(&format!("profiles/purpose-{index}.json"), value);
    }
    l.commit();

    let before = l.checks();
    l.project(&["check", "profiles/purpose.json"]).ok();
    assert_eq!(l.checks(), before + 1);
    for (index, value) in bad.iter().enumerate() {
        let file = format!("profiles/purpose-{index}.json");
        let out = l.project(&["check", &file]);
        assert_ne!(out.code, 0, "accepted purpose {value}");
    }
    assert_eq!(l.checks(), before + 1);
    l.clean();

    let good = read_profile(&l, "profiles/purpose.json");
    assert_eq!(good["value"]["purpose"], purpose, "{good}");
    for (index, value) in bad.iter().enumerate() {
        let result = read_profile(&l, &format!("profiles/purpose-{index}.json"));
        thrown(&result, &value.to_string());
        assert_eq!(result["error"], "invalid purpose", "{value}");
    }
}

fn synchronous_exports() {
    let l = Lab::greeting("valid");
    for (file, argv) in [
        ("profiles/node-ok.json", json!(["node", "--version"])),
        (
            "profiles/node-fail.json",
            json!(["node", "-e", "process.exit(1)"]),
        ),
    ] {
        let value = profile(json!([{"name":"test","argv":argv,"timeoutMs":60000}]));
        l.write(file, value.to_string());
    }
    l.commit();
    l.project(&["check", PROFILE]).ok();
    l.project(&["check", "profiles/node-ok.json"]).ok();
    l.project(&["check", "profiles/node-fail.json"]).fail();
    l.project(&["check", "profiles/absent.json"]).fail();
    l.clean();

    let run_checks = |value: &Value| l.api("project-profile", "runChecks", json!([l.repo, value]));
    let parsed = read_profile(&l, "profiles/node-ok.json");
    assert_eq!(parsed["async"], false, "{parsed}");
    assert_eq!(parsed["value"]["version"], 1);
    let results = run_checks(&parsed["value"]);
    assert_eq!(results["async"], false, "{results}");
    assert_eq!(results["value"].as_array().map(Vec::len), Some(1));
    assert_eq!(results["value"][0]["name"], "test");
    assert_eq!(results["value"][0]["code"], 0);
    assert!(results["value"][0]["ms"].is_number());

    thrown(&read_profile(&l, "profiles/absent.json"), "absent profile");
    let failing = read_profile(&l, "profiles/node-fail.json");
    assert_eq!(failing["value"]["version"], 1, "{failing}");
    thrown(&run_checks(&failing["value"]), "failing check");
}

fn names(dir: &Path) -> Vec<OsString> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

fn recommend(l: &Lab, dir: &Path, extra: &[&str]) -> Out {
    let mut c = l.cli_cmd(&[&["recommend"][..], extra].concat());
    c.current_dir(dir)
        .env("PATH", l.minimal_path())
        .env_remove("Z3_TRUSTED_ROOT");
    let out = l.launch(&mut c, &[]);
    assert!(
        names(&l.dir.join("tmp")).is_empty(),
        "temporary files left behind"
    );
    out
}

fn recommended(l: &Lab, dir: &Path) -> Value {
    let value = recommend(l, dir, &[]).ok_json();
    assert_eq!(value["ok"], true, "{value}");
    assert!(
        ["selected", "choose", "draft", "unknown"]
            .iter()
            .any(|status| value["status"] == *status),
        "{value}"
    );
    value
}

fn snapshot(l: &Lab) -> [String; 4] {
    [
        l.head(),
        l.git(&["status", "--porcelain", "--untracked-files=all"]),
        l.read("app/greet.js"),
        l.read("app/other.js"),
    ]
}

fn recommend_single_profile() {
    let l = Lab::greeting("valid");
    let mut value = json!({"version":1,"name":"gateway","files":["app/greet.js"],"checks":[{"name":"test","argv":["node","tools/marker.mjs"],"timeoutMs":60000}]});
    l.write(
        "tools/marker.mjs",
        "import fs from 'node:fs';fs.writeFileSync('executed.txt','yes');\n",
    );
    l.write("config/app.json", value.to_string());
    l.commit();
    let before = snapshot(&l);
    let single = recommended(&l, &l.repo);
    assert_eq!(single["status"], "selected", "{single}");
    assert_eq!(single["selected"], "config/app.json");
    assert_eq!(snapshot(&l), before);

    value["name"] = json!("second");
    l.write(".zodchi/profiles/second.json", value.to_string());
    l.commit();
    let after = snapshot(&l);
    let several = recommended(&l, &l.repo);
    assert_eq!(several["status"], "choose", "{several}");
    assert_eq!(several.get("selected"), Some(&Value::Null));
    let mut paths: Vec<_> = several["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["path"].as_str().unwrap())
        .collect();
    paths.sort_unstable();
    assert_eq!(paths, [".zodchi/profiles/second.json", "config/app.json"]);
    assert_eq!(recommend(&l, &l.repo, &["--yes"]).code, 2);
    assert_eq!(snapshot(&l), after);
    assert!(!l.path("executed.txt").exists());
}

fn recommend_without_git_or_commit() {
    let l = Lab::new();
    let plain = l.dir.join("plain");
    let fresh = l.dir.join("fresh");
    for dir in [&plain, &fresh] {
        fs::create_dir(dir).unwrap();
    }
    let mut git = l.command("git");
    git.current_dir(&fresh).args(["init", "-q"]);
    execute(&mut git, &[]).ok();
    put(
        fresh.join("main.js"),
        "export const greeting = 'hello';\nexport const city = 'Тула';\n",
    );
    for dir in [&plain, &fresh] {
        let before = names(dir);
        let value = recommended(&l, dir);
        assert_ne!(value["status"], "selected", "{value}");
        assert_eq!(value.get("selected"), Some(&Value::Null));
        assert!(
            value["notes"]
                .as_array()
                .is_some_and(|notes| !notes.is_empty()),
            "{value}"
        );
        assert_eq!(names(dir), before);
    }
}
