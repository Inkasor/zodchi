use crate::lab::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

const SENTINEL: &str = "import fs from 'node:fs';\nfs.writeFileSync('executed.txt', 'x');\n";

type Files = Vec<(&'static str, String)>;
type Snapshot = Vec<(String, Option<Vec<u8>>)>;

fn node_files() -> Files {
    let scripts: serde_json::Map<String, Value> =
        ["preinstall", "install", "prepare", "build", "test", "lint"]
            .iter()
            .map(|name| (name.to_string(), json!("node src/index.js")))
            .collect();
    let package = json!({"name":"demo","type":"module","scripts":scripts});
    vec![
        ("package.json", package.to_string()),
        ("src/index.js", SENTINEL.to_string()),
    ]
}

fn profile_of(name: &str, files: Value, argv: Value) -> String {
    let value = json!({
        "version":1,
        "name":name,
        "files":files,
        "checks":[{"name":"syntax-1","slot":"build","argv":argv,"timeoutMs":60000}],
        "tools":{"build":"node"}
    });
    value.to_string() + "\n"
}

fn profile(name: &str) -> String {
    profile_of(
        name,
        json!(["src/index.js"]),
        json!(["node", "--check", "src/index.js"]),
    )
}

fn repo(files: &[(&str, String)], commit: bool) -> Lab {
    let lab = Lab::new();
    lab.init();
    lab.git(&["config", "commit.gpgsign", "false"]);
    lab.git(&["config", "core.hooksPath", ".git/no-hooks"]);
    for (file, text) in files {
        lab.write(file, text);
    }
    if commit {
        lab.commit();
    }
    lab
}

fn node_repo(extra: Files) -> Lab {
    let mut files = node_files();
    files.extend(extra);
    repo(&files, true)
}

fn two_profiles() -> Lab {
    node_repo(vec![
        ("config/first.json", profile("first-profile")),
        ("config/second.json", profile("second-profile")),
    ])
}

fn plain() -> Lab {
    let lab = Lab::new();
    for (file, text) in node_files() {
        lab.write(file, text);
    }
    lab
}

fn walk(root: &Path, dir: &Path, rows: &mut Snapshot) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        let name = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let hash = meta
            .is_file()
            .then(|| Sha256::digest(fs::read(&path).unwrap()).to_vec());
        rows.push((name, hash));
        if meta.is_dir() {
            walk(root, &path, rows);
        }
    }
}

fn snapshot(root: &Path) -> Snapshot {
    let mut rows = Vec::new();
    walk(root, root, &mut rows);
    rows.sort();
    rows
}

fn invoke(lab: &Lab, choice: &[&str]) -> Out {
    let before = snapshot(&lab.repo);
    let mut args = vec!["onboard"];
    args.extend_from_slice(choice);
    let mut command = lab.cli_cmd(&args);
    command.env("PATH", lab.minimal_path());
    let out = lab.launch(&mut command, &[]);
    let after = snapshot(&lab.repo);
    if before != after {
        let changed: std::collections::BTreeSet<_> = before
            .iter()
            .filter(|row| !after.contains(row))
            .chain(after.iter().filter(|row| !before.contains(row)))
            .map(|(name, _)| name.as_str())
            .collect();
        panic!("onboard modified project files: {changed:?}");
    }
    assert!(!lab.path("executed.txt").exists());
    out
}

fn parse(out: &Out, status: &str) -> Value {
    let data = out.ok_json();
    assert_eq!(data["command"], "onboard");
    assert_eq!(data["status"], status);
    let profile = data.get("profile").expect("profile");
    assert!(profile.is_object() || profile.is_null());
    assert!(data["options"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_string));
    let fields: [(&str, &[&str]); 2] = [
        ("kit", &["tools", "ready", "missing"]),
        ("task", &["title", "files", "checks", "success", "next"]),
    ];
    for (field, keys) in fields {
        let value = data.get(field).expect(field);
        if !value.is_null() {
            for key in keys {
                assert!(value.get(*key).is_some(), "{field}.{key}");
            }
        }
    }
    data
}

fn onboard(lab: &Lab, status: &str, choice: &[&str]) -> Value {
    parse(&invoke(lab, choice), status)
}

