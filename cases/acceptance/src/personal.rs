//! Personal preset contracts, observed through `project preset`.
use crate::lab::*;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

const FILE: &str = "project-preset.json";
const OUTSIDE: &str = "outside the repository";
const PERSONAL: &str = "personal preset";

fn triplet(provider: &str, model: &str, effort: &str) -> Value {
    json!({"provider":provider,"model":model,"effort":effort})
}
fn role(model: &str) -> Value {
    triplet("codex", model, "medium")
}
fn selection() -> Value {
    json!({"plan":role("test-model-plan"),"write":role("test-model-write"),"review":role("test-model-review")})
}
fn uniform(role: Value) -> Value {
    json!({"plan":role,"write":role,"review":role})
}
fn defaults() -> Value {
    let all = json_file(source().join("scripts").join("project-defaults.json"));
    json!({"plan":all["plan"],"write":all["write"],"review":all["review"]})
}
fn with_review(review: Value) -> String {
    let mut data = selection();
    data["review"] = review;
    data.to_string()
}

fn project() -> Lab {
    let l = Lab::new();
    l.init();
    l
}
fn preset(dir: &Path, content: &str) {
    put(dir.join(FILE), content);
}
fn personal(l: &Lab, name: &str, content: &str) -> PathBuf {
    let dir = l.dir.join(name);
    preset(&dir, content);
    dir
}
fn os(value: &str) -> Option<&OsStr> {
    Some(OsStr::new(value))
}
fn at(path: &Path) -> Option<&OsStr> {
    Some(path.as_os_str())
}
fn ask(l: &Lab, cwd: &Path, vars: &[(&str, Option<&OsStr>)]) -> Out {
    let mut c = l.cli_cmd(&["project", "preset"]);
    c.current_dir(cwd).env("PATH", l.minimal_path());
    for &(key, value) in vars {
        match value {
            Some(value) => c.env(key, value),
            None => c.env_remove(key),
        };
    }
    l.launch(&mut c, &[])
}
fn with_home(l: &Lab, dir: &Path) -> Out {
    ask(l, &l.repo, &[("ZODCHI_HOME", at(dir))])
}
fn selected(out: Out, kind: &str, roles: &Value) {
    let info = out.ok_json();
    assert_eq!(info["source"], kind);
    assert_eq!(&info["roles"], roles);
}
fn refused(out: Out, pattern: &str, hidden: &[&Path]) {
    out.fail();
    assert!(out.stderr.contains(pattern), "missing refusal: {pattern}");
    for path in hidden {
        assert!(
            !out.stderr.contains(path.to_string_lossy().as_ref()),
            "path disclosed"
        );
    }
}
// A "malformed" error would show that the file inside the project was read.
fn unread(out: Out, repo: &Path) {
    assert!(!out.stderr.contains("malformed"), "preset was read");
    refused(out, OUTSIDE, &[repo]);
}

#[cfg(windows)]
fn new_item(l: &Lab, kind: &str, link: &Path, target: &Path) -> Out {
    let mut c = l.command("pwsh.exe");
    c.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "$ErrorActionPreference='Stop'; New-Item -ItemType $env:LINK_KIND -Path $env:LINK_PATH -Target $env:LINK_TARGET | Out-Null",
    ])
    .env("LINK_KIND", kind)
    .env("LINK_PATH", link)
    .env("LINK_TARGET", target);
    execute(&mut c, &[])
}
fn link_dir(l: &Lab, link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        new_item(l, "Junction", link, target).ok();
    }
    #[cfg(unix)]
    {
        let _ = l;
        std::os::unix::fs::symlink(target, link).unwrap();
    }
}
fn link_file(l: &Lab, link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_file(target, link).is_err()
            && new_item(l, "SymbolicLink", link, target).code != 0
        {
            eprintln!("file symlinks are not permitted: using a junction in place of the preset");
            new_item(l, "Junction", link, target.parent().unwrap()).ok();
        }
    }
    #[cfg(unix)]
    {
        let _ = l;
        std::os::unix::fs::symlink(target, link).unwrap();
    }
}

