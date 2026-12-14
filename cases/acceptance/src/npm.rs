//! Exercise an installation that has a bin directory and a separate library.
use crate::{dependencies::fixture, history::link_dir, lab::*};
use std::fs;
use std::path::Path;

fn run_node(l: &Lab, node: &Path) -> Out {
    let mut c = l.product(node);
    c.arg(source().join("scripts/cycle.mjs"))
        .args(["project", "check", PROFILE])
        .env("Z3_TRUSTED_ROOT", &l.repo)
        .env("PATH", l.minimal_path())
        .env("Z3_NPM_CACHE", l.dir.join("npm-cache"))
        .env("Z3_PROJECT_DEPS", "npm");
    l.launch(&mut c, &[])
}

pub fn run() {
    let l = fixture();
    let prefix = l.dir.join("Node prefix");
    let bin = prefix.join("bin");
    let source = std::env::split_paths(&l.minimal_path())
        .next()
        .unwrap()
        .join(exe("node"));
    fs::create_dir_all(&bin).unwrap();
    let node = bin.join(exe("node"));
    fs::copy(source, &node).unwrap();
    let marker = l.dir.join("cli-args.json");
    let modules = prefix.join("lib/node_modules");
    let proxy = modules.join("npm/bin/npm-cli.js");
    let entry = format!(
        "require('node:fs').writeFileSync({}, JSON.stringify(process.argv.slice(2)));",
        serde_json::json!(marker)
    );
    let before = l.head();
    scenario(
        "Node with separate bin and lib restores a locked project offline",
        &[612],
        || {
            put(&proxy, &entry);
            let receipt = run_node(&l, &node).ok_json();
            assert_eq!(receipt["dependencies"]["manager"], "npm");
            assert_eq!(receipt["dependencies"]["code"], 0);
            assert_eq!(receipt["cleanup"], true);
            let flags = json_file(&marker);
            assert_eq!(flags[0], "ci");
            for flag in ["--ignore-scripts", "--offline", "--no-audit", "--no-fund"] {
                assert!(flags.as_array().unwrap().iter().any(|s| s == flag));
            }
            assert!(l.dir.join("check-ran").exists());
            assert_eq!(l.head(), before);
            l.clean();
        },
    );
    scenario(
        "A package-manager path redirected outside the Node installation is rejected",
        &[613],
        || {
            fs::remove_file(&marker).unwrap();
            fs::remove_file(l.dir.join("check-ran")).unwrap();
            let other = l.dir.join("unrelated");
            fs::rename(modules.join("npm"), &other).unwrap();
            link_dir(&l, &other, &modules.join("npm"));
            let output = run_node(&l, &node);
            output.fail();
            assert!(!marker.exists());
            assert!(!l.dir.join("check-ran").exists());
            assert_eq!(l.head(), before);
            l.clean();
        },
    );
}
