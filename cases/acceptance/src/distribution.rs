use crate::lab::*;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

pub fn version() -> String {
    let v = json_file(source().join("plugins/zodchi/plugin.json"))["version"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(v.split('.').count(), 3);
    assert!(v
        .split('.')
        .all(|n| !n.is_empty() && n.bytes().all(|x| x.is_ascii_digit())));
    assert_eq!(v, env!("CARGO_PKG_VERSION"));
    v
}

fn metadata(root: &Path, version: &str, windows: bool) {
    let plugin = root.join("plugins/zodchi");
    let declaration = json_file(plugin.join("plugin.json"));
    let license = declaration.get("license");
    if let Some(value) = license {
        assert_eq!(value, "MIT");
    }
    for name in [
        "plugin.json",
        ".codex-plugin/plugin.json",
        ".claude-plugin/plugin.json",
    ] {
        let info = json_file(plugin.join(name));
        assert_eq!(info["name"], "zodchi");
        assert_eq!(info["version"], version);
        assert_eq!(info.get("license"), license);
    }
    for name in [
        ".agents/plugins/marketplace.json",
        ".claude-plugin/marketplace.json",
    ] {
        let info = json_file(root.join(name));
        assert_eq!(info["name"], "zodchi-local");
        let entries = info["plugins"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry["name"], "zodchi");
        let src = entry["source"]["path"]
            .as_str()
            .or_else(|| entry["source"].as_str())
            .unwrap();
        assert_eq!(src.strip_prefix("./").unwrap_or(src), "plugins/zodchi");
        if entry.get("version").is_some() {
            assert_eq!(entry["version"], version);
        }
        if entry.get("license").is_some() {
            assert_eq!(entry.get("license"), license);
        }
    }
    let data = fs::read(root.join("LICENSE")).unwrap();
    assert!(std::str::from_utf8(&data)
        .unwrap()
        .starts_with("MIT License"));
    assert_eq!(data, fs::read(plugin.join("LICENSE")).unwrap());
    assert_eq!(data, fs::read(source().join("LICENSE")).unwrap());
    if windows {
        let line = format!("$version='{version}'");
        assert!(read(root.join("scripts/install.ps1"))
            .lines()
            .any(|s| s.trim_end() == line));
    }
}

fn product(l: &Lab, args: &[&str]) -> Out {
    if let Some(root) = std::env::var_os("ZODCHI_E2E_PACKAGE") {
        let mut c = l.product(PathBuf::from(root).join("bin").join(exe("zodchi")));
        return l.launch(c.args(args), &[]);
    }
    l.native(args)
}

fn compare(l: &Lab, data: &[(String, u64, u64)]) -> String {
    let mut oracle = Vec::new();
    let mut input = String::new();
    for (name, before, after) in data {
        input.push_str(&format!("{name} {before} {after}\n"));
        let result = if after < before { "ok" } else { "fail" };
        oracle.push(format!("{name} {result}"));
    }
    oracle.sort();
    let expected = oracle.join("\n");
    l.write("pairs", input);
    let out = product(l, &["asset-lod", "pairs"]);
    assert_eq!(out.code, i32::from(expected.contains(" fail")));
    assert_eq!(out.text(), expected);
    out.stdout
}

pub fn run() {
    scenario(
        "Package version, CLI and plugin metadata agree",
        &[560],
        || {
            let v = version();
            metadata(&source(), &v, true);
            if let Some(root) = std::env::var_os("ZODCHI_E2E_PACKAGE") {
                let path = PathBuf::from(root);
                metadata(&path, &v, cfg!(windows));
                if cfg!(windows) {
                    assert_eq!(json_file(path.join("release.json"))["version"], v);
                }
            }
            let l = Lab::new();
            assert_eq!(product(&l, &["version"]).ok().text(), format!("zodchi {v}"));
            for arg in ["json", "index"] {
                assert_eq!(product(&l, &["capabilities", arg]).ok_json()["version"], v);
            }
            assert_eq!(
                product(&l, &["capabilities", "verify"]).ok_json()["local"],
                json!(["node", "scripts/gate.mjs", "verify"])
            );
        },
    );
    scenario(
        "LOD integers, ordering, failure and duplicate ids",
        &[561],
        || {
            let l = Lab::new();
            let mut rows = Vec::new();
            for n in [1u64, 2, 19, 4294967296, 9007199254740993, u64::MAX] {
                for m in [Some(1), Some(n - 1), Some(n), n.checked_add(1)]
                    .into_iter()
                    .flatten()
                    .filter(|x| *x > 0)
                {
                    rows.push((format!("mesh{}", rows.len()), n, m));
                }
            }
            let forward = compare(&l, &rows);
            rows.reverse();
            assert_eq!(compare(&l, &rows), forward);
            rows.retain(|(_, a, b)| a > b);
            compare(&l, &rows);
            l.write("pairs", "tower 4 3\ntower 8 6\n");
            let rejected = product(&l, &["asset-lod", "pairs"]);
            assert_eq!(rejected.code, 2);
            assert!(rejected.text().is_empty());
        },
    );
    scenario("Base effort table from a fresh profile", &[562], || {
        let l = Lab::new();
        let out = if let Some(path) = std::env::var_os("ZODCHI_E2E_PACKAGE") {
            let root = PathBuf::from(path);
            let mut c = if cfg!(windows) {
                let mut c = l.product("node");
                c.arg(root.join("scripts/cycle.mjs"));
                c
            } else {
                l.product(root.parent().unwrap().parent().unwrap().join("bin/zodchi"))
            };
            l.launch(c.args(["project", "preset"]), &[])
        } else {
            l.cli(&["project", "preset"])
        };
        let base = json!({"source":"base","roles":{
            "plan":{"provider":"codex","model":"gpt-6.3-astra","effort":"high"},
            "write":{"provider":"codex","model":"gpt-6.1-terra","effort":"medium"},
            "review":{"provider":"codex","model":"gpt-6.3-astra","effort":"high"}
        }});
        assert_eq!(out.ok_json(), base);
    });
}
