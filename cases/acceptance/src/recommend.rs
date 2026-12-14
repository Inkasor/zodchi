use crate::lab::*;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

const FILES: [(&str, &[&str]); 6] = [
    ("rust", &["Cargo.toml", "Cargo.lock", "src/main.rs"]),
    (
        "typescript",
        &["package.json", "tsconfig.json", "src/index.ts"],
    ),
    ("javascript", &["package.json", "src/index.js"]),
    (
        "unity",
        &[
            "Assets/Game.cs",
            "Packages/manifest.json",
            "ProjectSettings/ProjectVersion.txt",
        ],
    ),
    ("dotnet", &["App.csproj", "Program.cs"]),
    (
        "bsl",
        &[
            "Configuration.xml",
            "src/CommonModules/Sample/Ext/Module.bsl",
        ],
    ),
];
const PROFILE: &str = ".zodchi/profile.json";

fn files_of(kind: &str) -> &'static [&'static str] {
    FILES.iter().find(|(name, _)| *name == kind).unwrap().1
}

fn fixture(lab: &Lab, files: &[&str]) {
    for &path in files {
        let body = if path.ends_with(".json") {
            "{}\n"
        } else if path == "Cargo.toml" {
            "[package]\nname = 'fixture'\nversion = '0.1.0'\n"
        } else {
            "// fixture\n"
        };
        lab.write(path, body);
    }
}

fn committed(files: &[&str]) -> Lab {
    let lab = Lab::new();
    fixture(&lab, files);
    lab.init();
    lab.commit();
    lab
}

fn run_cli(lab: &Lab, args: &[&str]) -> Out {
    let mut c = lab.cli_cmd(args);
    c.env("PATH", lab.minimal_path());
    lab.launch(&mut c, &[])
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if rel == ".git" {
            continue;
        }
        if path.is_dir() {
            out.push((rel, None));
            walk(root, &path, out);
        } else {
            out.push((rel, Some(fs::read(&path).unwrap())));
        }
    }
}

type Snapshot = (Vec<(String, Option<Vec<u8>>)>, Vec<String>);
fn snapshot(lab: &Lab) -> Snapshot {
    let mut tree = Vec::new();
    walk(&lab.repo, &lab.repo, &mut tree);
    tree.sort();
    let mut state = Vec::new();
    if lab.path(".git").exists() {
        state.push(lab.git(&["ls-files", "--stage"]));
        state.push(lab.git(&["for-each-ref"]));
        state.push(lab.git(&[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
        ]));
    }
    (tree, state)
}

fn inspect(lab: &Lab) -> Value {
    let before = snapshot(lab);
    let result = run_cli(lab, &["recommend"]).ok_json();
    assert!(result.get("then").is_none());
    assert_eq!(run_cli(lab, &["recommend"]).ok_json(), result);
    assert_eq!(snapshot(lab), before);
    let status = result["status"].as_str().unwrap();
    assert!(["selected", "choose", "draft", "unknown"].contains(&status));
    assert!(result["candidates"].is_array());
    assert!(result["drafts"].is_array());
    assert!(result["notes"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_string));
    result
}

