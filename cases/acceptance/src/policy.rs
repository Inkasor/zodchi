//! Verify the quality gate as a CLI on a small independent repository.
use crate::lab::*;
use serde_json::json;
use std::fs;

fn new_project() -> Lab {
    let l = Lab::new();
    l.init();
    for (f, s) in [
        ("engine/Cargo.toml", "[package]\nname=\"sample\"\n"),
        ("engine/Cargo.lock", "[[package]]\nname=\"sample\"\n"),
        ("cases/base/demo.case", "args: --help\n"),
        ("cases/acceptance/src/main.rs", "fn main() {}\n"),
        ("engine/scenario/main.rs", "fn main() {}\n"),
        ("gateway/tests/interface.rs", "fn scenario() {}\n"),
    ] {
        l.write(f, s);
    }
    let cases = l.script("gate.mjs", &["--freeze"]).ok_json();
    let checks = l.script("gate.mjs", &["--freeze-acceptance"]).ok_json();
    assert_eq!(cases.as_object().unwrap().len(), 1);
    assert_eq!(checks.as_object().unwrap().len(), 3);
    l.write("config/frames.json", json!({"frozen":cases}).to_string());
    l.write("config/acceptance.json", checks.to_string());
    l.commit();
    assert_eq!(
        l.script("gate.mjs", &["--policy"]).ok_json(),
        json!({"cases":1,"sources":3})
    );
    l
}
fn refuses(l: &Lab, why: &str) {
    let out = l.script("gate.mjs", &["--policy"]);
    assert_eq!(out.code, 2, "{why} was accepted: {}", out.stdout);
    assert!(
        out.stderr.contains(why),
        "expected {why}, got {}",
        out.stderr
    );
}
pub fn run() {
    scenario(
        "LF and CRLF are equivalent but changed expectations require review",
        &[608],
        || {
            let l = new_project();
            l.write("cases/base/demo.case", "args: --help\r\n");
            l.write("cases/acceptance/src/main.rs", "fn main() {}\r\n");
            l.script("gate.mjs", &["--policy"]).ok();
            l.write("cases/acceptance/src/main.rs", "fn main() { return; }\n");
            refuses(&l, "acceptance_changed cases/acceptance/src/main.rs");
            l.write("cases/acceptance/src/main.rs", "fn main() {}\n");
            l.write("cases/base/demo.case", "args: --version\n");
            refuses(&l, "frozen_case_changed");
        },
    );
    scenario(
        "Additions and deletions cannot evade the frozen inventory",
        &[609],
        || {
            let l = new_project();
            l.write("gateway/tests/second.rs", "fn extra() {}\n");
            refuses(&l, "acceptance_changed gateway/tests/second.rs");
            fs::remove_file(l.path("gateway/tests/second.rs")).unwrap();
            l.write("cases/base/added.case", "args: version\n");
            refuses(&l, "case_not_frozen");
            fs::remove_file(l.path("cases/base/added.case")).unwrap();
            fs::remove_file(l.path("cases/base/demo.case")).unwrap();
            refuses(&l, "frozen_case_missing");
            l.write("cases/base/demo.case", "args: --help\n");
            l.git(&["rm", "--quiet", "--", "engine/scenario/main.rs"]);
            refuses(&l, "missing_scenarios");
        },
    );
    scenario(
        "No Rust unit suites in the product and no hidden build steps",
        &[610],
        || {
            let l = new_project();
            for code in [
                concat!("#[", "test]\nfn f(){}"),
                concat!("#[", "cfg(test)] mod x {}"),
                concat!("#[", "tokio::test]\nasync fn f(){}"),
            ] {
                l.write("engine/src/lib.rs", code);
                refuses(&l, "rust_tests");
            }
            l.write("engine/src/lib.rs", "");
            for (p, v, why) in [
                ("engine/build.rs", "fn main() {}", "build_rs"),
                (
                    "engine/Cargo.toml",
                    "[package]\nbuild = \"other.rs\"",
                    "build_key",
                ),
                (
                    "engine/Cargo.toml",
                    "[dependencies]\nextra = \"1\"",
                    "dependencies",
                ),
                (
                    "engine/Cargo.lock",
                    "[[package]]\n[[package]]\n",
                    "lock_packages",
                ),
            ] {
                let before = fs::read(l.path(p)).ok();
                l.write(p, v);
                refuses(&l, why);
                if let Some(bytes) = before {
                    l.write(p, bytes)
                } else {
                    fs::remove_file(l.path(p)).unwrap()
                }
            }
        },
    );
    scenario(
        "CI, local commands and untracked scripts cannot reintroduce a second test framework",
        &[611],
        || {
            let l = new_project();
            for (p, v) in [
                ("scripts/test-gateway.mjs", ""),
                ("scripts/probe.spec.js", ""),
                ("scripts/Probe.Tests.ps1", ""),
                ("tools/tests/suite.sh", ""),
                ("tools/__tests__/suite.ts", ""),
                ("scripts/test_agent.py", ""),
                ("scripts/logic.cjs", "require('node:test')"),
                ("scripts/other.mjs", "import {test} from 'vitest'"),
            ] {
                l.write(p, v);
                refuses(&l, "script_tests");
                fs::remove_file(l.path(p)).unwrap()
            }
            for (p, v) in [
                (".github/workflows/run.yml", "run: node --test example.js"),
                (
                    "scripts/verify.ps1",
                    "Invoke-Checked node @('--test','scripts/run.mjs')",
                ),
                ("config/jobs.json", r#"["node","--test","checks.mjs"]"#),
            ] {
                l.write(p, v);
                refuses(&l, "script_test_command");
                fs::remove_file(l.path(p)).unwrap();
            }
            l.write(
                "scripts/tool-slots.mjs",
                "const selected = args.includes('--test');",
            );
            l.script("gate.mjs", &["--policy"]).ok();
        },
    );
}
