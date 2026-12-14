use crate::lab::*;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

const ABSENT: &str = "zodchi-absent-tool-5c1e8b";

// Passes no script path in argv, so an entry point guard in the module stays inactive.
const CLIENT: &str = r#"
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
const api=await import(pathToFileURL(process.env.TOOLS_MODULE));
const found=JSON.parse(readFileSync(0,'utf8')).map(([drafts,name])=>{
 const item=api.findDraft(drafts,name);
 return item===null?null:drafts.indexOf(item);
});
console.log(JSON.stringify({main:typeof api.main,found}));
"#;

fn node() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .filter(|p| p.is_absolute())
        .map(|p| p.join(exe("node")))
        .find(|p| p.is_file())
        .expect("node required")
}

fn cli_path(l: &Lab, args: &[&str], path: &OsStr) -> Out {
    let mut c = l.cli_cmd(args);
    c.env("PATH", path);
    l.launch(&mut c, &[])
}

fn cli(l: &Lab, args: &[&str]) -> Out {
    cli_path(l, args, &l.minimal_path())
}

fn entry(l: &Lab, args: &[&str], path: &OsStr) -> Out {
    let mut c = l.product(node());
    c.arg(source().join("scripts").join("tools.mjs"))
        .args(args)
        .env("PATH", path);
    l.launch(&mut c, &[])
}

fn client(l: &Lab, input: Value) -> Value {
    let mut c = l.product(node());
    c.args(["--input-type=module", "-e", CLIENT])
        .env("TOOLS_MODULE", source().join("scripts").join("tools.mjs"));
    execute(&mut c, input.to_string().as_bytes()).ok_json()
}

fn probe(l: &Lab, module: &str, method: &str, args: Value, path: &OsStr, capture: bool) -> Value {
    let mut vars = vec![("PATH", path.to_str().unwrap())];
    if capture {
        vars.push(("CAPTURE_CLIENT_CALLS", "1"));
    }
    l.api_env(module, method, args, &vars)
}

fn check(name: &str, argv: &[&str], slot: Option<&str>) -> Value {
    let mut value = json!({"name":name,"argv":argv,"timeoutMs":60000});
    if let Some(slot) = slot {
        value["slot"] = json!(slot);
    }
    value
}

fn profile(argv: &[&str]) -> Value {
    json!({"version":1,"name":"work","files":["a.js"],"checks":[check("test", argv, None)]})
}

fn slotted() -> Value {
    json!({
        "version":1,
        "name":"slots",
        "files":["src/main.rs"],
        "tools":{"build":"cargo","format":"rustfmt","lint":"clippy","test":"cargo","lsp":"rust-analyzer"},
        "checks":[
            check("build", &["cargo", "build"], Some("build")),
            check("fmt", &["cargo", "fmt", "--check"], Some("format")),
            check("clippy", &["cargo", "clippy"], Some("lint")),
            check("test", &["cargo", "test"], Some("test"))
        ]
    })
}

fn project() -> Lab {
    let l = Lab::new();
    l.init();
    l.write("src/main.rs", "fn main() {}\n");
    l.write("a.js", "export {};\n");
    l.commit();
    l
}

fn doctor(l: &Lab, name: &str, value: &Value, path: &OsStr, extra: &[&str]) -> Out {
    let file = format!("profiles/{name}.json");
    l.write(&file, value.to_string());
    l.commit();
    let mut args = vec!["doctor", "profile", file.as_str()];
    args.extend_from_slice(extra);
    cli_path(l, &args, path)
}

fn sorted(value: &Value) -> Vec<String> {
    let mut list: Vec<String> = value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_owned())
        .collect();
    list.sort();
    list
}

fn has(value: &Value, expected: &str) -> bool {
    value
        .as_array()
        .expect("array")
        .iter()
        .any(|item| item.as_str() == Some(expected))
}

fn row<'a>(value: &'a Value, id: &str) -> &'a Value {
    value["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|item| item["id"] == id)
        .expect("tool row")
}

fn status(l: &Lab) -> String {
    l.git(&[
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignored",
    ])
}

fn draft_project(file: &str, text: &str) -> Lab {
    let l = Lab::new();
    l.write(file, text);
    l.init();
    l.commit();
    l
}