fn assert_selected(result: &Value, path: &str) {
    assert_eq!(result["status"], "selected");
    let candidates = result["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    let candidate = &candidates[0];
    assert_eq!(candidate["path"], path);
    assert!(candidate["score"].is_number());
    assert!([&candidate["path"], &candidate["name"]].contains(&&result["selected"]));
}

fn assert_nothing_selected(result: &Value) {
    assert!(result["status"] == "draft" || result["status"] == "unknown");
    assert_eq!(result.get("selected"), Some(&Value::Null));
    assert!(!result["notes"].as_array().unwrap().is_empty());
}

fn find_kind(list: &Value, kind: &str) -> Value {
    list.as_array()
        .expect("drafts must be an array")
        .iter()
        .find(|item| item["kind"] == kind)
        .unwrap_or_else(|| panic!("missing {kind} draft"))
        .clone()
}

fn draft(kind: &str) -> Value {
    let lab = committed(files_of(kind));
    find_kind(&inspect(&lab)["drafts"], kind)
}

fn listed_drafts(files: &[&str]) -> Value {
    inspect(&committed(files))["drafts"].clone()
}

fn profile_readable(lab: &Lab, expected: &Value) {
    let out = run_cli(lab, &["doctor", "profile", PROFILE]);
    assert!(matches!(out.code, 0 | 1));
    let got = out.json();
    assert_eq!(got["command"], "doctor");
    assert_eq!(got["profile"], expected["name"]);
    assert!(got["requirements"].is_array() && got["slots"].is_object());
    assert_selected(&inspect(lab), PROFILE);
}

fn add_profile(lab: &Lab, path: &str, profile: &Value) {
    lab.write(
        path,
        format!("{}\n", serde_json::to_string_pretty(profile).unwrap()),
    );
}

fn inspect_uncommitted(files: &[&str]) -> Value {
    let lab = Lab::new();
    fixture(&lab, files);
    lab.init();
    let result = inspect(&lab);
    assert_eq!(result["status"], "unknown");
    assert_eq!(result.get("selected"), Some(&Value::Null));
    assert_eq!(result["candidates"], json!([]));
    assert_eq!(result["drafts"], json!([]));
    assert!(result["notes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|note| note.as_str().unwrap().contains("Сделайте первый коммит")));
    assert_eq!(lab.git(&["ls-files", "--stage"]), "");
    result
}

fn test_hint(script: &str, files: &[(&str, &str)]) -> Value {
    let lab = Lab::new();
    lab.write(
        "package.json",
        format!("{}\n", json!({"scripts": {"test": script}})),
    );
    for &(path, body) in files {
        lab.write(path, body);
    }
    lab.init();
    lab.commit();
    let result = inspect(&lab);
    result["drafts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["profile"]["name"] == "javascript-root")
        .expect("missing javascript-root draft")["testHint"]
        .clone()
}

fn draft_scenario(kind: &str, files: &[&str]) {
    let lab = Lab::new();
    let reversed: Vec<&str> = files.iter().rev().copied().collect();
    let listed = listed_drafts(files);
    assert_eq!(listed_drafts(&reversed), listed);
    find_kind(&listed, kind);
    let found = draft(kind);
    assert!(found["notes"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_string));
    let profile = &found["profile"];
    assert_eq!(profile["version"], 1);
    let checks = profile["checks"].as_array().unwrap();
    if kind == "unity" {
        for check in checks {
            let program = check["argv"][0].as_str().unwrap_or_default();
            assert!(!program.to_lowercase().contains("unity"));
        }
    }
    fixture(&lab, files);
    lab.init();
    add_profile(&lab, PROFILE, profile);
    lab.commit();
    profile_readable(&lab, profile);
}

pub fn run() {
    scenario(
        "directory without a repository is reported and left untouched",
        &[381],
        || {
            let lab = Lab::new();
            fixture(&lab, files_of("rust"));
            assert_nothing_selected(&inspect(&lab));
            assert!(!lab.path(".git").exists());
        },
    );
    scenario(
        "repository before the first commit is reported and left untouched",
        &[382],
        || {
            let lab = Lab::new();
            fixture(&lab, files_of("rust"));
            lab.init();
            assert_nothing_selected(&inspect(&lab));
        },
    );
    for (id, (kind, files)) in (383u16..).zip(FILES) {
        scenario(
            &format!("{kind} kind is tentative before the first commit"),
            &[id],
            || {
                assert_eq!(inspect_uncommitted(files)["tentativeKinds"], json!([kind]));
            },
        );
    }
    scenario(
        "generated solution files do not add dotnet to a Unity project",
        &[389],
        || {
            let mut files = files_of("unity").to_vec();
            files.extend(["Game.sln", "Assembly-CSharp.csproj"]);
            assert_eq!(
                inspect_uncommitted(&files)["tentativeKinds"],
                json!(["unity"])
            );
        },
    );
    scenario(
        "nested files and directories named as markers give no tentative kind",
        &[390],
        || {
            let result = inspect_uncommitted(&[
                "Assets/readme.txt",
                "Cargo.toml/readme.txt",
                "sub/App.csproj",
                "sub/Configuration.xml",
                "sub/package.json",
                "sub/tsconfig.json",
            ]);
            assert_eq!(result["tentativeKinds"], json!([]));
            assert_eq!(result["notes"].as_array().unwrap().len(), 1);
        },
    );
    scenario(
        "BSL draft keeps Cyrillic paths with spaces and is a readable profile",
        &[391],
        || {
            let paths = [
                "CommonModules/ОбменЭДО/Ext/Module.bsl",
                "Документы и отчёты/Реализация Товаров.bsl",
            ];
            let lab = committed(&paths);
            let result = inspect(&lab);
            assert_eq!(result["status"], "draft");
            let found = find_kind(&result["drafts"], "bsl");
            let files = &found["profile"]["files"];
            let mut actual: Vec<&str> = files
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f.as_str().unwrap())
                .collect();
            actual.sort();
            let mut expected = paths.to_vec();
            expected.sort();
            assert_eq!(actual, expected);
            add_profile(&lab, PROFILE, &found["profile"]);
            lab.commit();
            profile_readable(&lab, &found["profile"]);
            assert_eq!(json_file(lab.path(PROFILE))["files"], *files);
        },
    );
    scenario(
        ".NET draft leaves out test sources with Cyrillic and capitalised names",
        &[392],
        || {
            let lab = committed(&[
                "App.csproj",
                "Заказ.cs",
                "ЗаказTests.cs",
                "ЭДОTests.cs",
                "HTTPTests.cs",
                "ЗаказTests/Помощник.cs",
                "ЭДОTests/Помощник.cs",
            ]);
            let found = find_kind(&inspect(&lab)["drafts"], "dotnet");
            assert_eq!(found["profile"]["files"], json!(["Заказ.cs"]));
        },
    );
    scenario(
        "test hint finds a test script and a source with Cyrillic names",
        &[393],
        || {
            let hint = test_hint(
            "node tests/Заказ.js",
            &[
                ("src/Заказ.js", "export const total = 1;\n"),
                ("tests/Заказ.js", "import assert from 'node:assert';\nimport { total } from '../src/Заказ.js';\n"),
            ],
        );
            assert_eq!(hint["file"], "src/Заказ.js");
        },
    );
    scenario(
        "test hint ranks a Cyrillic source by its imported names",
        &[394],
        || {
            let hint = test_hint(
            "node tests/Заказ.js && node tests/other.js",
            &[
                ("src/Заказ.js", "export const total = 1;\nexport const count = 2;\n"),
                ("src/other.js", "export const other = 1;\n"),
                ("tests/Заказ.js", "import assert from 'node:assert';\nimport { total, count } from '../src/Заказ.js';\n"),
                ("tests/other.js", "import assert from 'node:assert';\nimport { other } from '../src/other.js';\n"),
            ],
        );
            assert_eq!(hint["file"], "src/Заказ.js");
        },
    );
    scenario(
        "single tracked profile is selected and an untracked one is ignored",
        &[395],
        || {
            let profile = draft("rust")["profile"].clone();
            let lab = Lab::new();
            fixture(&lab, files_of("rust"));
            lab.init();
            add_profile(&lab, PROFILE, &profile);
            lab.commit();
            add_profile(&lab, ".zodchi/profiles/untracked.json", &profile);
            assert_selected(&inspect(&lab), PROFILE);
        },
    );
    scenario("several tracked profiles require a choice", &[396], || {
        let profile = draft("rust")["profile"].clone();
        let lab = Lab::new();
        fixture(&lab, files_of("rust"));
        lab.init();
        let paths = [".zodchi/profiles/a.json", ".zodchi/profiles/b.json"];
        for path in paths {
            add_profile(&lab, path, &profile);
        }
        lab.commit();
        let result = inspect(&lab);
        assert_eq!(result["status"], "choose");
        assert_eq!(result.get("selected"), Some(&Value::Null));
        let mut actual: Vec<&str> = result["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["path"].as_str().unwrap())
            .collect();
        actual.sort();
        assert_eq!(actual, paths);
    });
    scenario("dirty worktree keeps its changes", &[397], || {
        let profile = draft("rust")["profile"].clone();
        let lab = Lab::new();
        fixture(&lab, files_of("rust"));
        lab.init();
        add_profile(&lab, PROFILE, &profile);
        lab.commit();
        lab.write("src/main.rs", "// changed\n");
        lab.write("notes.txt", "untracked\n");
        assert_selected(&inspect(&lab), PROFILE);
    });
    scenario("profile commands are never executed", &[398], || {
        let mut profile = draft("rust")["profile"].clone();
        let mut check = profile["checks"][0].clone();
        check["name"] = json!("marker");
        check["argv"] = json!(["node", "marker.mjs"]);
        check.as_object_mut().unwrap().remove("slot");
        profile.as_object_mut().unwrap().remove("tools");
        profile["checks"] = json!([check]);
        let lab = Lab::new();
        fixture(&lab, files_of("rust"));
        lab.init();
        lab.write(
            "marker.mjs",
            "import { writeFileSync } from 'node:fs';\nwriteFileSync('ran.txt', 'ran');\n",
        );
        add_profile(&lab, PROFILE, &profile);
        lab.commit();
        assert_selected(&inspect(&lab), PROFILE);
        assert!(!lab.path("ran.txt").exists());
    });
    for (id, (kind, files)) in (399u16..).zip(FILES) {
        let name = format!("{kind} draft has valid slot bindings and is a readable profile");
        scenario(&name, &[id], || draft_scenario(kind, files));
    }
}