fn work(lab: &Lab, status: &str, choice: &[&str]) -> Value {
    let out = invoke(lab, choice);
    let data = parse(&out, status);
    let keys: Vec<&str> = out
        .stdout
        .lines()
        .filter_map(|line| {
            line.strip_prefix("  ")?
                .strip_prefix('"')?
                .split('"')
                .next()
        })
        .collect();
    let next = keys.iter().position(|key| *key == "next").unwrap();
    assert_eq!(keys.get(next + 1), Some(&"work"));
    let guide = &data["work"];
    assert_eq!(guide["version"], "1.0.15");
    assert_eq!(guide["readOnly"], true);
    assert_eq!(
        guide["commands"],
        json!([["project", "preset"], ["project", "history"]])
    );
    let templates = guide["templates"]
        .as_object()
        .into_iter()
        .flat_map(|map| map.values());
    let commands = guide["commands"].as_array().unwrap().iter();
    for item in commands
        .chain(templates)
        .flat_map(|argv| argv.as_array().unwrap())
    {
        let item = item.as_str().unwrap();
        assert!(!item.is_empty() && !item.contains(char::is_whitespace));
        assert!(item != "--commit" && item != "--trust-here", "{item}");
    }
    data
}

fn no_execution(data: &Value) {
    let guide = &data["work"];
    assert_eq!(guide.get("profilePath"), Some(&Value::Null));
    assert_eq!(guide.get("templates"), Some(&Value::Null));
    assert_eq!(guide["checks"], json!([]));
}

fn text(value: &Value) -> &str {
    value.as_str().expect("string expected")
}

fn matching_alternatives(data: &Value) {
    let items = data["alternatives"].as_array().unwrap();
    let choices: Vec<Value> = items.iter().map(|item| item["choice"].clone()).collect();
    assert_eq!(data["options"].as_array(), Some(&choices));
    assert_eq!(choices.len(), 2);
}

fn test_hint(lab: &Lab, file: &str, tests: &[&str]) -> Value {
    let data = onboard(lab, "draft", &[]);
    assert_eq!(
        data["task"]["testHint"],
        json!({"file":file,"tests":tests,"executed":false})
    );
    assert_eq!(data["profile"]["files"], json!([file]));
    let mut expected = data["profile"].clone();
    let checks = expected["checks"].as_array_mut().unwrap();
    for (index, test) in tests.iter().enumerate() {
        checks.push(
            json!({"name":format!("linked-{}", index + 1),"argv":["node",test],"timeoutMs":120000}),
        );
    }
    assert_eq!(data["suggestedProfile"], expected);
    data
}

