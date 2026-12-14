use crate::lab::*;
use serde_json::{json, Value};
use std::fs;

const SOURCE: &str = "export const greeting = 'hello';\nexport const city = 'Тула';\n";
const CITY_PATCHED: &str = "export const greeting = 'hi';\nexport const city = 'Тула';\n";
const OTHER_SRC: &str = "export const other = 1;\n";
const LITERAL: &str = "a & echo pwned>pwned.txt | %PATH% $(whoami)";
const OK: &str = "profiles/ok.json";

type Vars<'a> = &'a [(&'a str, Option<&'a str>)];

fn profile(l: &Lab, mode: &str) -> Value {
    let mut check = l.probe("test", mode);
    if mode == "literal" {
        check["argv"].as_array_mut().unwrap().push(json!(LITERAL));
    }
    json!({"version":1,"name":"gateway","files":["app/greet.js"],"checks":[check]})
}

fn fixture() -> Lab {
    let l = Lab::greeting("valid");
    l.write("app/greet.js", SOURCE);
    l.write("app/other.js", OTHER_SRC);
    for (name, mode) in [
        ("ok", "valid"),
        ("candidate", "candidate"),
        ("fail", "1"),
        ("hang", "timeout"),
        ("literal", "literal"),
        ("tamper-other", "tamper-other"),
        ("tamper-new", "tamper-new"),
        ("tamper-self", "tamper-self"),
    ] {
        l.write(
            &format!("profiles/{name}.json"),
            profile(&l, mode).to_string(),
        );
    }
    l.commit();
    l
}

fn patch(l: &Lab, name: &str, text: &str) -> String {
    let file = l.dir.join(format!("{name}.patch.json"));
    put(&file, text);
    file.to_str().unwrap().to_owned()
}

fn good_edit() -> Value {
    json!({"file":"app/greet.js","old":"'hello'","new":"'hi'"})
}

fn good_patch(l: &Lab) -> String {
    patch(l, "good", &json!({"edits":[good_edit()]}).to_string())
}

fn snap(l: &Lab) -> (String, String, String, String) {
    (
        l.head(),
        l.git(&["status", "--porcelain", "--untracked-files=all"]),
        l.read("app/greet.js"),
        l.read("app/other.js"),
    )
}

fn invoke(l: &Lab, args: &[&str], vars: Vars) -> Out {
    let mut c = l.project_cmd(args);
    for &(key, value) in vars {
        match value {
            Some(value) => c.env(key, value),
            None => c.env_remove(key),
        };
    }
    let out = l.launch(&mut c, &[]);
    assert!(
        fs::read_dir(l.dir.join("tmp")).unwrap().next().is_none(),
        "temporary files left behind"
    );
    out
}

