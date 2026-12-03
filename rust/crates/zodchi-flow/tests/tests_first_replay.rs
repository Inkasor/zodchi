//! Tests-first red publication, replay, writer delivery, and candidate freeze through the CLI.

use serde_json::{json, Value};
use std::{env, fs, path::Path, process::Command};
use zodchi_core::util::sha256_hex;
use zodchi_flow_code_package::CUT_EXIT;
use zodchi_flow_engine::{args, verify::CONFIG};

#[allow(dead_code, clippy::duplicate_mod)]
#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;
#[path = "support/harness.rs"]
mod harness;

// `fixture_binaries` builds the fixture programs from the checkout of its parent module.
fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

use harness::{Out, Scenario, Template};

const SOURCE: &str = "src/lib.rs";
const ANCHOR: &str = "// implementation\n";
const INTERFACE: &str = "pub fn answer() -> u32;\n";
const IMPLEMENTATION: &str = "pub fn answer() -> u32 {\n    42\n}\n";
const FULL: &str = "cargo test --locked --manifest-path Cargo.toml -p fixture --lib";
const NARROW: &str = "cargo test --locked --manifest-path Cargo.toml -p fixture --test contract";
const LEGACY_REFUSAL: &str = "tests-first: legacy apply does not accept a tests-first run";

fn test_path(inline: bool) -> &'static str {
    if inline {
        "src/contract.rs"
    } else {
        "tests/contract.rs"
    }
}

fn seed(repo: &Path, inline: bool) {
    harness::git(repo, &["init", "-q", "--template=", "-b", "main"]);
    for dir in ["src", "scripts", ".zodchi"] {
        fs::create_dir(repo.join(dir)).unwrap();
    }
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join(".gitattributes"), "* text eol=lf\n").unwrap();
    fs::write(repo.join(SOURCE), ANCHOR).unwrap();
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
    fs::write(
        repo.join("scripts").join("check.mjs"),
        "import fs from 'node:fs';\n\
         if (fs.readFileSync('src/lib.rs', 'utf8').includes('pub fn answer')) \
         process.exit(1);\n",
    )
    .unwrap();

    let (compile, lint, target) = if inline {
        (
            "cargo test --locked --manifest-path Cargo.toml --profile {target} -p fixture --lib --no-run",
            "cargo clippy --locked --manifest-path Cargo.toml --profile {target} -p fixture --tests -- -D warnings",
            "dev",
        )
    } else {
        (
            "cargo test --locked --manifest-path Cargo.toml -p fixture --test {target} --no-run",
            "cargo clippy --locked --manifest-path Cargo.toml -p fixture --test {target} -- -D warnings",
            "contract",
        )
    };
    let row = |template, target| json!({"template": template, "target": target, "timeoutSec": 600, "uses": ["prepare"]});
    let policy = json!({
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
            "preReview": {"areas": {"src/": [{"id": "fixture.unit", "cmd": FULL, "timeoutSec": 600}]}},
            "namedChecks": {
                "templates": {
                    "format": format!("rustfmt --edition {{target}} {}", test_path(inline)),
                    "compile": compile,
                    "lint": lint,
                    "static": "node scripts/check.mjs {target}"
                },
                "checks": {
                    "prep.format": row("format", "2021"),
                    "prep.compile": row("compile", target),
                    "prep.lint": row("lint", target),
                    "prep.static": row("static", "tests-first")
                }
            }
        }
    });
    fs::write(repo.join(CONFIG), policy.to_string()).unwrap();
    harness::git(repo, &["add", "--all"]);
    harness::git(
        repo,
        &["-c", "commit.gpgSign=false", "commit", "-qm", "Fixture"],
    );
}

