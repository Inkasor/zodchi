use crate::lab::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

// Running any project script or source file leaves a visible marker.
const TRAP: &str = "require('node:fs').writeFileSync('executed.txt','');\n";
const FIXTURE: &str = "// fixture\n";
const EMPTY: &str = "{}\n";

type Files = Vec<(&'static str, String)>;
type Snapshot = (BTreeMap<String, Option<Vec<u8>>>, String, String);

fn package() -> String {
    let run = "node trap.cjs";
    json!({"scripts": {
        "preinstall": run, "install": run, "postinstall": run, "prepare": run,
        "build": run, "test": run, "lint": run
    }})
    .to_string()
        + "\n"
}

fn javascript() -> Files {
    vec![
        ("package.json", package()),
        ("trap.cjs", TRAP.into()),
        ("src/index.js", TRAP.into()),
    ]
}

fn typescript() -> Files {
    vec![
        ("package.json", package()),
        ("trap.cjs", TRAP.into()),
        ("api/tsconfig.json", EMPTY.into()),
        ("api/src/index.ts", FIXTURE.into()),
        ("web/tsconfig.json", EMPTY.into()),
        ("web/src/index.ts", FIXTURE.into()),
    ]
}

fn unity() -> Files {
    vec![
        ("Assets/Game.cs", FIXTURE.into()),
        ("Packages/manifest.json", EMPTY.into()),
        ("ProjectSettings/ProjectVersion.txt", FIXTURE.into()),
        ("Game.sln", FIXTURE.into()),
        ("Assembly-CSharp.csproj", FIXTURE.into()),
    ]
}

// A private Git repository inside its own Lab.
fn repository(files: Files, committed: bool) -> Lab {
    let lab = Lab::new();
    put(lab.home.join("empty.config"), "");
    for (file, text) in files {
        lab.write(file, text);
    }
    lab.init();
    if committed {
        lab.commit();
    }
    lab
}

// The PATH holds only the directories of node and git.
fn tool(lab: &Lab, args: &[&str]) -> Value {
    let mut c = lab.cli_cmd(args);
    c.env("PATH", lab.minimal_path())
        .env("GIT_CEILING_DIRECTORIES", &lab.dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", lab.home.join("empty.config"));
    let out = lab.launch(&mut c, &[]);
    assert!(
        matches!(out.code, 0 | 1),
        "{args:?} {} {}",
        out.stdout,
        out.stderr
    );
    out.json()
}

fn walk(dir: &Path, prefix: &str, files: &mut BTreeMap<String, Option<Vec<u8>>>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().to_string_lossy().into_owned();
        if prefix.is_empty() && name == ".git" {
            continue;
        }
        let path = entry.path();
        let rel = format!("{prefix}{name}");
        if fs::metadata(&path).unwrap().is_file() {
            files.insert(rel, Some(fs::read(&path).unwrap()));
        } else {
            walk(&path, &format!("{rel}/"), files);
            files.insert(rel, None);
        }
    }
}

fn snapshot(lab: &Lab) -> Snapshot {
    let mut files = BTreeMap::new();
    walk(&lab.repo, "", &mut files);
    (
        files,
        lab.git(&["ls-files", "--stage"]),
        lab.git(&["for-each-ref"]),
    )
}

fn game(lab: &Lab) -> (Value, Value) {
    let before = snapshot(lab);
    let value = tool(lab, &["doctor", "game"]);
    assert_eq!(snapshot(lab), before);
    assert!(!lab.path("executed.txt").exists());
    assert_eq!(value["command"], "doctor");
    assert!(value["ok"].is_boolean());
    assert!(value["tentativeKinds"].is_array());
    assert!(value["notes"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_string));
    assert!(value["profiles"].is_array());
    assert!(value["tools"].is_array());
    let recommended = tool(lab, &["recommend"]);
    assert_eq!(value["status"], recommended["status"]);
    (value, recommended)
}

fn ids(list: &Value) -> Vec<String> {
    let mut ids: Vec<String> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            item.as_str()
                .or_else(|| item["id"].as_str())
                .unwrap()
                .to_owned()
        })
        .collect();
    ids.sort();
    ids
}

fn row<'a>(list: &'a Value, id: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .expect(id)
}