pub fn run() {
    scenario("personal: defaults without a home hint", &[182], || {
        let l = project();
        selected(
            ask(&l, &l.repo, &[("ZODCHI_HOME", None)]),
            "base",
            &defaults(),
        );
    });
    scenario(
        "personal: home without a preset keeps defaults",
        &[183],
        || {
            let l = project();
            let empty = l.dir.join("empty");
            fs::create_dir(&empty).unwrap();
            selected(with_home(&l, &empty), "base", &defaults());
            selected(
                ask(&l, &l.repo, &[("ZODCHI_HOME", None)]),
                "base",
                &defaults(),
            );
        },
    );
    scenario(
        "personal: preset takes precedence over defaults",
        &[184],
        || {
            let l = project();
            let dir = personal(&l, "personal", &selection().to_string());
            selected(with_home(&l, &dir), "personal", &selection());
        },
    );
    scenario(
        "personal: user home locates the zodchi directory",
        &[185],
        || {
            let l = project();
            preset(&l.home.join(".zodchi"), &selection().to_string());
            let empty = l.dir.join("empty");
            fs::create_dir(&empty).unwrap();
            // The CLI follows the home variable of the platform; both stay inside the Lab.
            let (used, other) = if cfg!(windows) {
                ("USERPROFILE", "HOME")
            } else {
                ("HOME", "USERPROFILE")
            };
            let run = |first: &Path, second: &Path| {
                ask(
                    &l,
                    &l.repo,
                    &[
                        ("ZODCHI_HOME", None),
                        (used, at(first)),
                        (other, at(second)),
                    ],
                )
            };
            selected(run(&l.home, &l.home), "personal", &selection());
            selected(run(&l.home, &empty), "personal", &selection());
            selected(run(&empty, &l.home), "base", &defaults());
        },
    );
    scenario(
        "personal: explicit triplet overrides preset",
        &[186],
        || {
            let l = project();
            let dir = personal(&l, "personal", &selection().to_string());
            let out = ask(
                &l,
                &l.repo,
                &[
                    ("ZODCHI_HOME", at(&dir)),
                    ("Z3_PROVIDER", os("claude")),
                    ("Z3_MODEL", os("test-model-explicit")),
                    ("Z3_EFFORT", os("high")),
                ],
            );
            selected(
                out,
                "explicit",
                &uniform(triplet("claude", "test-model-explicit", "high")),
            );
        },
    );
    scenario(
        "personal: conflicting selections are refused",
        &[187],
        || {
            let l = project();
            let dir = personal(&l, "personal", &selection().to_string());
            let partial = ask(
                &l,
                &l.repo,
                &[("ZODCHI_HOME", at(&dir)), ("ZODCHI_WORKFLOW", os("x"))],
            );
            refused(partial, "must be set together", &[]);
            let mixed = ask(
                &l,
                &l.repo,
                &[
                    ("ZODCHI_HOME", at(&dir)),
                    ("ZODCHI_WORKFLOW", os("x")),
                    ("ZODCHI_PRESET", os("y")),
                    ("Z3_MODEL", os("test-model")),
                ],
            );
            refused(mixed, "cannot be combined", &[]);
        },
    );
    scenario(
        "personal: preset inside the tool repository is refused",
        &[188],
        || {
            let l = project();
            let root = std::env::var_os("ZODCHI_E2E_PREFIX")
                .map(PathBuf::from)
                .unwrap_or_else(source);
            for dir in [root.join("scripts"), root] {
                refused(with_home(&l, &dir), OUTSIDE, &[]);
            }
        },
    );
    scenario("personal: zodchi home must be absolute", &[189], || {
        let l = project();
        for value in ["", "relative"] {
            refused(
                ask(&l, &l.repo, &[("ZODCHI_HOME", os(value))]),
                "absolute",
                &[],
            );
        }
    });
    scenario("personal: invalid preset never falls back", &[190], || {
        let l = project();
        let mut missing = selection();
        missing.as_object_mut().unwrap().remove("review");
        let mut extra = selection();
        extra["extra"] = role("test-model-extra");
        let mut field = role("test-model");
        field["extra"] = json!("x");
        let mut provider = role("test-model");
        provider["provider"] = json!("other");
        let mut effort = role("test-model");
        effort["effort"] = json!("huge");
        let mut cases = vec![
            "{".to_string(),
            "null".to_string(),
            "[]".to_string(),
            missing.to_string(),
            extra.to_string(),
        ];
        cases.extend([field, provider, effort].map(with_review));
        let long = "a".repeat(65);
        let models = [
            "test model",
            "--test-model",
            "test\u{7}model",
            "test:model",
            "test/model",
            &long,
            "opus",
            "Sonnet",
            "claude-test-model",
        ];
        cases.extend(models.iter().map(|model| with_review(role(model))));
        for (index, content) in cases.iter().enumerate() {
            let dir = personal(&l, &format!("invalid-{index}"), content);
            refused(with_home(&l, &dir), PERSONAL, &[&dir]);
        }
    });
    scenario(
        "personal: explicit codex rejects a Claude model",
        &[191],
        || {
            let l = project();
            let run = |provider: &str, model: &str, effort: &str| {
                ask(
                    &l,
                    &l.repo,
                    &[
                        ("Z3_PROVIDER", os(provider)),
                        ("Z3_MODEL", os(model)),
                        ("Z3_EFFORT", os(effort)),
                    ],
                )
            };
            refused(run("codex", "haiku", "medium"), "not supported", &[]);
            selected(
                run("claude", "opus", "high"),
                "explicit",
                &uniform(triplet("claude", "opus", "high")),
            );
        },
    );
    scenario(
        "personal: installed CLI refuses a preset in the target project",
        &[192],
        || {
            let l = project();
            let local = l.path(".zodchi");
            preset(&local, "{");
            let nested = l.path("nested");
            fs::create_dir(&nested).unwrap();
            for cwd in [&l.repo, &nested] {
                unread(ask(&l, cwd, &[("ZODCHI_HOME", at(&local))]), &l.repo);
            }
            let outside = personal(&l, "personal", &selection().to_string());
            let out = ask(&l, &nested, &[("ZODCHI_HOME", at(&outside))]);
            selected(out, "personal", &selection());
        },
    );
    scenario(
        "personal: installed CLI refuses a link into the target project",
        &[193],
        || {
            let l = project();
            let nested = l.path("nested");
            preset(&nested, "{");
            let link = l.dir.join("link");
            link_dir(&l, &link, &nested);
            unread(with_home(&l, &link), &l.repo);
        },
    );
    scenario(
        "personal: home cwd without git keeps the preset",
        &[194],
        || {
            let l = project();
            preset(&l.home.join(".zodchi"), &selection().to_string());
            assert!(!l.home.join(".git").exists());
            let out = ask(
                &l,
                &l.home,
                &[
                    ("ZODCHI_HOME", None),
                    ("HOME", at(&l.home)),
                    ("USERPROFILE", at(&l.home)),
                ],
            );
            selected(out, "personal", &selection());
        },
    );
    scenario(
        "personal: directory in place of the preset is refused",
        &[195],
        || {
            let l = project();
            let dir = l.dir.join("personal");
            fs::create_dir_all(dir.join(FILE)).unwrap();
            refused(with_home(&l, &dir), PERSONAL, &[&dir]);
        },
    );
    scenario("personal: symlinked preset is refused", &[196], || {
        let l = project();
        let target = personal(&l, "target", &selection().to_string());
        selected(with_home(&l, &target), "personal", &selection());
        let dir = l.dir.join("linked");
        fs::create_dir(&dir).unwrap();
        link_file(&l, &dir.join(FILE), &target.join(FILE));
        refused(with_home(&l, &dir), PERSONAL, &[&dir]);
    });
}