fn ok(l: &Lab, args: &[&str]) -> Value {
    let receipt = invoke(l, args, &[]).ok_json();
    assert_eq!(receipt["ok"], true);
    let checks: Vec<Value> = receipt["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| json!({"name":c["name"],"code":c["code"]}))
        .collect();
    assert_eq!(checks, [json!({"name":"test","code":0})]);
    let commit = if args.contains(&"--commit") {
        json!(l.head())
    } else {
        Value::Null
    };
    assert_eq!(receipt.get("commit"), Some(&commit));
    receipt
}

fn first_receipt(out: &Out) -> Value {
    serde_json::from_str(out.stdout.lines().next().expect("receipt")).expect("receipt JSON")
}

fn fails(l: &Lab, args: &[&str], vars: Vars, phase: Option<&str>) -> Value {
    let before = snap(l);
    let out = invoke(l, args, vars);
    out.fail();
    assert_eq!(snap(l), before, "{args:?}");
    let Some(phase) = phase else {
        return Value::Null;
    };
    let receipt = first_receipt(&out);
    assert_eq!(receipt["failure"], phase, "{}{}", out.stderr, out.stdout);
    receipt
}

fn lf(l: &Lab, file: &str) -> String {
    l.read(file).replace("\r\n", "\n")
}

pub fn run() {
    scenario(
        "check runs on non-Rust sources and changes nothing",
        &[271],
        || {
            let l = fixture();
            let before = snap(&l);
            ok(&l, &["check", OK]);
            assert_eq!(snap(&l), before);
        },
    );

    scenario(
        "apply is dry by default and commits named files",
        &[272],
        || {
            let l = fixture();
            let file = good_patch(&l);
            let before = snap(&l);
            let apply = ["apply", "profiles/candidate.json", file.as_str()];
            let marker = l.dir.join("runs.cwd");
            let isolated = || {
                let cwd = read(&marker);
                assert_ne!(
                    fs::canonicalize(cwd).ok(),
                    Some(fs::canonicalize(&l.repo).unwrap())
                );
                fs::remove_file(&marker).unwrap();
            };
            ok(&l, &apply);
            isolated();
            assert_eq!(snap(&l), before);
            ok(&l, &[&apply[..], &["--commit"]].concat());
            isolated();
            assert_eq!(l.git(&["rev-parse", "HEAD^"]), before.0);
            assert_eq!(
                l.git(&["diff", "--name-only", "HEAD^", "HEAD"]),
                "app/greet.js"
            );
            assert_eq!(snap(&l).1, "");
            assert_eq!(lf(&l, "app/greet.js"), CITY_PATCHED);
            assert_eq!(l.read("app/other.js"), OTHER_SRC);
        },
    );

    scenario("LF edit matches a CRLF source", &[273], || {
        let l = fixture();
        l.write("app/greet.js", SOURCE.replace('\n', "\r\n"));
        l.commit();
        let edit = json!({"edits":[{"file":"app/greet.js","old":"'hello';\nexport const city","new":"'hi';\nexport const city"}]});
        let file = patch(&l, "crlf", &edit.to_string());
        ok(&l, &["apply", "profiles/candidate.json", &file, "--commit"]);
        assert_eq!(lf(&l, "app/greet.js"), CITY_PATCHED);
    });

    scenario(
        "failed or timed out check keeps the original",
        &[274],
        || {
            let l = fixture();
            let file = good_patch(&l);
            ok(&l, &["apply", OK, &file]);
            for profile in ["profiles/fail.json", "profiles/hang.json"] {
                fails(
                    &l,
                    &["apply", profile, &file, "--commit"],
                    &[],
                    Some("checks"),
                );
            }
        },
    );

    scenario(
        "dirty repository is rejected and local work kept",
        &[275],
        || {
            let l = fixture();
            let file = good_patch(&l);
            ok(&l, &["apply", OK, &file]);
            l.write("app/other.js", "local work\n");
            fails(&l, &["apply", OK, &file, "--commit"], &[], None);
            l.write("app/other.js", OTHER_SRC);
            l.write("untracked.txt", "local work\n");
            fails(&l, &["apply", OK, &file, "--commit"], &[], None);
            assert_eq!(l.read("untracked.txt"), "local work\n");
        },
    );

    scenario(
        "unsafe ambiguous and disallowed patches are rejected",
        &[276],
        || {
            let l = fixture();
            let outside = l.dir.join("outside.js");
            put(&outside, SOURCE);
            let file = good_patch(&l);
            ok(&l, &["apply", OK, &file]);
            let with = |key: &str, value: Value| {
                let mut edit = good_edit();
                edit[key] = value;
                json!({"edits":[edit]}).to_string()
            };
            let bad = [
                "{".to_owned(),
                json!({"edits":[good_edit()],"checks":[]}).to_string(),
                with("argv", json!(["node"])),
                json!({"edits":[{"file":"app/other.js","old":"1","new":"2"}]}).to_string(),
                with("file", json!("../outside.js")),
                with("file", json!(outside)),
                with("file", json!("app/new.js")),
                with("old", json!("absent")),
                with("old", json!("export const")),
            ];
            for (index, text) in bad.iter().enumerate() {
                let file = patch(&l, &format!("bad-{index}"), text);
                let phase = if index == 0 { "patch" } else { "edit" };
                let receipt = fails(&l, &["apply", OK, &file, "--commit"], &[], Some(phase));
                if index == 7 {
                    let reason = receipt["editReason"].as_str().expect("editReason");
                    assert!(reason.contains("app/greet.js"), "{reason}");
                }
            }
            assert_eq!(read(&outside), SOURCE);
            assert!(!l.path("app/new.js").exists());
        },
    );

    scenario("non UTF-8 source is not edited", &[277], || {
        let l = fixture();
        let bytes = [0x61u8, 0xff, 0x0a];
        l.write("app/latin.js", bytes);
        let mut value = profile(&l, "valid");
        value["files"] = json!(["app/latin.js"]);
        l.write("profiles/latin.json", value.to_string());
        l.commit();
        let file = good_patch(&l);
        ok(&l, &["apply", OK, &file]);
        let edit = json!({"edits":[{"file":"app/latin.js","old":"a","new":"b"}]});
        let latin = patch(&l, "latin", &edit.to_string());
        fails(
            &l,
            &["apply", "profiles/latin.json", &latin, "--commit"],
            &[],
            Some("edit"),
        );
        assert_eq!(fs::read(l.path("app/latin.js")).unwrap(), bytes);
    });

    scenario(
        "malformed outside and untracked profiles are rejected",
        &[278],
        || {
            let l = fixture();
            let good = profile(&l, "valid");
            let outside = l.dir.join("outside.js");
            put(&outside, SOURCE);
            put(l.dir.join("outside.json"), good.to_string());
            let with = |key: &str, value: Value| {
                let mut p = good.clone();
                p[key] = value;
                p.to_string()
            };
            let check = |key: &str, value: Value| {
                let mut p = good.clone();
                p["checks"][0][key] = value;
                p.to_string()
            };
            let text = good.to_string();
            let bad = [
                "{".to_owned(),
                format!("{},}}", &text[..text.len() - 1]),
                with("version", json!(2)),
                with("extra", json!(true)),
                with("files", json!(["../outside.js"])),
                with("files", json!([outside])),
                with("files", json!(["app/missing.js"])),
                check("argv", json!("node tools/check.mjs")),
                check("shell", json!(true)),
                check("timeoutMs", json!(0)),
            ];
            for (index, data) in bad.iter().enumerate() {
                l.write(&format!("profiles/bad-{index}.json"), data);
            }
            l.commit();
            ok(&l, &["check", OK]);
            for index in 0..bad.len() {
                let file = format!("profiles/bad-{index}.json");
                fails(&l, &["check", &file], &[], None);
            }
            fails(&l, &["check", "../outside.json"], &[], None);
            let exclude = fs::read_to_string(l.path(".git/info/exclude")).unwrap_or_default();
            l.write(
                ".git/info/exclude",
                format!("{exclude}\nprofiles/untracked.json\n"),
            );
            l.write("profiles/untracked.json", good.to_string());
            fails(&l, &["check", "profiles/untracked.json"], &[], None);
        },
    );

    scenario("check arguments never pass through a shell", &[279], || {
        let l = fixture();
        let before = snap(&l);
        ok(&l, &["check", "profiles/literal.json"]);
        assert_eq!(snap(&l), before);
        assert_eq!(read(l.dir.join("runs.argv")), LITERAL);
        assert!(!l.path("pwned.txt").exists());
        assert!(!l.dir.join("pwned.txt").exists());
    });

    scenario(
        "checker tampering never reaches the original",
        &[280],
        || {
            let l = fixture();
            let file = good_patch(&l);
            ok(&l, &["apply", OK, &file]);
            for mode in ["tamper-other", "tamper-new", "tamper-self"] {
                let profile = format!("profiles/{mode}.json");
                fails(
                    &l,
                    &["apply", &profile, &file, "--commit"],
                    &[],
                    Some("checks"),
                );
            }
            assert!(!l.path("extra.txt").exists());
        },
    );

    scenario("trusted root and CLI arguments are strict", &[281], || {
        let l = fixture();
        let args = ["check", OK];
        ok(&l, &args);
        for value in [None, Some("."), Some(l.dir.to_str().unwrap())] {
            fails(&l, &args, &[("Z3_TRUSTED_ROOT", value)], None);
        }
        fails(&l, &["unknown", OK], &[], None);
        fails(&l, &["check"], &[], None);
        fails(&l, &["check", OK, "--commit"], &[], None);
        let file = good_patch(&l);
        fails(&l, &["apply", OK, &file, "--force"], &[], None);
    });

    scenario(
        "run without an absolute gateway fails offline",
        &[282],
        || {
            let l = fixture();
            ok(&l, &["check", OK]);
            let goal = l.dir.join("goal.txt");
            let args = ["run", OK, goal.to_str().unwrap(), "--commit"];
            for gateway in [None, Some("gateway")] {
                let vars = [
                    ("Z3_PROVIDER", Some("fixture")),
                    ("Z3_MODEL", Some("fixture")),
                    ("Z3_EFFORT", Some("low")),
                    ("ZODCHI_ROLES", None),
                    ("ZODCHI_CLAUDE_BIN", None),
                    ("ZODCHI_CODEX_BIN", None),
                    ("Z3_GATEWAY", gateway),
                ];
                fails(&l, &args, &vars, Some("propose"));
            }
            assert!(l.calls().is_empty());
        },
    );

    scenario(
        "missing check executable stops run before gateway starts",
        &[283],
        || {
            let l = fixture();
            let missing = "zodchi-absent-tool-5c1e8b";
            let mut value = profile(&l, "valid");
            value["checks"][0]["argv"] = json!([missing]);
            l.write("profiles/missing-tool.json", value.to_string());
            l.commit();
            // Positive control: the fixture gateway does record a start.
            let control = l.dir.join("control.txt");
            put(&control, "check the gateway fixture\n");
            invoke(&l, &["run", OK, control.to_str().unwrap()], &[]);
            let calls = l.calls();
            assert!(!calls.is_empty(), "gateway spy does not work");
            let goal = l.dir.join("goal.txt");
            let before = snap(&l);
            let out = invoke(
                &l,
                &[
                    "run",
                    "profiles/missing-tool.json",
                    goal.to_str().unwrap(),
                    "--commit",
                ],
                &[
                    ("Z3_PROVIDER", Some("codex")),
                    ("Z3_MODEL", Some("fixture")),
                    ("Z3_EFFORT", Some("low")),
                ],
            );
            out.fail();
            assert!(
                format!("{}{}", out.stderr, out.stdout).contains(missing),
                "{}{}",
                out.stderr,
                out.stdout
            );
            assert_eq!(l.calls(), calls, "gateway was started");
            assert_eq!(snap(&l), before);
            if !out.stdout.trim().is_empty() {
                let receipt = first_receipt(&out);
                assert_eq!(receipt["ok"], false);
                assert_eq!(receipt.get("commit"), Some(&Value::Null));
                assert_eq!(receipt["files"], json!([]));
                assert_eq!(receipt["checks"], json!([]));
            }
        },
    );
}
