//! Inspect the unpacked payload and drive its actual entry points.
use crate::lab::*;
use std::path::{Path, PathBuf};

fn package() -> PathBuf {
    let p = PathBuf::from(std::env::var_os("ZODCHI_E2E_PACKAGE").expect("set ZODCHI_E2E_PACKAGE"));
    assert!(p.is_absolute() && p.is_dir());
    p
}

pub fn deck(l: &Lab, root: &Path, cmd: &mut std::process::Command) {
    let out = l.dir.join("preview deck");
    cmd.args(["marketing", "build"])
        .arg(root.join("docs/presentation.json"))
        .arg(&out);
    l.launch(cmd, &[]).ok();
    for file in ["index.html", "notes.md", "youtube.json"] {
        assert!(!read(out.join(file)).is_empty(), "{file}");
    }
    assert!(json_file(out.join("youtube.json")).is_object());
}
pub fn guide(l: &Lab, cmd: &mut std::process::Command) {
    let profile = "config/project-tools.json";
    cmd.current_dir(source())
        .args(["project", "guide", profile]);
    let j = l.launch(cmd, &[]).ok_json();
    assert_eq!(j["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(j["readOnly"], true);
    assert_eq!(j["onboard"]["status"], "selected", "{j}");
    assert_eq!(j["onboard"]["profilePath"], profile);
}
pub fn run() {
    let root = package();
    let l = Lab::new();
    let engine = |args: &[&str]| {
        let mut c = if cfg!(windows) {
            l.product(root.join("bin").join(exe("zodchi")))
        } else {
            l.cli_cmd(&[])
        };
        l.launch(c.args(args), &[])
    };
    scenario(
        "Both packaged binaries and local references are present",
        &[603],
        || {
            let v = crate::distribution::version();
            assert_eq!(engine(&["--version"]).ok().text(), format!("zodchi {v}"));
            engine(&["capabilities", "workflows"]).ok();
            let mut cmd = l.product(root.join("bin").join(exe("zodchi-gateway")));
            assert_eq!(
                l.launch(cmd.arg("--version"), &[]).ok().text(),
                format!("zodchi-gateway {v}")
            );
            for file in [
                "README.md",
                "CONTRIBUTING.md",
                "docs/install.md",
                "docs/report.md",
                "docs/verify.md",
                "scripts/project-report.mjs",
                "scripts/project-guide.mjs",
                "scripts/project-defaults.json",
                "plugins/zodchi/skills/zodchi-brief/SKILL.md",
            ] {
                assert!(root.join(file).is_file(), "missing {file}");
            }
        },
    );
    scenario(
        "Guide, plugin and standalone onboarding select the repository profile",
        &[604],
        || {
            let mut cmd = if cfg!(windows) {
                let mut c = l.product("node");
                c.arg(root.join("scripts/cycle.mjs"));
                c
            } else {
                l.cli_cmd(&[])
            };
            guide(&l, &mut cmd);
            onboard(&l, &root);
        },
    );
    scenario(
        "Packaged samples exercise both LOD outcomes or presentation export",
        &[605],
        || {
            if cfg!(windows) {
                for (name, code, tower) in [("lod-ok", 0, "ok"), ("lod-error", 1, "fail")] {
                    let p = root.join(format!("examples/{name}.txt"));
                    let result = engine(&["asset-lod", p.to_str().unwrap()]);
                    assert_eq!(result.code, code);
                    assert_eq!(result.text(), format!("castle ok\ntower {tower}"));
                }
            } else {
                deck(&l, &root, &mut l.cli_cmd(&[]));
            }
        },
    );
}
fn onboard(l: &Lab, root: &Path) {
    let mut sources = vec![root.join("plugins/zodchi/skills/zodchi-brief/scripts/onboard")];
    if cfg!(windows) {
        let trial =
            PathBuf::from(std::env::var_os("ZODCHI_E2E_TRIAL").expect("missing standalone trial"));
        assert!(trial.is_absolute());
        sources.push(trial.join("scripts"));
    }
    for path in sources {
        let mut cmd = l.product("node");
        cmd.current_dir(source())
            .arg(path.join("tool-onboard.mjs"))
            .arg("config/project-tools.json");
        let data = l.launch(&mut cmd, &[]).ok_json();
        assert_eq!(data["status"], "selected", "{data}");
        assert!(!data["task"]["title"].as_str().unwrap().is_empty());
        assert!(!data["kit"]["tools"].is_null());
    }
}
