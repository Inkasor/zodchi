//! Black-box scenarios for `project guide`: every run must stay read-only and leak nothing.
use crate::lab::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const SOURCE_TOKEN: &str = "GUIDE_SOURCE_MARKER";
const PRESET_TOKEN: &str = "GUIDE_PRESET_MARKER";
type Tree = Vec<(PathBuf, Vec<u8>)>;

// Running any project code leaves this file outside the repository.
fn marker(l: &Lab) -> PathBuf {
    l.dir.join("input").join("executed.txt")
}

fn trap(l: &Lab) -> String {
    format!(
        "import fs from 'node:fs';\nfs.writeFileSync({}, 'x');\n",
        json!(marker(l).to_string_lossy())
    )
}

fn profile(name: &str) -> String {
    let data = json!({"version":1,"name":name,"files":["src/index.js"],
        "checks":[{"name":"syntax-1","slot":"test","argv":["node","--test","src/index.js"],"timeoutMs":60000}],
        "tools":{"test":"node"}});
    format!("{data:#}\n")
}

fn fixture(extra: &[(&str, &str)]) -> Lab {
    let l = Lab::new();
    std::fs::create_dir_all(l.dir.join("input")).unwrap();
    let scripts: serde_json::Map<String, Value> =
        ["preinstall", "install", "prepare", "build", "test", "lint"]
            .into_iter()
            .map(|name| (name.to_owned(), json!("node src/index.js")))
            .collect();
    l.write(
        "package.json",
        json!({"name":"demo","type":"module","scripts":scripts}).to_string(),
    );
    l.write("src/index.js", format!("// {SOURCE_TOKEN}\n{}", trap(&l)));
    for &(file, text) in extra {
        l.write(file, text);
    }
    l.init();
    l.git(&["config", "commit.gpgsign", "false"]);
    l.git(&["config", "core.hooksPath", ".git/no-hooks"]);
    l.commit();
    l
}

fn only() -> Lab {
    fixture(&[("config/only.json", &profile("only-profile"))])
}

fn two() -> Lab {
    fixture(&[
        ("config/first.json", &profile("first-profile")),
        ("config/second.json", &profile("second-profile")),
    ])
}

fn hash(path: &Path) -> Vec<u8> {
    Sha256::digest(std::fs::read(path).unwrap()).to_vec()
}

fn walk(root: &Path, dir: &Path, skip: &str, tree: &mut Tree) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let rel = path.strip_prefix(root).unwrap().to_path_buf();
        if rel == Path::new(skip) {
            continue;
        }
        let meta = std::fs::symlink_metadata(&path).unwrap();
        let digest = if meta.is_file() {
            hash(&path)
        } else {
            Vec::new()
        };
        tree.push((rel, digest));
        if meta.is_dir() {
            walk(root, &path, skip, tree);
        }
    }
}

fn snapshot(root: &Path, skip: &str) -> Tree {
    let mut tree = Vec::new();
    walk(root, root, skip, &mut tree);
    tree.sort();
    tree
}

// Field order matters: git status runs before the index is hashed.
fn state(l: &Lab) -> (String, String, String, Tree, Vec<u8>, Tree, Tree) {
    (
        l.head(),
        l.git(&["status", "--porcelain", "--untracked-files=all"]),
        l.git(&["diff", "--cached", "--name-only"]),
        snapshot(&l.repo, ".git"),
        hash(&l.path(".git/index")),
        snapshot(&l.home, ""),
        snapshot(&l.store, ""),
    )
}

fn untouched(l: &Lab) {
    assert!(!marker(l).exists(), "guide ran project code");
    assert!(!l.path(".git/zodchi-project").exists());
}