fn hints() {
    scenario(
        "onboard: direct test imports are prioritized",
        &[365],
        || {
            let package = json!({"scripts":{"test":"node checks/one.mjs && node checks/two.mjs && node checks/bad.mjs; echo unsafe"}});
            let lab = node_repo(vec![("package.json", package.to_string())]);
            for index in 0..10 {
                lab.write(&format!("src/a{index}.js"), SENTINEL);
            }
            lab.write("src/zoom.js", SENTINEL);
            for name in ["one", "two", "bad"] {
                let source = format!("import assert from 'node:assert/strict'\nimport {{ zoom }} from '../src/zoom.js'\n{SENTINEL}");
                lab.write(&format!("checks/{name}.mjs"), source);
            }
            lab.commit();
            let data = test_hint(&lab, "src/zoom.js", &["checks/one.mjs", "checks/two.mjs"]);
            let argv: Vec<&Value> = data["profile"]["checks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|check| &check["argv"])
                .collect();
            assert_eq!(json!(argv), json!([["node", "--check", "src/zoom.js"]]));
        },
    );
    scenario(
        "onboard: cyrillic test name is suggested without execution",
        &[366],
        || {
            let package = json!({"scripts":{"test":"node tests/Заказ.js"}});
            let test = format!("import assert from 'node:assert/strict'\nimport {{ order }} from '../src/Заказ.js'\n{SENTINEL}");
            let lab = repo(
                &[
                    ("package.json", package.to_string()),
                    ("src/Заказ.js", SENTINEL.to_string()),
                    ("tests/Заказ.js", test),
                ],
                true,
            );
            let data = test_hint(&lab, "src/Заказ.js", &["tests/Заказ.js"]);
            assert!(text(&data["next"]).contains("Код проекта не запускался"));
        },
    );
}

fn statuses() {
    scenario(
        "onboard: node project without profile gets a draft",
        &[367],
        || {
            let data = onboard(&node_repo(vec![]), "draft", &[]);
            assert!(!data["profile"].is_null());
            assert!(data.get("suggestedProfile").is_none());
            assert!(data["profile"].to_string().contains("javascript-root"));
        },
    );
    scenario("onboard: directory without git is unknown", &[368], || {
        assert!(onboard(&plain(), "unknown", &[])["profile"].is_null());
    });
    scenario(
        "onboard: repository without commit is unknown",
        &[369],
        || {
            let lab = repo(&node_files(), false);
            assert!(onboard(&lab, "unknown", &[])["profile"].is_null());
        },
    );
}

fn choices() {
    scenario(
        "onboard: the only clean tracked profile is selected",
        &[370],
        || {
            let lab = node_repo(vec![("config/only.json", profile("only-profile"))]);
            let data = onboard(&lab, "selected", &[]);
            assert!(!data["profile"].is_null());
            assert!(data["profile"].to_string().contains("only-profile"));
        },
    );
    scenario(
        "onboard: two profiles require an explicit choice",
        &[371],
        || {
            let lab = two_profiles();
            let ambiguous = onboard(&lab, "choose", &[]);
            assert!(ambiguous["profile"].is_null());
            matching_alternatives(&ambiguous);
            for item in ambiguous["alternatives"].as_array().unwrap() {
                assert!(item["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool == "node"));
                let task = &item["task"];
                assert!(!task.is_null() && *task != false && *task != "");
            }
            let chosen = onboard(&lab, "selected", &["config/second.json"]);
            assert!(!chosen["profile"].is_null());
            assert!(chosen["profile"].to_string().contains("second-profile"));
        },
    );
    scenario("onboard: invalid choices are refused", &[372], || {
        let lab = node_repo(vec![("config/only.json", profile("only-profile"))]);
        for choice in ["config/missing.json", "../outside.json"] {
            let out = invoke(&lab, &[choice]);
            out.fail();
            assert_ne!(out.code, -1, "{choice}");
        }
    });
    scenario(
        "onboard: modified profile is rejected even when chosen",
        &[374],
        || {
            let lab = node_repo(vec![("config/one.json", profile("one"))]);
            lab.write("config/one.json", profile("changed"));
            assert_eq!(onboard(&lab, "choose", &[])["options"], json!([]));
            assert_eq!(invoke(&lab, &["config/one.json"]).code, 1);
        },
    );
}

fn anchors_and_kit() {
    scenario(
        "onboard: task is anchored to a source condition",
        &[373],
        || {
            let source = format!("{SENTINEL}// export function fake(n) {{return n>20}}\nexport function delivery(total) {{ return total >= 5000 ? 0 : 300; }}\n");
            let lab = node_repo(vec![("src/index.js", source)]);
            let data = onboard(&lab, "draft", &[]);
            let task = &data["task"];
            assert_eq!(task["anchor"]["symbol"], "delivery");
            assert_eq!(task["anchor"]["line"], 4);
            assert!(text(&task["why"]).contains("4999, 5000, 5001"));
            assert!(text(&task["why"]).contains("синтаксис"));
            assert_eq!(task["files"], json!(["src/index.js"]));
            assert!(data["kit"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["id"] == "node"));
        },
    );
    scenario(
        "onboard: arrow functions are hinted and closed files skipped",
        &[375],
        || {
            let sources = |files: Value| {
                vec![
                    (
                        "secret.js",
                        "export function leak(n){return n>4}".to_string(),
                    ),
                    (
                        "main.js",
                        "export const delivery = total => total >= 5000 ? 0 : 300;".to_string(),
                    ),
                    (
                        "config/only.json",
                        profile_of("only-profile", files, json!(["node", "--check", "main.js"])),
                    ),
                ]
            };
            let lab = repo(&sources(json!(["secret.js", "main.js"])), true);
            let data = onboard(&lab, "selected", &[]);
            let anchor = &data["task"]["anchor"];
            assert_eq!(anchor["symbol"], "delivery");
            assert_eq!(anchor["file"], "main.js");
            assert!(text(&anchor["example"]).contains("4999, 5000, 5001"));

            let outside = repo(
                &sources(json!(["secret.js", "../other.js", "main.js"])),
                true,
            );
            put(
                outside.dir.join("other.js"),
                "export function outside(n){return n>7}",
            );
            let out = invoke(&outside, &["config/only.json"]);
            if out.code == 0 {
                let data = out.json();
                assert_ne!(data["status"], "selected");
                assert!(!data["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item == "config/only.json"));
                assert_ne!(data["task"]["anchor"]["file"], "../other.js");
            }
        },
    );
    scenario(
        "onboard: unknown command is neither run nor installed",
        &[376],
        || {
            let local=json!({"version":1,"name":"local-profile","files":["src/index.js"],"checks":[{"name":"external","argv":["unlisted-local-check"],"timeoutMs":60000}]}).to_string();
            let lab = node_repo(vec![("config/only.json", local)]);
            let data = onboard(&lab, "selected", &["config/only.json"]);
            let kit = &data["kit"];
            assert_eq!(kit["ready"], false);
            assert!(kit["missing"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == "unlisted-local-check"));
            let tool = kit["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["id"] == "unlisted-local-check")
                .unwrap();
            assert_eq!(tool["state"], "missing");
        },
    );
}

fn guides() {
    scenario(
        "onboard work: draft offers no launch templates",
        &[377],
        || {
            let data = work(&node_repo(vec![]), "draft", &[]);
            no_execution(&data);
            let explanation = text(&data["work"]["explanation"]);
            assert!(explanation.to_lowercase().contains("соглас"));
            assert!(explanation.contains("Git"));
            let next = format!(
            "Согласуйте файлы и команды. Сохраните profile как .zodchi/profiles/{}.json и добавьте в Git отдельным коммитом.",
            text(&data["profile"]["name"])
        );
            assert_eq!(data["next"], next.as_str());
            assert!(!data["task"].is_null());
        },
    );
    scenario(
        "onboard work: selected profile gives argv templates and duties",
        &[378],
        || {
            let lab = node_repo(vec![("config/only.json", profile("only-profile"))]);
            let data = work(&lab, "selected", &[]);
            let guide = &data["work"];
            assert_eq!(guide["profilePath"], "config/only.json");
            assert_eq!(guide["profilePath"], data["source"]);
            for argv in guide["templates"].as_object().unwrap().values() {
                assert_eq!(argv[2], data["source"]);
            }
            assert_eq!(guide["checks"], json!(["syntax-1"]));
            assert_eq!(
                guide["templates"],
                json!({
                    "prove":["project","work","config/only.json","GOAL_FILE","--prove","CHECK"],
                    "regression":["project","work","config/only.json","GOAL_FILE","--regression"]
                })
            );
            for part in [
                "--trust-here",
                "явного согласия",
                "сначала должна упасть",
                "проходящая базовая проверка и ревью",
                "перенос результата — отдельный шаг",
            ] {
                assert!(text(&guide["explanation"]).contains(part), "{part}");
            }
        },
    );
    scenario(
        "onboard work: two profiles give no templates before choice",
        &[379],
        || {
            let lab = two_profiles();
            let ambiguous = work(&lab, "choose", &[]);
            no_execution(&ambiguous);
            assert!(text(&ambiguous["work"]["explanation"]).contains("отслеживаемый в Git профиль"));
            matching_alternatives(&ambiguous);
            let chosen = work(&lab, "selected", &["config/second.json"]);
            assert_eq!(chosen["work"]["profilePath"], "config/second.json");
        },
    );
    scenario("onboard work: without git stays read only", &[380], || {
        no_execution(&work(&plain(), "unknown", &[]));
    });
}

pub fn run() {
    hints();
    statuses();
    choices();
    anchors_and_kit();
    guides();
}
