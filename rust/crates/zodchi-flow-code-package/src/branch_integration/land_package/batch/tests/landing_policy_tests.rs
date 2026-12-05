use super::Replay;
use crate::branch_integration::land_package::{object, stage};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

const POLICY: &[&str] = &[".zodchi", "verify.json"];
const TARGET_NOTE: &[&str] = &["target-note.txt"];
const LEFT: &[&str] = &["rust", "crates", "fixture", "src", "left.rs"];
const RIGHT: &[&str] = &["rust", "crates", "fixture", "src", "right.rs"];
const TEST_A: &[&str] = &["rust", "crates", "fixture", "tests", "frozen_a.rs"];
const TEST_B: &[&str] = &["rust", "crates", "fixture", "tests", "frozen_b.rs"];

fn command(test: &str, check_profile: bool) -> String {
    let manifest = "rust/Cargo.toml";
    let profile = if check_profile {
        " --profile check"
    } else {
        ""
    };
    format!("cargo test --manifest-path {manifest}{profile} -p fixture --test {test}")
}

fn commit(replay: &Replay, parent: &str, files: &[(&[&str], &str)]) -> String {
    let git = &replay.git;
    git.run(&["checkout", "--quiet", "--detach", parent])
        .unwrap();
    for (parts, contents) in files {
        let mut path = git.root.clone();
        for part in *parts {
            path.push(part);
        }
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents.as_bytes()).unwrap();
        git.run(&["add", "--", &git_path(parts)]).unwrap();
    }
    git.run(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "commit",
        "--quiet",
        "--no-verify",
        "--no-gpg-sign",
        "-m",
        "fixture",
    ])
    .unwrap();
    object(git, "HEAD").unwrap()
}

struct Fixture {
    replay: Replay,
    parent: String,
    global: Value,
    scratch: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let replay = Replay::new();
        replay
            .git
            .run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        let prefix = "rust/crates/fixture/";
        let global = json!({
            "levels": {
                "version": 1,
                "package": ["git --version"],
                "integration": {
                    "areas": [{
                        "paths": [prefix],
                        "cargo": ["fixture"],
                        "e2e": [],
                        "commands": ["git --version"]
                    }],
                    "fallback": {"cargo": [], "e2e": ["smoke"], "commands": ["git --version"]}
                },
                "release": {"run": "ci"}
            }
        });
        let parent = commit(
            &replay,
            &replay.expect,
            &[
                (POLICY, &global.to_string()),
                (
                    &["rust", "Cargo.toml"],
                    "[workspace]\nmembers = [\"crates/fixture\"]\nresolver = \"2\"\n",
                ),
                (
                    &["rust", "crates", "fixture", "Cargo.toml"],
                    "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                ),
                (
                    &["rust", "crates", "fixture", "src", "lib.rs"],
                    "pub mod left;\npub mod right;\n",
                ),
                (LEFT, "pub const VALUE: u8 = 0;\n"),
                (RIGHT, "pub const VALUE: u8 = 0;\n"),
            ],
        );
        let scratch = replay.batch_home.join("policy-fixture");
        fs::create_dir_all(&scratch).unwrap();
        Self {
            replay,
            parent,
            global,
            scratch,
        }
    }

    fn candidate(
        &self,
        test_path: &[&str],
        registration: &str,
        source_path: &[&str],
    ) -> (String, String) {
        let mut narrowed = self.global.clone();
        narrowed["levels"]["package"] = json!([registration]);
        narrowed["levels"]["integration"]["areas"] = json!([]);
        narrowed["levels"]["release"] = json!({"run": "local", "commands": ["git version"]});
        let red = commit(
            &self.replay,
            &self.parent,
            &[
                (POLICY, &narrowed.to_string()),
                (test_path, "#[test]\nfn frozen() {}\n"),
            ],
        );
        let reviewed = commit(
            &self.replay,
            &red,
            &[(source_path, "pub const VALUE: u8 = 1;\n")],
        );
        (red, reviewed)
    }

    fn blob(&self, tree: &str, path: &[&str]) -> String {
        object(&self.replay.git, &format!("{tree}:{}", git_path(path))).unwrap()
    }

    fn policy(&self, tree: &str) -> Value {
        let blob = self.blob(tree, POLICY);
        let bytes = self.replay.git.run(&["cat-file", "blob", &blob]).unwrap();
        serde_json::from_str(&bytes).unwrap()
    }

    fn stage(&self, red: &str, reviewed: &str, target: &str) -> Option<(String, String)> {
        let git = &self.replay.git;
        let tree = object(git, &format!("{reviewed}^{{tree}}")).unwrap();
        stage(git, red, reviewed, &tree, target, &self.scratch).unwrap()
    }

    fn refs(&self) -> String {
        self.replay.git.run(&["for-each-ref"]).unwrap()
    }
}

#[test]
fn carries_two_red_registrations_without_carrying_either_scratch_policy() {
    let fixture = Fixture::new();
    let first_command = command("frozen_a", false);
    let second_command = command("frozen_b", true);
    let (first_red, first) = fixture.candidate(TEST_A, &first_command, LEFT);
    let (second_red, second) = fixture.candidate(TEST_B, &second_command, RIGHT);

    let mut expected = fixture.global.clone();
    expected["levels"]["package"] = json!(["git version"]);
    expected["levels"]["integration"]["areas"][0]["commands"] =
        json!(["git --version", "git version"]);
    let target = commit(
        &fixture.replay,
        &fixture.parent,
        &[(POLICY, &expected.to_string()), (TARGET_NOTE, "keep me\n")],
    );
    let refs = fixture.refs();

    let (prefix, prefix_tree) = fixture.stage(&first_red, &first, &target).unwrap();
    expected["levels"]["integration"]["areas"][0]["commands"]
        .as_array_mut()
        .unwrap()
        .push(json!(first_command));
    assert_eq!(fixture.policy(&prefix_tree), expected);

    let (_, final_tree) = fixture.stage(&second_red, &second, &prefix).unwrap();
    expected["levels"]["integration"]["areas"][0]["commands"]
        .as_array_mut()
        .unwrap()
        .push(json!(second_command));
    assert_eq!(fixture.policy(&final_tree), expected);
    for (path, origin) in [
        (TEST_A, first_red.as_str()),
        (TEST_B, second_red.as_str()),
        (LEFT, first.as_str()),
        (RIGHT, second.as_str()),
        (TARGET_NOTE, target.as_str()),
    ] {
        assert_eq!(fixture.blob(&final_tree, path), fixture.blob(origin, path));
    }
    assert_eq!(fixture.refs(), refs);
}

#[test]
fn refuses_a_different_target_registration_for_the_same_test() {
    let fixture = Fixture::new();
    let (red, reviewed) = fixture.candidate(TEST_A, &command("frozen_a", false), LEFT);
    let mut target_policy = fixture.global.clone();
    target_policy["levels"]["integration"]["areas"][0]["commands"]
        .as_array_mut()
        .unwrap()
        .push(json!(command("frozen_a", true)));
    let target = commit(
        &fixture.replay,
        &fixture.parent,
        &[(POLICY, &target_policy.to_string())],
    );
    let refs = fixture.refs();

    assert!(fixture.stage(&red, &reviewed, &target).is_none());
    assert_eq!(fixture.policy(&target), target_policy);
    assert_eq!(fixture.refs(), refs);
}
fn git_path(parts: &[&str]) -> String {
    let path: PathBuf = parts.iter().collect();
    path.to_string_lossy().replace(char::from(92), "/")
}