fn no_leak(l: &Lab, out: &str) {
    let fold = |s: &str| {
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s.to_owned()
        }
    };
    let haystack = fold(out);
    for raw in [SOURCE_TOKEN, PRESET_TOKEN, "fs.writeFileSync("] {
        assert!(!out.contains(raw), "leak: {raw}");
    }
    let mut dirs = vec![
        l.dir.clone(),
        l.repo.clone(),
        l.home.clone(),
        l.store.clone(),
        l.dir.join("tmp"),
        l.dir.join("input"),
        std::env::temp_dir(),
    ];
    dirs.extend(
        ["HOME", "USERPROFILE"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from),
    );
    let real: Vec<_> = dirs
        .iter()
        .filter_map(|d| std::fs::canonicalize(d).ok())
        .collect();
    dirs.extend(real);
    for dir in dirs {
        let text = dir.to_string_lossy();
        let text = text
            .strip_prefix(r"\\?\")
            .unwrap_or(&text)
            .trim_end_matches(['/', '\\']);
        if text.len() < 2 {
            continue;
        }
        let quoted = json!(text).to_string();
        for form in [
            text.to_owned(),
            quoted[1..quoted.len() - 1].to_owned(),
            text.replace('\\', "/"),
        ] {
            assert!(!haystack.contains(&fold(&form)), "absolute path in output");
        }
    }
    let mut prev = ' ';
    for (i, c) in out.char_indices() {
        if prev.is_whitespace() || prev == '"' || prev == '\'' {
            let rest = &out[i..];
            let b = rest.as_bytes();
            let drive = b.len() > 2
                && b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'\\' | b'/');
            let unix = ["/tmp/", "/home/", "/Users/", "/var/"]
                .iter()
                .any(|p| rest.starts_with(p));
            assert!(!drive && !unix, "absolute path in output");
        }
        prev = c;
    }
}

fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().flat_map(strings).collect(),
        Value::Object(o) => o.values().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