pub fn run() {
    scenario("catalog entries are fixed data", &[351], || {
        let l = Lab::new();
        cli(&l, &["doctor", "nosuchgroup"]).fail();
        let catalog = l.api("tool-catalog", "catalog", json!([]))["value"].clone();
        let entries = catalog.as_object().expect("catalog object");
        for id in [
            "node",
            "git",
            "cargo",
            "rustc",
            "rustfmt",
            "clippy",
            "claude",
            "codex",
            "dotnet",
            "bsl-analyzer",
            "rust-analyzer",
        ] {
            assert!(entries.contains_key(id), "{id}");
        }
        for (id, item) in entries {
            assert_eq!(*id, id.to_lowercase());
            let group = item["group"].as_str().expect("group");
            assert!(
                ["core", "rust", "bsl", "dotnet", "js", "provider"].contains(&group),
                "{id}"
            );
            assert_eq!(
                group == "provider",
                ["claude", "codex"].contains(&id.as_str()),
                "{id}"
            );
            assert!(item["exe"].is_string() && item["why"].is_string(), "{id}");
            assert!(
                item.get("args")
                    .is_some_and(|a| a.is_null() || a.is_array()),
                "{id}"
            );
            if let Some(install) = item.get("install").filter(|v| !v.is_null()) {
                let parts = install.as_array().expect("install array");
                assert!(
                    !parts.is_empty() && parts.iter().all(Value::is_string),
                    "{id}"
                );
            }
        }
    });

    scenario("required tools follow checks and provider", &[352], || {
        let l = project();
        let path = l.minimal_path();
        let rust = json!({"version":1,"name":"rust","files":["src/main.rs"],"checks":[
            check("fmt", &["cargo", "fmt", "--check"], None),
            check("clippy", &["cargo", "clippy"], None),
            check("test", &["cargo", "test"], None)
        ]});
        let shown = doctor(&l, "rust", &rust, &path, &[]).json();
        assert!(has(&shown["requirements"], "clippy"));
        let required = |args: Value| {
            sorted(&probe(&l, "tool-doctor", "required", args, &path, false)["value"])
        };
        assert_eq!(
            required(json!([rust])),
            ["cargo", "clippy", "git", "node", "rustc", "rustfmt"]
        );
        let plain = profile(&["node", "--test"]);
        assert_eq!(required(json!([plain])), ["git", "node"]);
        assert_eq!(required(json!([plain, "codex"])), ["codex", "git", "node"]);
    });

    scenario("inspect reports working and missing tools", &[353], || {
        let l = project();
        let path = l.minimal_path();
        let out = doctor(&l, "absent", &profile(&[ABSENT]), &path, &[]);
        out.fail();
        assert_eq!(row(&out.json(), ABSENT)["state"], "missing");
        let found = probe(
            &l,
            "tool-doctor",
            "inspect",
            json!([["node", ABSENT]]),
            &path,
            false,
        );
        let (node, absent) = (&found["value"][0], &found["value"][1]);
        assert_eq!(node["state"], "ok");
        assert!(node["version"].is_string());
        assert_eq!(absent["state"], "missing");
        assert_eq!(absent.get("version"), Some(&Value::Null));
        assert_eq!(absent.get("install"), Some(&Value::Null));
    });

    scenario(
        "unknown executable is only checked for presence",
        &[354],
        || {
            let l = project();
            let id = "zodchi-inert-tool-5c1e8b";
            let file = l.tools.join(exe(id));
            put(&file, "not a program\n");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let minimal = l.minimal_path();
            let path = std::env::join_paths(
                std::iter::once(l.tools.clone()).chain(std::env::split_paths(&minimal)),
            )
            .unwrap();
            let shown = doctor(&l, "inert", &profile(&[id]), &path, &[]).json();
            assert_ne!(row(&shown, id)["state"], "missing");
            let found = probe(&l, "tool-doctor", "inspect", json!([[id]]), &path, false);
            assert_eq!(found["value"][0]["state"], "present");
            assert_eq!(found["value"][0].get("version"), Some(&Value::Null));
        },
    );

    scenario("preflight names a missing executable", &[355], || {
        let l = project();
        let path = l.minimal_path();
        let absent = profile(&[ABSENT]);
        let out = doctor(&l, "absent", &absent, &path, &[]);
        out.fail();
        assert!(out.stdout.contains(ABSENT) || out.stderr.contains(ABSENT));
        let good = probe(
            &l,
            "tool-doctor",
            "preflight",
            json!([profile(&["node", "--test"])]),
            &path,
            false,
        );
        assert!(good.get("error").is_none());
        let bad = probe(
            &l,
            "tool-doctor",
            "preflight",
            json!([absent]),
            &path,
            false,
        );
        assert!(bad["error"]
            .as_str()
            .expect("preflight error")
            .contains(ABSENT));
    });

    scenario(
        "valid slots and legacy profiles are accepted",
        &[356],
        || {
            let l = project();
            let path = l.minimal_path();
            let value = slotted();
            let legacy = json!({"version":1,"name":"legacy","files":["a.js"],"checks":[check("test", &["node", "--test"], None)]});
            for (name, input) in [("slots", &value), ("legacy", &legacy)] {
                let shown = doctor(&l, name, input, &path, &[]).json();
                assert_ne!(shown["error"], "profile", "{name}");
                if name == "slots" {
                    assert!(shown["slots"].is_object());
                }
                let result = l.api("tool-slots", "validateSlots", json!([input]));
                assert_eq!(result["value"], *input);
                assert_eq!(
                    result["same"].as_array().expect("same keys").len(),
                    input.as_object().unwrap().len()
                );
            }
            let ids = l.api("tool-slots", "slotIds", json!([value]));
            assert_eq!(
                sorted(&ids["value"]),
                ["cargo", "clippy", "rust-analyzer", "rustfmt"]
            );
            assert_eq!(
                l.api("tool-slots", "slotIds", json!([legacy]))["value"],
                json!([])
            );
        },
    );

    scenario(
        "wrong unknown and missing slots are rejected",
        &[357],
        || {
            let l = project();
            let mut wrong = slotted();
            wrong["tools"]["format"] = json!("clippy");
            let out = doctor(&l, "wrong", &wrong, &l.minimal_path(), &[]);
            out.fail();
            assert_eq!(out.json()["error"], "profile");
            type ToolCase = (&'static str, fn(&mut Value));
            let cases: [ToolCase; 8] = [
                ("wrong formatter", |v| {
                    v["tools"]["format"] = json!("clippy")
                }),
                ("wrong linter", |v| v["tools"]["lint"] = json!("rustfmt")),
                ("unknown slot", |v| v["tools"]["deploy"] = json!("cargo")),
                ("unknown tool", |v| v["tools"]["lsp"] = json!(ABSENT)),
                ("slot without check", |v| {
                    v["tools"]["analysis"] = json!("cargo")
                }),
                ("removed check", |v| {
                    v["checks"].as_array_mut().unwrap().pop();
                }),
                ("unknown check slot", |v| {
                    v["checks"][0]["slot"] = json!("deploy")
                }),
                ("unselected check slot", |v| {
                    v["tools"].as_object_mut().unwrap().remove("format");
                }),
            ];
            for (label, change) in cases {
                let mut value = slotted();
                change(&mut value);
                let result = l.api("tool-slots", "validateSlots", json!([value]));
                assert!(result.get("error").is_some(), "{label}");
            }
        },
    );

    scenario(
        "installer accepts only catalog ids and plans without yes",
        &[358],
        || {
            let l = Lab::new();
            let path = l.minimal_path();
            for id in [ABSENT, "constructor"] {
                cli(&l, &["install", id, "--yes"]).fail();
                for args in [json!([id]), json!([id, true])] {
                    let result = probe(&l, "tool-install", "install", args, &path, true);
                    assert!(result.get("error").is_some(), "{id}");
                    assert_eq!(result["calls"], json!([]));
                }
            }
            let catalog = l.api("tool-catalog", "catalog", json!([]))["value"].clone();
            for (id, item) in catalog.as_object().expect("catalog object") {
                if !item["install"].is_array() {
                    continue;
                }
                let result = probe(&l, "tool-install", "install", json!([id]), &path, false);
                let plan = &result["value"];
                assert_eq!(plan["id"], *id);
                assert!(
                    plan["state"] == "ready" || plan["state"] == "planned",
                    "{id}"
                );
                if plan["state"] == "planned" {
                    assert_eq!(plan["command"], item["install"], "{id}");
                }
            }
        },
    );

    scenario(
        "dry rustfmt plan with empty PATH runs no command",
        &[359],
        || {
            let l = Lab::new();
            let empty = l.dir.join("empty");
            fs::create_dir(&empty).unwrap();
            let out = entry(&l, &["install", "rustfmt"], empty.as_os_str());
            let text = format!("{}{}", out.stdout, out.stderr);
            assert!(text.contains("rustfmt"));
            assert!(!out.stdout.contains(r#""installed""#));
            let catalog = l.api("tool-catalog", "catalog", json!([]))["value"].clone();
            let result = probe(
                &l,
                "tool-install",
                "install",
                json!(["rustfmt"]),
                empty.as_os_str(),
                true,
            );
            assert_eq!(result["value"]["id"], "rustfmt");
            assert_eq!(result["value"]["state"], "planned");
            assert_eq!(result["value"]["command"], catalog["rustfmt"]["install"]);
            assert_eq!(result["calls"], json!([]));
        },
    );

    scenario("codex from npm needs a native binary", &[360], || {
        let l = project();
        let shown = doctor(
            &l,
            "codex",
            &profile(&["node", "--test"]),
            &l.minimal_path(),
            &["--provider", "codex"],
        )
        .json();
        assert!(has(&shown["requirements"], "codex"));
        let present =
            json!({"id":"codex","state":"present","version":null,"hint":null,"install":null});
        let classified = |input: &Value, path: &OsStr| {
            let result = probe(
                &l,
                "tool-doctor",
                "classify",
                json!([{"checks":[]}, "codex", [input]]),
                path,
                true,
            );
            assert_eq!(result["calls"], json!([]));
            result["value"][0].clone()
        };
        let arch = std::env::consts::ARCH;
        if cfg!(windows) && (arch == "x86_64" || arch == "aarch64") {
            let npm = l.dir.join("npm");
            let native = l.dir.join("native");
            put(npm.join("codex.cmd"), "@exit /b 1\r\n");
            fs::create_dir(&native).unwrap();
            let x64 = ("codex-win32-x64", "x86_64-pc-windows-msvc");
            let arm = ("codex-win32-arm64", "aarch64-pc-windows-msvc");
            let (own, other) = if arch == "x86_64" {
                (x64, arm)
            } else {
                (arm, x64)
            };
            let place = |target: (&str, &str), folder: &str, content: &str| {
                let modules = npm.join("node_modules");
                if modules.exists() {
                    fs::remove_dir_all(&modules).unwrap();
                }
                let vendor = modules
                    .join("@openai")
                    .join("codex")
                    .join("node_modules")
                    .join("@openai")
                    .join(target.0)
                    .join("vendor")
                    .join(target.1);
                put(vendor.join(folder).join("codex.exe"), content);
            };
            assert_eq!(classified(&present, npm.as_os_str())["state"], "broken");
            for folder in ["bin", "codex"] {
                place(own, folder, "MZ fixture");
                assert_eq!(classified(&present, npm.as_os_str()), present, "{folder}");
            }
            place(own, "bin", "not a program");
            assert_eq!(classified(&present, npm.as_os_str())["state"], "broken");
            place(other, "bin", "MZ fixture");
            assert_eq!(classified(&present, npm.as_os_str())["state"], "broken");
            put(native.join("codex.exe"), "MZ fixture");
            let path = std::env::join_paths([&native, &npm]).unwrap();
            assert_eq!(classified(&present, &path), present);
        } else {
            let empty = l.dir.join("empty");
            fs::create_dir(&empty).unwrap();
            let broken = classified(&present, empty.as_os_str());
            assert_eq!(broken["state"], "broken");
            assert!(broken["hint"].is_string());
            let missing =
                json!({"id":"codex","state":"missing","version":null,"hint":null,"install":null});
            assert_eq!(classified(&missing, empty.as_os_str()), missing);
        }
    });

    scenario(
        "draft lookup needs exactly one matching name",
        &[361],
        || {
            let l = draft_project("index.js", "export {};\n");
            let out = cli(&l, &["doctor", "draft", "nosuchdraft"]);
            assert_eq!(out.code, 1);
            assert_eq!(out.json()["error"], "draft");
            let a = json!({"profile":{"name":"a"}});
            let b = json!({"profile":{"name":"b"}});
            let result = client(
                &l,
                json!([[[a, b], "b"], [[a, b], "c"], [[a, a], "a"], [[], "a"]]),
            );
            assert_eq!(result["found"], json!([1, null, null, null]));
        },
    );

    scenario(
        "doctor draft matches doctor profile without side effects",
        &[362],
        || {
            let l = draft_project(
                "index.js",
                "require('node:fs').writeFileSync('executed.txt','');\n",
            );
            let recommended = cli(&l, &["recommend"]).json();
            assert_eq!(recommended["status"], "draft");
            assert!(recommended.get("requirements").is_none());
            assert!(recommended.get("tools").is_none());
            let out = cli(&l, &["doctor", "draft", "javascript-root"]);
            assert_eq!(out.code, 0);
            let draft = out.json();
            assert_eq!(draft["ok"], true);
            assert_eq!(draft["source"], "draft");
            assert_eq!(draft["profile"], "javascript-root");
            assert_eq!(status(&l), "");
            assert!(!l.path("executed.txt").exists());
            l.write(
                "config/draft.json",
                recommended["drafts"][0]["profile"].to_string(),
            );
            l.commit();
            let saved_out = cli(&l, &["doctor", "profile", "config/draft.json"]);
            assert_eq!(saved_out.code, out.code);
            let saved = saved_out.json();
            for key in ["ok", "requirements", "tools", "slots"] {
                assert_eq!(draft[key], saved[key], "{key}");
            }
            let tracked = cli(&l, &["doctor", "draft", "javascript-root"]);
            assert_eq!(tracked.code, 1);
            assert_eq!(tracked.json()["error"], "draft");
        },
    );

    scenario(
        "doctor draft reports missing tools and rejects other names",
        &[363],
        || {
            let l = draft_project("Module.bsl", "// fixture\n");
            let out = cli(&l, &["doctor", "draft", "bsl-root"]);
            assert_eq!(out.code, 1);
            let missing = out.json();
            assert_eq!(missing["ok"], false);
            let analyzer = row(&missing, "bsl-analyzer");
            assert_eq!(analyzer["state"], "missing");
            assert!(analyzer["hint"].is_string());
            let catalog = l.api("tool-catalog", "catalog", json!([]))["value"].clone();
            assert_eq!(analyzer["install"], catalog["bsl-analyzer"]["install"]);
            assert_eq!(missing["slots"]["analysis"]["state"], "missing");
            let provided = cli(&l, &["doctor", "draft", "bsl-root", "--provider", "codex"]).json();
            assert_eq!(provided["provider"], "codex");
            assert!(has(&provided["requirements"], "codex"));
            for name in ["bsl", "BSL-ROOT", "nosuchdraft"] {
                let result = cli(&l, &["doctor", "draft", name]);
                assert_eq!(result.code, 1, "{name}");
                let value = result.json();
                assert_eq!(value["error"], "draft", "{name}");
                assert!(value.get("requirements").is_none(), "{name}");
            }
            let refused: [&[&str]; 3] = [
                &["doctor", "draft"],
                &["doctor", "draft", "--provider"],
                &["doctor", "draft", "bsl-root", "extra"],
            ];
            for args in refused {
                assert_eq!(cli(&l, args).code, 2, "{args:?}");
            }
            assert_eq!(status(&l), "");
        },
    );

    scenario(
        "CLI rejects unknown groups tools and commands",
        &[364],
        || {
            let l = Lab::new();
            cli(&l, &["doctor", "nosuchgroup"]).fail();
            cli(&l, &["install", ABSENT, "--yes"]).fail();
            entry(&l, &["shell", "node"], &l.minimal_path()).fail();
            assert_eq!(client(&l, json!([]))["main"], "function");
        },
    );
}