fn fixture(inline: bool, agent: bool) -> (Scenario, Value) {
    let template = if inline {
        Template::prepared("tests-first-inline", |repo| seed(repo, true))
    } else {
        Template::prepared("tests-first-integration", |repo| seed(repo, false))
    };
    let f = Scenario::copy_from(template, "Implement the frozen contract.\n");
    let artifacts = f.brief().parent().unwrap().join("artifacts");
    fs::create_dir(&artifacts).unwrap();
    let test = if inline {
        "#[test]\nfn contract() {\n    assert_eq!(super::answer(), 42);\n}\n"
    } else {
        "#[test]\nfn contract() {\n    assert_eq!(fixture::answer(), 42);\n}\n"
    };
    fs::write(artifacts.join("contract.rs"), test).unwrap();

    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let parent_policy = f.git(&["rev-parse", &format!("HEAD:{CONFIG}")]);
    let parent_source = f.git(&["rev-parse", &format!("HEAD:{SOURCE}")]);
    let path = test_path(inline);
    let mut registrations = vec![json!({
        "kind": "policy", "path": CONFIG, "prior": parent_policy,
        "entries": [{"area": "src/", "loopId": "fixture.unit", "test": path}]
    })];
    if inline {
        registrations.push(json!({
            "kind": "inline", "path": SOURCE, "prior": parent_source,
            "entries": [{"anchor": ANCHOR, "module": "contract", "test": path}]
        }));
    }
    let mut raw = json!({
        "label": "tests-first-replay", "repo": f.repo(), "brief": f.brief(),
        "files": [SOURCE], "rounds": 1, "fixes": 0,
        "extendClaim": true, "allowCheckChanges": [path, CONFIG],
    });
    if agent {
        raw["mode"] = json!("agent");
        raw["continuations"] = json!(1);
    }
    let role = args::parse(&raw).unwrap().writer_role();
    raw["models"] = json!({
        (role): {"candidates": [model("fake-writer")]},
        "reviewer": {"candidates": [model("fake-reviewer")]}
    });
    raw["testsFirst"] = json!({
        "version": 1,
        "frozen": [{
            "path": path, "artifact": "contract.rs", "sha256": sha256_hex(test),
            "prior": "absent",
            "target": {
                "kind": if inline { "inline" } else { "integration" },
                "manifest": "Cargo.toml", "package": "fixture", "name": "contract"
            },
            "checks": {"format": "prep.format", "compile": "prep.compile", "lint": "prep.lint"}
        }],
        "registrations": registrations,
        "interface": {
            "text": INTERFACE,
            "scratch": [{
                "path": SOURCE, "prior": parent_source, "anchor": ANCHOR, "text": INTERFACE,
                "bodies": [{"line": 1, "body": "{ ::std::process::abort() }"}]
            }]
        },
        "static": "prep.static"
    });
    (f, raw)
}

fn start_with_cut(f: &Scenario, raw: &Value, point: &str) -> String {
    let bins = fixture_binaries::binaries();
    let args_file = f.root().join("args.json");
    fs::write(&args_file, raw.to_string()).unwrap();
    let mut cli = Command::new(&bins.cli);
    cli.current_dir(f.repo()).env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "CARGO_HOME",
    ] {
        if let Some(value) = env::var_os(key) {
            cli.env(key, value);
        }
    }
    // The preparation phases start the real rustfmt and cargo: they find their toolchain through the
    // caller's Rust installation, not through the private home below.
    if let Some(home) = env::var_os("USERPROFILE").or_else(|| env::var_os("HOME")) {
        let home = Path::new(&home);
        if env::var_os("RUSTUP_HOME").is_none() {
            cli.env("RUSTUP_HOME", home.join(".rustup"));
        }
        if env::var_os("CARGO_HOME").is_none() {
            cli.env("CARGO_HOME", home.join(".cargo"));
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
    ] {
        cli.env(key, f.root().join("home"));
    }
    for key in ["TMPDIR", "TEMP", "TMP"] {
        cli.env(key, f.root().join("tmp"));
    }
    cli.env("ZODCHI_HOME", f.root().join("zodchi"))
        .env("CODEX_HOME", f.root().join("codex"))
        .env("ZODCHI_CHECK_SLOT_DIR", f.root().join("slot"))
        .env("ZODCHI_ROLES", f.root().join("roles"))
        .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
        .env("ZODCHI_FLOW_CUT", point)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", f.root().join("missing-gitconfig"))
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
        .env("GIT_COMMITTER_EMAIL", "fixture@localhost");
    let out = cli
        .args(["flow", "code-package", "--args"])
        .arg(&args_file)
        .output()
        .unwrap();
    Out::from(out).expect_code(CUT_EXIT);

    let mut runs = fs::read_dir(f.root().join("zodchi").join("flows")).unwrap();
    let id = runs.next().unwrap().unwrap().file_name();
    assert!(runs.next().is_none());
    id.into_string().unwrap()
}

fn red_ref(id: &str) -> String {
    format!("refs/zodchi/tests-first/{id}/red")
}