fn assert_guide(data: &Value) {
    let version = json_file(source().join("plugins/zodchi/plugin.json"))["version"].clone();
    assert!(version.as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(data["version"], version);
    assert_eq!(data["readOnly"], true);
    for (key, fields) in [
        ("preset", &["source", "roles"][..]),
        (
            "onboard",
            &[
                "status",
                "profilePath",
                "options",
                "checks",
                "missing",
                "task",
            ][..],
        ),
    ] {
        let object = data[key].as_object().expect(key);
        for field in fields {
            assert!(object.contains_key(*field), "{key}.{field}");
        }
    }
    let onboard = &data["onboard"];
    assert!(onboard["status"].is_string());
    assert!(onboard["profilePath"].is_null() || onboard["profilePath"].is_string());
    assert!(onboard["options"]
        .as_array()
        .is_some_and(|a| a.iter().all(Value::is_string)));
    assert!(onboard["checks"].is_array() && onboard["missing"].is_array());
    assert!(onboard["task"].is_null() || onboard["task"].is_object());
    assert!(data["history"].is_array());
    assert!(data["next"].as_str().is_some_and(|s| !s.is_empty()));
    let commands = data.get("commands").expect("commands");
    for item in strings(commands) {
        assert!(!item.is_empty() && !item.contains(char::is_whitespace));
        assert!(
            !Path::new(item).is_absolute() && !item.starts_with('/'),
            "absolute path in commands"
        );
    }
}

fn raw(l: &Lab, args: &[&str]) -> Out {
    let mut c = l.cli_cmd(&[&["project", "guide"][..], args].concat());
    c.env("PATH", l.minimal_path());
    l.launch(&mut c, &[])
}

fn guide(l: &Lab, args: &[&str]) -> Value {
    let before = state(l);
    let out = raw(l, args);
    out.ok();
    assert_eq!(state(l), before, "guide changed the project or home");
    assert_eq!(before.2, "");
    untouched(l);
    no_leak(l, &format!("{}{}", out.stdout, out.stderr));
    let data = out.json();
    assert_guide(&data);
    data
}

fn no_transfer(data: &Value) {
    for token in strings(&data["commands"]) {
        assert!(token != "--commit" && !token.starts_with("--commit="));
    }
}

fn blocked(data: &Value) {
    assert_eq!(data["onboard"]["runnable"], false);
    assert_eq!(data["commands"].get("work"), Some(&Value::Null));
    no_transfer(data);
}

pub fn run() {
    scenario("guide selects the only tracked profile", &[299], || {
        let l = only();
        let data = guide(&l, &[]);
        let onboard = &data["onboard"];
        assert_eq!(onboard["status"], "selected");
        assert_eq!(onboard["profilePath"], "config/only.json");
        assert_eq!(onboard["checks"], json!(["syntax-1"]));
        assert!(onboard["task"]["title"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
        assert_eq!(
            data["commands"]["onboard"],
            json!(["onboard", "config/only.json"])
        );
    });

    scenario("guide asks to choose between two profiles", &[300], || {
        let l = two();
        let ambiguous = guide(&l, &[]);
        assert_eq!(ambiguous["onboard"]["status"], "choose");
        assert_eq!(ambiguous["onboard"]["profilePath"], Value::Null);
        let mut options = strings(&ambiguous["onboard"]["options"]);
        options.sort_unstable();
        assert_eq!(options, ["config/first.json", "config/second.json"]);
        let chosen = guide(&l, &["config/second.json"]);
        assert_eq!(chosen["onboard"]["status"], "selected");
        assert_eq!(chosen["onboard"]["profilePath"], "config/second.json");
    });

    scenario("guide drafts without saving a profile", &[301], || {
        let l = fixture(&[]);
        let data = guide(&l, &[]);
        assert_eq!(data["onboard"]["status"], "draft");
        assert_eq!(data["onboard"]["profilePath"], Value::Null);
        assert!(!l.path(".zodchi").exists());
    });

    scenario(
        "guide honours a personal preset outside the repo",
        &[302],
        || {
            let l = only();
            let plain = guide(&l, &[]);
            let mut roles = plain["preset"]["roles"].clone();
            assert!(roles.is_object());
            roles["plan"] = json!({"provider":"codex","model":"user-model","effort":"medium"});
            put(l.store.join("project-preset.json"), roles.to_string());
            let personal = guide(&l, &[]);
            assert_eq!(plain["preset"]["source"], "base");
            assert_eq!(personal["preset"]["source"], "personal");
            assert_eq!(personal["preset"]["roles"]["plan"]["model"], "user-model");
            assert!(personal["preset"]["roles"].is_object());
        },
    );

    scenario(
        "guide blocks work on a broken personal preset",
        &[303],
        || {
            let l = only();
            let secret = "guide-private-value";
            put(
                l.store.join("project-preset.json"),
                format!("{{\"plan\":{{\"model\":\"{PRESET_TOKEN}-{secret}\""),
            );
            let data = guide(&l, &[]);
            assert!(data["next"].as_str().unwrap().contains("project preset"));
            assert!(!data.to_string().contains(secret), "preset value leaked");
            blocked(&data);
        },
    );

    scenario(
        "guide offers no run while choosing or drafting",
        &[304],
        || {
            let ambiguous = guide(&two(), &[]);
            let draft = guide(&fixture(&[]), &[]);
            for (data, status) in [(ambiguous, "choose"), (draft, "draft")] {
                assert_eq!(data["onboard"]["status"], status);
                blocked(&data);
            }
        },
    );

    scenario(
        "guide offers proof checks and explains transfer",
        &[305],
        || {
            let l = only();
            let data = guide(&l, &[]);
            assert_eq!(data["onboard"]["status"], "selected");
            assert_eq!(data["onboard"]["runnable"], true);
            assert!(!data["commands"]["work"].is_null());
            let work = strings(&data["commands"]["work"]);
            for flag in ["--prove", "--regression"] {
                assert!(work.contains(&flag), "missing {flag}");
            }
            no_transfer(&data);
            assert!(data["rules"].is_object());
            let transfer = data["rules"]["transfer"].as_str().unwrap();
            assert!(transfer.contains("--commit"));
            assert!(transfer.contains("отдельной команде ведущего"));
            let proof = data["rules"]["proof"].as_str().unwrap();
            assert!(proof.contains("--prove") && proof.contains("--regression"));
            assert_eq!(data["readOnly"], true);
        },
    );

    scenario("guide refuses bad arguments without echo", &[306], || {
        let l = only();
        let token = "GUIDE_ARG_MARKER";
        let cases: [&[&str]; 4] = [
            &["--GUIDE_ARG_MARKER"],
            &["-xGUIDE_ARG_MARKER"],
            &[""],
            &["config/only.json", "GUIDE_ARG_MARKER"],
        ];
        for args in cases {
            let before = state(&l);
            let out = raw(&l, args);
            out.fail();
            assert!(out.code > 0, "guide crashed");
            let text = format!("{}{}", out.stdout, out.stderr);
            assert!(!text.contains(token), "argument leaked");
            no_leak(&l, &text);
            assert_eq!(state(&l), before, "guide changed the project or home");
            untouched(&l);
        }
    });

    scenario(
        "guide describes scripted checks without coverage claims",
        &[307],
        || {
            let l = fixture(&[]);
            for file in ["src/module.js", "checks/routes.mjs", "tests/пример.js"] {
                l.write(file, trap(&l));
            }
            let cases = [
                (json!(["node", "checks/routes.mjs"]), None),
                (json!(["node", "tests/пример.js"]), None),
                (json!(["node", "--test"]), Some("запуск тестов")),
                (
                    json!(["node", "--check", "src/module.js"]),
                    Some("синтаксис"),
                ),
            ];
            for (i, (argv, _)) in cases.iter().enumerate() {
                let data = json!({"version":1,"name":"example","files":["src/module.js"],
                "checks":[{"name":"accept","argv":argv,"timeoutMs":30000}]});
                l.write(&format!("config/case-{i}.json"), data.to_string());
            }
            l.commit();
            for (i, (_, expected)) in cases.iter().enumerate() {
                let data = guide(&l, &[&format!("config/case-{i}.json")]);
                let why = data["onboard"]["task"]["why"].as_str().expect("task.why");
                if let Some(expected) = expected {
                    assert!(why.contains(expected), "missing {expected}");
                } else {
                    for claim in ["Тестов в профиле нет", "вручную", "есть запуск тестов"]
                    {
                        assert!(!why.contains(claim), "unexpected {claim}");
                    }
                    let lower = why.to_lowercase();
                    assert!(lower.contains("скрипт") && lower.contains("покрыт"));
                }
            }
        },
    );

    scenario(
        "guide drafts linked JS tests into a working profile",
        &[308],
        || {
            let check =
                "import assert from 'node:assert/strict'\nimport { fly } from '../src/flight.js'\n";
            let package = json!({"name":"demo","type":"module",
            "scripts":{"test":"node checks/routes.mjs && node checks/physics.mjs"}})
            .to_string();
            let l = fixture(&[
                ("package.json", &package),
                (
                    "src/flight.js",
                    "import './index.js';\nexport function fly(speed) { return speed > 0; }\n",
                ),
                ("checks/routes.mjs", check),
                ("checks/physics.mjs", check),
            ]);
            let data = guide(&l, &[]);
            let onboard = &data["onboard"];
            assert_eq!(onboard["status"], "draft");
            assert_eq!(onboard["profilePath"], Value::Null);
            blocked(&data);
            let save = ".zodchi/profiles/javascript-root.json";
            assert_eq!(onboard["saveAs"], save);
            assert!(!Path::new(save).is_absolute());

            let suggested = &onboard["suggestedProfile"];
            assert!(suggested.is_object(), "no suggestedProfile");
            assert_eq!(suggested["version"], 1);
            assert_eq!(suggested["name"], "javascript-root");
            assert!(suggested["files"].as_array().is_some_and(|a| !a.is_empty()));
            assert!(suggested["tools"].is_object());
            for file in strings(&suggested["files"]) {
                assert!(!Path::new(file).is_absolute() && !file.starts_with('/'));
            }
            let checks = suggested["checks"].as_array().expect("checks");
            let linked: Vec<&Value> = checks
                .iter()
                .filter(|c| c["name"].as_str().is_some_and(|n| n.starts_with("linked-")))
                .collect();
            assert_eq!(
                json!(linked),
                json!([
                    {"name":"linked-1","argv":["node","checks/routes.mjs"],"timeoutMs":120000},
                    {"name":"linked-2","argv":["node","checks/physics.mjs"],"timeoutMs":120000}
                ])
            );
            let names: Vec<Value> = checks.iter().map(|c| c["name"].clone()).collect();
            let offered = onboard["checks"].as_array().unwrap();
            for name in ["linked-1", "linked-2"] {
                assert!(names.contains(&json!(name)), "not suggested: {name}");
                assert!(offered.contains(&json!(name)), "not offered: {name}");
            }
            for name in offered {
                assert!(names.contains(name), "extra check: {name}");
            }
            assert!(!l.path(".zodchi").exists());
            assert!(!l.path(save).exists());
            untouched(&l);

            // The owner approves the draft verbatim; it must be a working profile.
            l.write(save, suggested.to_string());
            l.git(&["add", "--", save]);
            l.git(&["commit", "-q", "-m", "Register fixture profile"]);
            let ready = guide(&l, &[]);
            assert_eq!(ready["onboard"]["status"], "selected");
            assert_eq!(ready["onboard"]["runnable"], true);
            assert_eq!(ready["onboard"]["checks"], json!(names));
        },
    );
}