fn assert_drafts(lab: &Lab, value: &Value, recommended: &Value, kind: &str, names: &[&str]) {
    assert_eq!(value["status"], "draft");
    let profiles = value["profiles"].as_array().unwrap();
    let mut found: Vec<&str> = profiles
        .iter()
        .map(|item| item["name"].as_str().unwrap())
        .collect();
    found.sort();
    assert_eq!(found, names);
    for profile in profiles {
        let name = profile["name"].as_str().unwrap();
        let draft = recommended["drafts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["profile"]["name"] == name)
            .expect(name);
        let expected_kind = if name == "javascript-root" {
            "javascript"
        } else {
            kind
        };
        assert_eq!(profile["kind"], expected_kind, "{name}");
        let files = draft["profile"]["files"].as_array().unwrap().len();
        assert_eq!(profile["files"], json!(files), "{name}");
        let checks: Vec<&Value> = draft["profile"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|check| &check["name"])
            .collect();
        assert_eq!(profile["checks"], json!(checks), "{name}");
        let single = tool(lab, &["doctor", "draft", name]);
        assert_eq!(ids(&profile["requirements"]), ids(&single["requirements"]));
        let mut absent = Vec::new();
        for id in single["requirements"].as_array().unwrap() {
            let id = id.as_str().unwrap();
            let expected = row(&single["tools"], id);
            assert_eq!(row(&value["tools"], id)["state"], expected["state"], "{id}");
            if expected["state"] == "missing" {
                absent.push(id.to_owned());
            }
        }
        absent.sort();
        assert_eq!(ids(&profile["missing"]), absent, "{name}");
    }
}

fn requires(profile: &Value, id: &str) -> bool {
    profile["requirements"]
        .as_array()
        .unwrap()
        .contains(&json!(id))
}

fn tentative(kind: &str, files: Files) {
    let lab = repository(files, false);
    let (value, recommended) = game(&lab);
    assert_eq!(value["status"], "unknown");
    assert_eq!(value["tentativeKinds"], recommended["tentativeKinds"]);
    assert_eq!(value["tentativeKinds"], json!([kind]));
    assert_eq!(value["profiles"], json!([]));
    assert!(value["notes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|note| note.as_str().unwrap().contains("Сделайте первый коммит")));
}

pub fn run() {
    scenario(
        "doctor game reports a JavaScript draft without running project scripts",
        &[405],
        || {
            let lab = repository(javascript(), true);
            let (value, recommended) = game(&lab);
            assert_drafts(
                &lab,
                &value,
                &recommended,
                "javascript",
                &["javascript-root"],
            );
            let profile = &value["profiles"][0];
            assert!(requires(profile, "node"));
            assert_eq!(profile["missing"], json!([]));
        },
    );
    scenario(
        "doctor game reports every TypeScript draft regardless of installed tsc",
        &[406],
        || {
            let lab = repository(typescript(), true);
            let (value, recommended) = game(&lab);
            assert_drafts(
                &lab,
                &value,
                &recommended,
                "typescript",
                &["javascript-root", "typescript-api", "typescript-web"],
            );
            for profile in value["profiles"].as_array().unwrap() {
                let id = if profile["kind"] == "typescript" {
                    "tsc"
                } else {
                    "node"
                };
                assert!(requires(profile, id), "{}", profile["name"]);
            }
        },
    );
    scenario(
        "doctor game reports a Unity draft without a dotnet draft",
        &[407],
        || {
            let lab = repository(unity(), true);
            let (value, recommended) = game(&lab);
            assert_drafts(&lab, &value, &recommended, "unity", &["unity-root"]);
            assert!(requires(&value["profiles"][0], "csharpier"));
        },
    );
    scenario(
        "doctor game keeps the javascript kind tentative before the first commit",
        &[408],
        || tentative("javascript", javascript()),
    );
    scenario(
        "doctor game keeps the typescript kind tentative before the first commit",
        &[409],
        || {
            let mut files = typescript();
            files.push(("tsconfig.json", EMPTY.into()));
            tentative("typescript", files);
        },
    );
    scenario(
        "doctor game keeps the unity kind tentative before the first commit",
        &[410],
        || tentative("unity", unity()),
    );
    scenario(
        "doctor game follows recommend for a tracked profile and runs no check",
        &[411],
        || {
            let lab = repository(javascript(), true);
            let mut profile = tool(&lab, &["recommend"])["drafts"][0]["profile"].clone();
            profile["checks"] = json!([
                {"name": "marker", "argv": ["node", "trap.cjs"], "timeoutMs": 60000}
            ]);
            profile.as_object_mut().unwrap().remove("tools");
            lab.write(".zodchi/profile.json", profile.to_string() + "\n");
            lab.commit();
            let (value, _) = game(&lab);
            assert_eq!(value["status"], "selected");
        },
    );
}
