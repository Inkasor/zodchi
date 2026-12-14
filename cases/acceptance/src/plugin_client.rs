//! Offline native plugin manager. Both client protocols use disposable homes.
use super::{json_file, put};
use serde_json::{json, Value};
use std::{fs, path::Path};

pub fn mirror(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        let kind = entry.file_type().unwrap();
        if kind.is_file() {
            fs::copy(entry.path(), dest).unwrap();
        } else if kind.is_dir() {
            mirror(&entry.path(), &dest);
        } else {
            panic!("unexpected entry in plugin");
        }
    }
}

pub fn run(args: &[String]) -> ! {
    let home = std::env::var_os("CODEX_HOME").unwrap();
    let home = Path::new(&home);
    let file = home.join("client-state.json");
    let mut state = json_file(&file);
    let codex = state["name"] == "codex";
    let source = state["source"].clone();
    let plugin = state["plugin"].clone();
    let cache = home.join("plugins/cache/zodchi-local/zodchi");
    let mut code = 0;
    let mut calls = state["calls"].take();
    let calls_mut = calls.as_array_mut().unwrap();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["plugin", "marketplace", "list", "--json"] => {
            let entries = if source.is_null() {
                json!([])
            } else {
                json!([{"name":"zodchi-local","root":source,"path":source,"source":"directory"}])
            };
            println!(
                "{}",
                if codex {
                    json!({"marketplaces":entries})
                } else {
                    entries
                }
            );
        }
        ["plugin", "list", ..] => {
            let mut entries = vec![];
            if !plugin.is_null() {
                let version = plugin["version"].as_str().unwrap();
                entries.push(json!({"version":version,"enabled":plugin["enabled"],"pluginId":"zodchi@zodchi-local","id":"zodchi@zodchi-local","scope":"user","installPath":cache.join(version)}));
            }
            println!(
                "{}",
                if codex {
                    json!({"installed":entries})
                } else {
                    json!(entries)
                }
            );
        }
        ["plugin", "marketplace", "remove", "zodchi-local", "--json"] if codex => {
            calls_mut.push(json!("removeSource"));
            state["source"] = Value::Null;
        }
        ["plugin", "marketplace", "add", p] => {
            calls_mut.push(json!("addSource"));
            state["source"] = json!(p);
        }
        ["plugin", action, "zodchi@zodchi-local", ..] => {
            let method = match (*action, codex, plugin.is_null()) {
                ("add", true, true) | ("install", false, true) => "install",
                ("add", true, false) | ("update", false, false) => "update",
                _ => std::process::exit(3),
            };
            calls_mut.push(json!(method));
            if state["fail"] == method {
                code = 1;
            } else {
                let dir = Path::new(source.as_str().unwrap()).join("plugins/zodchi");
                let metadata = if codex {
                    ".codex-plugin/plugin.json"
                } else {
                    ".claude-plugin/plugin.json"
                };
                let version = json_file(dir.join(metadata))["version"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                state["plugin"] = json!({"version":version,"enabled":true});
                if state["fail"] != "cache" {
                    mirror(&dir, &cache.join(version));
                }
            }
        }
        _ => std::process::exit(4),
    }
    state["calls"] = calls;
    put(file, state.to_string());
    std::process::exit(code)
}