fn manifest(f: &Scenario, id: &str) -> Value {
    let path = f
        .root()
        .join("zodchi")
        .join("flows")
        .join(id)
        .join("run.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn assert_no_writer(f: &Scenario) {
    assert!(!f.root().join("codex").join("fake-turns.jsonl").exists());
}

fn assert_interface(turn: &Value) {
    let prompt = turn["prompt"].as_str().unwrap();
    assert!(prompt.contains("tests-first-interface.txt"), "{prompt}");
    assert!(prompt.contains(INTERFACE), "{prompt}");
}

fn writer_patch(f: &Scenario, red: &str, path: &str, text: &str) {
    let blob = f.git(&["rev-parse", &format!("{red}:{path}")]);
    f.answer(
        "write",
        json!({
            "status": "done", "summary": "Implement answer", "unverified": [], "questions": [],
            "changes": [{
                "op": "modify", "path": path, "from": null, "baseBlob": blob,
                "content": text, "edits": null
            }]
        }),
    );
}

#[test]
fn adopts_the_published_red_commit_and_dispatches_only_after_activation() {
    let (f, raw) = fixture(false, false);
    let parent = f.git(&["rev-parse", "HEAD"]);
    let old_policy = f.git(&["rev-parse", &format!("{parent}:{CONFIG}")]);
    let index_path = f.repo().join(".git").join("index");
    let index = fs::read(&index_path).unwrap();

    let id = start_with_cut(&f, &raw, "tests-first red ref");
    let reference = red_ref(&id);
    let red = f.git(&["rev-parse", &reference]);
    let tree = f.git(&["rev-parse", &format!("{red}^{{tree}}")]);
    assert_eq!(
        f.git(&["rev-list", "--parents", "-n", "1", &red]),
        format!("{red} {parent}")
    );
    assert_eq!(manifest(&f, &id)["testsFirstReceipt"]["state"], "pending");
    let before = f.events(&id);
    assert_eq!(
        before
            .iter()
            .filter(|event| event["kind"] == "tests-first red intent")
            .count(),
        1
    );
    assert!(!before
        .iter()
        .any(|event| event["kind"] == "tests-first red ready"));
    assert_no_writer(&f);
    let red_policy_blob = f.git(&["rev-parse", &format!("{red}:{CONFIG}")]);
    assert_ne!(red_policy_blob, old_policy);
    let red_policy: Value =
        serde_json::from_str(&f.git(&["show", &format!("{red}:{CONFIG}")])).unwrap();
    assert_eq!(
        red_policy["levels"]["preReview"]["areas"]["src/"][0]["cmd"],
        NARROW
    );
    assert_eq!(
        f.git(&["show", &format!("{red}:{SOURCE}")]),
        ANCHOR.trim_end()
    );

    fs::remove_file(f.root().join("artifacts").join("contract.rs")).unwrap();
    writer_patch(&f, &red, SOURCE, IMPLEMENTATION);
    f.review(1, true);
    let result = f.resume(&id).expect_code(0).json();
    assert_eq!(result["approved"], true);
    assert!(result["application"].get("command").is_none());
    let candidate = result["candidate"]["commit"].as_str().unwrap();
    assert_eq!(
        f.git(&["rev-list", "--parents", "-n", "1", candidate]),
        format!("{candidate} {red}")
    );

    let run = manifest(&f, &id);
    assert_eq!(run["base"], red);
    assert_eq!(run["seed"], red);
    assert_eq!(run["isolated"], true);
    let receipt = &run["testsFirstReceipt"];
    assert_eq!(receipt["state"], "ready");
    assert_eq!(receipt["parent"], parent);
    assert_eq!(receipt["tree"], tree);
    assert_eq!(receipt["commit"], red);
    assert_eq!(receipt["ref"], reference);
    assert_eq!(receipt["policyBlob"], red_policy_blob);
    let events = f.events(&id);
    let ready = events
        .iter()
        .position(|event| event["kind"] == "tests-first red ready")
        .unwrap();
    let write = events
        .iter()
        .position(|event| {
            event["kind"] == "intent"
                && event["step"] == "write"
                && event["effect"] == "gateway job"
        })
        .unwrap();
    assert!(ready < write);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "tests-first red ready")
            .count(),
        1
    );
    assert!(events.iter().any(|event| {
        event["kind"] == "pre-review plan" && event["policyBlob"] == red_policy_blob
    }));
    let prepared: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "tests-first prepared")
        .collect();
    assert_eq!(prepared.len(), 1);
    assert_eq!(receipt["preparationSha256"], prepared[0]["receiptSha256"]);
    assert!(run["inputs"]["args"].get("testsFirst").is_none());
    let turns = f.turns();
    assert_interface(turns.iter().find(|turn| turn["step"] == "write").unwrap());

    f.resume(&id).expect_code(0);
    assert_eq!(f.events(&id), events);
    assert_eq!(f.turns(), turns);
    assert_eq!(f.git(&["rev-parse", &reference]), red);
    assert_eq!(f.git(&["rev-parse", "HEAD"]), parent);
    assert_eq!(fs::read(index_path).unwrap(), index);
    assert!(!f.repo().join("tests").exists());

    // Make ancestry insufficient as a legacy-apply gate. This reset belongs to the test.
    f.git(&["reset", "--hard", &red]);
    let legacy = f.invoke(&["flow", "apply", &id]);
    assert_ne!(legacy.code, 0);
    assert!(
        legacy.stdout.contains(LEGACY_REFUSAL) || legacy.stderr.contains(LEGACY_REFUSAL),
        "stdout: {}\nstderr: {}",
        legacy.stdout,
        legacy.stderr
    );
    assert_eq!(f.git(&["rev-parse", "HEAD"]), red);
    assert_eq!(f.events(&id), events);
}

