use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use zodchi_core::util::sha256_hex;
use zodchi_flow_code_package::tests_first::{admit, prepare, Preparation};
use zodchi_flow_engine::{args, git::Git, journal::Journal, verify::CONFIG};

const TEST: &str = "tests/contract.rs";
const SOURCE: &str = "src/lib.rs";
const ANCHOR: &str = "// public interface\n";
const INTERFACE: &str = "pub fn answer() -> u32;\n";
const ORIGINAL: &str = "\n#[test] fn fixture_probe(){ let path=std::path::Path::new(\"fixture\").join(\"item\"); assert_eq!(path.file_name().unwrap(), \"item\"); }\n\n#[test] fn contract(){ assert_eq!(fixture::answer(),42); }\n";
const FORMATTED: &str = "\
#[test]
fn fixture_probe() {
    let path = std::path::Path::new(\"fixture\").join(\"item\");
    assert_eq!(path.file_name().unwrap(), \"item\");
}

#[test]
fn contract() {
    assert_eq!(fixture::answer(), 42);
}
";
const FULL: &str = "cargo test --locked --manifest-path Cargo.toml -p fixture --lib";
const NARROW: &str = "cargo test --locked --manifest-path Cargo.toml -p fixture --test contract";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap();
        // Windows canonical paths carry the long-path prefix; a check command run through Bash cannot use it.
        #[cfg(windows)]
        let root = PathBuf::from(
            root.to_string_lossy()
                .trim_start_matches([std::path::MAIN_SEPARATOR, '?']),
        );
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        loop {
            let next = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = root.join(format!("zodchi-tests-first-{}-{next}", std::process::id()));
            match builder.create(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("could not create preparation fixture: {error}"),
            }
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    git: Git,
    parent: String,
    parent_tree: String,
    policy_blob: String,
    raw: Value,
    home: PathBuf,
    artifacts: PathBuf,
    _temp: TempDir,
}

fn policy(probe: &str) -> Value {
    let row = |template, target| json!({"template": template, "target": target, "timeoutSec": 600, "uses": ["prepare"]});
    json!({
        "env": {"CARGO_TARGET_DIR": "{cache}/target"},
        "tools": ["cargo", "node", "rustfmt"],
        "levels": {
            "version": 1,
            "package": ["exit 0"],
            "integration": {
                "areas": [{"paths": ["src/"], "cargo": ["fixture"], "e2e": [], "commands": [FULL]}],
                "fallback": {"cargo": ["fixture"], "e2e": [], "commands": [FULL]}
            },
            "release": {"run": "ci"},
            "preReview": {
                "areas": {"src/": [{"id": "fixture.unit", "cmd": FULL, "timeoutSec": 600}]}
            },
            "namedChecks": {
                "templates": {
                    "format": "rustfmt --edition {target} tests/contract.rs",
                    "compile": "cargo test --locked --manifest-path Cargo.toml -p fixture --test {target} --no-run",
                    "lint": "cargo clippy --locked --manifest-path Cargo.toml -p fixture --test {target} -- -D warnings",
                    "probe": "cargo test --locked --manifest-path Cargo.toml -p fixture --test contract {target} -- --exact",
                    "static": "node scripts/check.mjs {target}"
                },
                "checks": {
                    "prep.format": row("format", "2021"),
                    "prep.compile": row("compile", "contract"),
                    "prep.lint": row("lint", "contract"),
                    "prep.probe": row("probe", probe),
                    "prep.static": row("static", "tests-first"),
                    "loop.only": {
                        "template": "static", "target": "tests-first",
                        "timeoutSec": 600, "uses": ["loop"]
                    }
                }
            }
        }
    })
}

impl Fixture {
    fn new(probe: &str) -> Self {
        let temp = TempDir::new();
        let repo = temp.0.join("repo");
        let home = temp.0.join("home");
        let artifacts = temp.0.join("artifacts");
        for dir in [&repo, &home, &artifacts] {
            fs::create_dir(dir).unwrap();
        }
        for dir in ["src", "scripts", ".zodchi"] {
            fs::create_dir(repo.join(dir)).unwrap();
        }
        fs::write(
            repo.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            repo.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(repo.join(".gitattributes"), "* text eol=lf\n").unwrap();
        fs::write(repo.join("src").join("lib.rs"), ANCHOR).unwrap();
        fs::write(
            repo.join("scripts").join("check.mjs"),
            r##"import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
assert.equal(fs.readFileSync(path.join("src", "lib.rs"), "utf8"), "// public interface\n");
assert.ok(fs.readFileSync(path.join("tests", "contract.rs"), "utf8").startsWith("#[test]\n"));
const policy = JSON.parse(fs.readFileSync(path.join(".zodchi", "verify.json"), "utf8"));
assert.ok(policy.levels.preReview.areas["src/"][0].cmd.endsWith("--test contract"));
"##,
        )
        .unwrap();
        fs::write(
            repo.join(".zodchi").join("verify.json"),
            policy(probe).to_string(),
        )
        .unwrap();
        fs::write(artifacts.join("contract.rs"), ORIGINAL).unwrap();
        let brief = temp.0.join("brief.md");
        fs::write(&brief, "Implement the frozen contract.\n").unwrap();

        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        git.run(&["add", "--all"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "--quiet",
            "-m",
            "fixture",
        ])
        .unwrap();
        let parent = git.rev("HEAD").unwrap();
        let parent_tree = git.rev("HEAD^{tree}").unwrap();
        let policy_blob = git.rev(&format!("{parent}:{CONFIG}")).unwrap();
        let source_blob = git.rev(&format!("{parent}:{SOURCE}")).unwrap();
        let raw = json!({
            "label": "tests-first", "repo": repo, "brief": brief, "files": [SOURCE],
            "testsFirst": {
                "version": 1,
                "frozen": [{
                    "path": TEST, "artifact": "contract.rs", "sha256": sha256_hex(ORIGINAL),
                    "prior": "absent",
                    "target": {
                        "kind": "integration", "manifest": "Cargo.toml",
                        "package": "fixture", "name": "contract"
                    },
                    "checks": {
                        "format": "prep.format", "compile": "prep.compile", "lint": "prep.lint",
                        "fixture": {"id": "prep.probe", "test": probe}
                    }
                }],
                "registrations": [{
                    "kind": "policy", "path": CONFIG, "prior": policy_blob,
                    "entries": [{"area": "src/", "loopId": "fixture.unit", "test": TEST}]
                }],
                "interface": {
                    "text": INTERFACE,
                    "scratch": [{
                        "path": SOURCE, "prior": source_blob, "anchor": ANCHOR, "text": INTERFACE,
                        "bodies": [{"line": 1, "body": "{ ::std::process::abort() }"}]
                    }]
                },
                "static": "prep.static"
            }
        });
        Self {
            git,
            parent,
            parent_tree,
            policy_blob,
            raw,
            home,
            artifacts,
            _temp: temp,
        }
    }

    fn request<'a>(&'a self, raw: &'a Value) -> Preparation<'a> {
        Preparation {
            raw,
            git: &self.git,
            parent: &self.parent,
            artifacts: &self.artifacts,
            home: &self.home,
        }
    }

    fn journal(&self) -> Journal {
        let id = zodchi_flow_engine::journal::new_run_id();
        Journal::create(
            &self.home,
            &id,
            &json!({"runId": id, "workflow": "tests-first-fixture"}),
        )
        .unwrap()
    }

    fn assert_original_checkout(&self, refs: &str) {
        assert_eq!(self.git.rev("HEAD").unwrap(), self.parent);
        assert_eq!(self.git.run(&["show-ref"]).unwrap(), refs);
        assert!(self
            .git
            .run(&["status", "--porcelain=v1", "--untracked-files=all"])
            .unwrap()
            .is_empty());
        assert_eq!(
            fs::read_to_string(self.git.root.join("src").join("lib.rs")).unwrap(),
            ANCHOR
        );
        assert!(!self.git.root.join("tests").exists());
    }
}

#[test]
fn ordinary_args_do_not_admit_the_preparation_opt_in() {
    let mut raw = json!({
        "label": "plain", "repo": Path::new(env!("CARGO_MANIFEST_DIR")),
        "brief": "brief.md", "files": ["src/lib.rs"]
    });
    assert!(args::parse(&raw).is_ok());
    raw["testsFirst"] = json!({});
    assert_eq!(
        args::parse(&raw).unwrap_err(),
        "args.testsFirst: use the tests-first preparation entry point"
    );
}

#[test]
fn admission_pins_parent_and_policy_and_refuses_bad_inputs() {
    let fixture = Fixture::new("fixture_probe");
    let pin = admit(&fixture.request(&fixture.raw)).unwrap();
    assert_eq!(pin["parent"], fixture.parent);
    assert_eq!(pin["parentTree"], fixture.parent_tree);
    assert_eq!(pin["policyBlob"], fixture.policy_blob);
    assert_eq!(
        pin["argsSha256"],
        zodchi_flow_engine::input_common::args_digest(&fixture.raw)
    );

    for (pointer, value, expected) in [
        (
            "/testsFirst/registrations/0/kind",
            json!("cargo-target"),
            "tests-first: unsupported registration kind",
        ),
        (
            "/testsFirst/frozen/0/path",
            json!("tests/../contract.rs"),
            "tests-first: unsafe or duplicate path",
        ),
        (
            "/testsFirst/frozen/0/checks/compile",
            json!("cargo test"),
            "tests-first: invalid check ID",
        ),
        (
            "/testsFirst/frozen/0/checks/static",
            json!("prep.static"),
            "tests-first: invalid manifest",
        ),
        (
            "/testsFirst/static",
            json!("loop.only"),
            r#"tests-first checks: named check "loop.only" is not enabled for prepare"#,
        ),
        (
            "/testsFirst/registrations/0/prior",
            json!("1111111111111111111111111111111111111111"),
            "tests-first: prior blob does not match",
        ),
    ] {
        let mut raw = fixture.raw.clone();
        if pointer == "/testsFirst/frozen/0/checks/static" {
            raw["testsFirst"]["frozen"][0]["checks"]["static"] = value;
        } else {
            *raw.pointer_mut(pointer).unwrap() = value;
        }
        assert_eq!(admit(&fixture.request(&raw)).unwrap_err().0, expected);
    }

    let mut raw = fixture.raw.clone();
    raw["testsFirst"]["interface"]["text"] = json!("pub fn answer() -> u32 { 42 }\n");
    raw["testsFirst"]["interface"]["scratch"][0]["text"] =
        raw["testsFirst"]["interface"]["text"].clone();
    assert_eq!(
        admit(&fixture.request(&raw)).unwrap_err().0,
        "tests-first: unsupported or executable scratch declaration"
    );

    fs::write(fixture.artifacts.join("contract.rs"), "changed\n").unwrap();
    assert_eq!(
        admit(&fixture.request(&fixture.raw)).unwrap_err().0,
        "tests-first: artifact missing or changed"
    );
}

#[test]
fn prepares_the_stub_free_tree_and_replays_without_starting_checks_again() {
    let fixture = Fixture::new("fixture_probe");
    let refs = fixture.git.run(&["show-ref"]).unwrap();
    let request = fixture.request(&fixture.raw);
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();

    let receipt = prepare(&request, &mut journal).unwrap();
    assert_eq!(receipt["status"], "prepared");
    assert_eq!(receipt["parent"], fixture.parent);
    assert_eq!(receipt["policyBlob"], fixture.policy_blob);
    assert_eq!(receipt["interface"], INTERFACE);
    assert_eq!(receipt["fixtureValidation"], "passed");
    assert_ne!(receipt["tree"], fixture.parent_tree);
    assert_eq!(receipt["changes"][TEST]["text"], FORMATTED);
    assert!(receipt["changes"].get(SOURCE).is_none());
    let policy: Value =
        serde_json::from_str(receipt["changes"][CONFIG]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        policy["levels"]["preReview"]["areas"]["src/"][0]["cmd"],
        NARROW
    );
    assert_eq!(
        policy["levels"]["integration"]["areas"][0]["commands"][0],
        format!("{FULL} --test contract")
    );
    assert_eq!(
        policy["levels"]["integration"]["fallback"]["commands"][0],
        FULL
    );
    let roles: Vec<_> = receipt["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| check["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["format", "compile", "lint", "fixture", "static"]);
    assert_eq!(
        journal
            .events()
            .iter()
            .filter(|row| row["kind"] == "check started")
            .count(),
        roles.len()
    );

    let events = journal.events().to_vec();
    assert_eq!(prepare(&request, &mut journal).unwrap(), receipt);
    assert_eq!(journal.events(), events.as_slice());
    let mut changed = fixture.raw.clone();
    changed["label"] = json!("another-input");
    assert_eq!(
        prepare(&fixture.request(&changed), &mut journal)
            .unwrap_err()
            .0,
        "tests-first: preparation pin differs"
    );
    assert_eq!(journal.events(), events.as_slice());
    fixture.assert_original_checkout(&refs);
}

#[test]
fn a_green_command_that_matches_no_fixture_tests_is_not_preparation_success() {
    let fixture = Fixture::new("missing_probe");
    let refs = fixture.git.run(&["show-ref"]).unwrap();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();

    assert_eq!(
        prepare(&fixture.request(&fixture.raw), &mut journal)
            .unwrap_err()
            .0,
        "tests-first: fixture probe did not run exactly one passing test"
    );
    assert!(!journal
        .events()
        .iter()
        .any(|row| row["kind"] == "tests-first prepared"));
    assert_eq!(
        journal
            .events()
            .iter()
            .filter(|row| row["kind"] == "check started")
            .count(),
        4
    );
    fixture.assert_original_checkout(&refs);
}