#[test]
fn will_not_replace_a_conflicting_red_ref_or_start_a_writer() {
    let (f, raw) = fixture(false, false);
    let parent = f.git(&["rev-parse", "HEAD"]);
    let id = start_with_cut(&f, &raw, "tests-first red intent");
    let reference = red_ref(&id);
    let absent = "0".repeat(parent.len());
    f.git(&["update-ref", "--no-deref", &reference, &parent, &absent]);

    let stopped = f.resume(&id).expect_code(2).json();
    assert_eq!(
        stopped["refused"],
        "tests-first: red ref conflicts with its intent"
    );
    assert_eq!(manifest(&f, &id)["testsFirstReceipt"]["state"], "pending");
    assert_eq!(f.git(&["rev-parse", &reference]), parent);
    assert!(!f
        .events(&id)
        .iter()
        .any(|event| event["kind"] == "tests-first red ready"));
    assert_no_writer(&f);
}

#[test]
fn a_claim_or_check_allowance_cannot_override_the_freeze() {
    for (inline, path, text, reason) in [
        (
            false,
            test_path(false),
            "#[test]\nfn contract() {}\n",
            "tests-first: frozen path changed: tests/contract.rs",
        ),
        (
            true,
            SOURCE,
            IMPLEMENTATION,
            "tests-first: pinned registration changed: src/lib.rs",
        ),
    ] {
        let (f, raw) = fixture(inline, false);
        let id = start_with_cut(&f, &raw, "tests-first red ref");
        let red = f.git(&["rev-parse", &red_ref(&id)]);
        writer_patch(&f, &red, path, text);

        let result = f.resume(&id).expect_code(2).json();
        assert_eq!(result["stoppedAt"], "tests-first freeze");
        assert_eq!(result["refused"], reason);
        assert!(result.get("candidate").is_none());
        let events = f.events(&id);
        assert_eq!(
            events
                .iter()
                .filter(|event| event["kind"] == "tests-first freeze refused")
                .count(),
            1
        );
        assert!(!events.iter().any(|event| {
            (event["kind"] == "intent" && event["effect"] == "apply patch")
                || (event["kind"] == "waiting" && !event["scope"].is_null())
                || (event["kind"] == "check started" && event["step"] == "checks 1")
        }));
        assert_eq!(f.turns().len(), 1);
    }
}

#[test]
fn inline_registration_does_not_freeze_unrelated_source_edits() {
    let (f, raw) = fixture(true, false);
    let id = start_with_cut(&f, &raw, "tests-first red ref");
    let red = f.git(&["rev-parse", &red_ref(&id)]);
    let registered = f.git(&["show", &format!("{red}:{SOURCE}")]);
    let text = format!("{registered}\n\n{IMPLEMENTATION}");
    writer_patch(&f, &red, SOURCE, &text);
    f.review(1, true);
    let result = f.resume(&id).expect_code(0).json();
    assert_eq!(result["approved"], true);
    let candidate = result["candidate"]["commit"].as_str().unwrap();
    assert_eq!(f.git(&["rev-parse", &format!("{candidate}^")]), red);
}

#[test]
fn delivers_the_interface_in_a_same_thread_agent_continuation() {
    let (f, raw) = fixture(false, true);
    for (step, status, text) in [
        ("write", "more", "// implementation in progress\n"),
        ("write continue 1", "done", IMPLEMENTATION),
    ] {
        f.answer(
            step,
            json!({
                "status": status, "summary": status, "flowWrites": {(SOURCE): text},
                "criteria": [], "questions": [], "changedFiles": [], "checks": []
            }),
        );
    }
    f.review(1, true);
    let id = start_with_cut(&f, &raw, "tests-first red ref");
    assert_eq!(f.resume(&id).expect_code(0).json()["approved"], true);
    let events = f.events(&id);
    assert!(events.iter().any(|event| {
        event["kind"] == "writer continuation" && event["step"] == "write continue 1"
    }));
    let turns = f.turns();
    for step in ["write", "write continue 1"] {
        let mut matching = turns.iter().filter(|turn| turn["step"] == step);
        assert_interface(matching.next().unwrap());
        assert!(matching.next().is_none());
    }
    f.resume(&id).expect_code(0);
    assert_eq!(f.events(&id), events);
    assert_eq!(f.turns(), turns);
}

#[path = "support/tests_first_review_sources_contract.rs"]
mod review_sources_contract;
