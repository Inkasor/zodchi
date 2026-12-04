use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_flow_engine::verify::levels::{pre_review::select_package_pre_review, Policy};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

const TREE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LAUNCH: &str = "node scripts/e2e.mjs --cargo-profile check";
const PACKAGE: &str = "printf 'package check\\n'";
const ACTIVE: &str = "printf 'active integration check\\n'";
const UNTOUCHED: &str = "exit 92";
const FALLBACK: &str = "exit 91";

fn repo_file(parts: &[&str]) -> Value {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let file = parts
        .iter()
        .fold(root.to_path_buf(), |path, part| path.join(part));
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

fn production() -> (Policy, Value) {
    let config = repo_file(&[".zodchi", "verify.json"]);
    assert_eq!(config["levels"]["packageSelection"], true);
    let manifest = repo_file(&["scripts", "e2e", "oracle", "manifest.json"]);
    let (mut policy, _) = Policy::parse("base", "seed", "blob".into(), &config["levels"]).unwrap();
    policy.bind_package_manifest(&manifest).unwrap();
    (policy, manifest)
}

fn strings(rows: &Value) -> Vec<&str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_str().unwrap())
        .collect()
}

#[test]
fn committed_policy_skips_docs_and_targets_the_registered_scenario_source() {
    let (policy, manifest) = production();
    let docs = Path::new("docs")
        .join("verification.md")
        .to_string_lossy()
        .replace('\\', "/");
    let plan = policy.package_plan(TREE, &[&docs]).unwrap();
    assert_eq!(plan["changedPaths"], json!([docs]));
    assert_eq!(plan["fallback"], false);
    for key in ["cargo", "e2e", "commands"] {
        assert_eq!(plan[key], json!([]), "{key}");
    }
    assert!(select_package_pre_review(&policy, &plan)
        .unwrap()
        .unwrap()
        .checks
        .is_empty());

    let source = Path::new("rust")
        .join("crates")
        .join("zodchi-e2e")
        .join("src")
        .join("scenarios")
        .join("gateway_jobs.rs")
        .to_string_lossy()
        .replace('\\', "/");
    let mut ids: Vec<_> = manifest["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["rust"]["file"].as_str() == Some(source.as_str()))
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert!(!ids.is_empty());
    ids.sort_unstable();
    let plan = policy.package_plan(TREE, &[&source]).unwrap();
    assert_eq!(plan["fallback"], false);
    assert_eq!(plan["cargo"], json!([]));
    assert_eq!(plan["e2e"], json!(ids));
    assert_eq!(
        plan["commands"],
        json!([format!("{LAUNCH} {}", ids.join(" "))])
    );
    assert!(select_package_pre_review(&policy, &plan)
        .unwrap()
        .unwrap()
        .checks
        .is_empty());
}

#[test]
fn committed_consumers_survive_deduplication_and_fallback_is_bounded() {
    let (policy, _) = production();
    let package = Path::new("rust")
        .join("crates")
        .join("zodchi-flow-code-package")
        .join("src")
        .join("lib.rs")
        .to_string_lossy()
        .replace('\\', "/");
    let flow = Path::new("rust")
        .join("crates")
        .join("zodchi-flow")
        .join("src")
        .join("lib.rs")
        .to_string_lossy()
        .replace('\\', "/");
    let plan = policy
        .package_plan(TREE, &[&package, &flow, &package])
        .unwrap();
    assert_eq!(plan, policy.package_plan(TREE, &[&flow, &package]).unwrap());
    assert_eq!(plan["fallback"], true);
    assert_eq!(
        plan["cargo"],
        json!(["zodchi-flow", "zodchi-flow-code-package"])
    );
    let commands = strings(&plan["commands"]);
    assert_eq!(commands.len(), 2);
    assert!(commands[0].starts_with("cargo test --locked "));
    assert!(commands[0].ends_with("-p zodchi-flow --all-targets"));
    assert_eq!(
        commands[1],
        format!("{LAUNCH} flow-package-budget flow-workflow-help")
    );

    let selected = select_package_pre_review(&policy, &plan).unwrap().unwrap();
    let ids: Vec<_> = selected
        .checks
        .iter()
        .map(|check| check.id.as_str())
        .collect();
    let config = repo_file(&[".zodchi", "verify.json"]);
    let areas = &config["levels"]["preReview"]["areas"];
    let mut expected_ids = vec!["rust.clippy"];
    for area in [
        "rust/crates/zodchi-flow/",
        "rust/crates/zodchi-flow-code-package/",
    ] {
        expected_ids.extend(
            areas[area]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["id"].as_str().unwrap()),
        );
    }
    assert_eq!(ids, expected_ids);
    for required in ["flow.unit", "code-package.unit", "flow.repair-scenarios"] {
        assert!(ids.contains(&required));
    }
    let repair = selected
        .checks
        .iter()
        .find(|row| row.id == "flow.repair-scenarios")
        .unwrap();
    assert_eq!(repair.timeout_sec, 600);
    assert!(repair.cmd.starts_with("cargo test --locked "));
    // The flow scenarios live in one `flow` test target; the line selects them by module.
    assert!(repair
        .cmd
        .contains("-p zodchi-flow --test flow -- round_limit_owner::"));
    let words: Vec<_> = repair.cmd.split_whitespace().collect();
    for module in ["named_loop_checks::", "writer_draft_checks::"] {
        assert!(
            words.contains(&module),
            "{module} missing in {}",
            repair.cmd
        );
    }

    let plan = policy.package_plan(TREE, &[&package]).unwrap();
    let checks = select_package_pre_review(&policy, &plan)
        .unwrap()
        .unwrap()
        .checks;
    assert_eq!(
        checks[0].cmd,
        "cargo clippy --locked --manifest-path rust/Cargo.toml -p zodchi-flow -p zodchi-flow-code-package --all-targets -- -D warnings"
    );
    assert_eq!(checks[0].timeout_sec, 600);

    for path in [
        Path::new("rust")
            .join("Cargo.toml")
            .to_string_lossy()
            .replace('\\', "/"),
        Path::new("rust")
            .join("Cargo.lock")
            .to_string_lossy()
            .replace('\\', "/"),
        Path::new("scripts")
            .join("e2e")
            .join("fake-codex.mjs")
            .to_string_lossy()
            .replace('\\', "/"),
        Path::new("rust")
            .join("crates")
            .join("zodchi-core")
            .join("src")
            .join("lib.rs")
            .to_string_lossy()
            .replace('\\', "/"),
        Path::new("unknown")
            .join("input.dat")
            .to_string_lossy()
            .replace('\\', "/"),
    ] {
        let plan = policy.package_plan(TREE, &[&path]).unwrap();
        assert_eq!(plan["fallback"], true, "{path}");
        let commands = strings(&plan["commands"]);
        let launches: Vec<_> = commands
            .iter()
            .copied()
            .filter(|command| command.starts_with(LAUNCH))
            .collect();
        assert_eq!(launches.len(), 1, "{path}");
        assert!(launches[0]
            .split_whitespace()
            .any(|word| word == "flow-workflow-help"));
        assert!(!commands.contains(&"node scripts/check.mjs"), "{path}");
    }
}

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join(".gitattributes"), "code.txt text eol=lf\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(repo.join("unchanged.txt"), "unchanged\n").unwrap();
    let config = repo.join(".zodchi");
    fs::create_dir(&config).unwrap();
    let oracle = repo.join("scripts").join("e2e").join("oracle");
    fs::create_dir_all(&oracle).unwrap();
    let source = Path::new("rust")
        .join("crates")
        .join("zodchi-e2e")
        .join("src")
        .join("scenarios")
        .join("fixture.rs")
        .to_string_lossy()
        .replace('\\', "/");
    fs::write(
        oracle.join("manifest.json"),
        json!({
            "runner": "rust",
            "scenarios": [{"id": "fixture", "rust": {"file": source}}]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        config.join("verify.json"),
        json!({
            "levels": {
                "version": 1,
                "package": [PACKAGE],
                "packageSelection": true,
                "integration": {
                    "areas": [
                        {"paths": ["code.txt"], "cargo": ["active"], "e2e": [], "commands": [ACTIVE]},
                        {"paths": ["unchanged.txt"], "cargo": ["untouched"], "e2e": [],
                         "commands": [UNTOUCHED]}
                    ],
                    "fallback": {"cargo": [], "e2e": ["fixture"], "commands": [FALLBACK]}
                },
                "release": {"run": "ci"}
            }
        })
        .to_string(),
    )
    .unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

#[test]
fn real_package_selects_from_the_candidate_not_the_claim_and_replays_once() {
    let f = Scenario::copy_from(
        Template::prepared("package-turn-selection", seed),
        "Update code.txt; do not change unchanged.txt.\n",
    );
    f.writer("write", "candidate\n");
    f.review(1, true);
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let out = f
        .start(
            "code-package",
            json!({
                "label": "package-turn-selection", "repo": f.repo(), "brief": f.brief(),
                "files": ["code.txt", "unchanged.txt"], "mode": "agent", "isolated": true,
                "rounds": 1, "fixes": 0, "continuations": 0,
                "models": {
                    "writer": {"candidates": [model("fake-writer")]},
                    "reviewer": {"candidates": [model("fake-reviewer")]}
                }
            }),
        )
        .expect_code(0)
        .json();
    assert_eq!(out["approved"], true);
    let id = out["runId"].as_str().unwrap();
    let events = f.events(id);
    let plan = events
        .iter()
        .find(|row| row["step"] == "checks 1" && row["kind"] == "integration plan")
        .unwrap();
    assert_eq!(plan["plan"]["version"], 2);
    assert_eq!(plan["plan"]["changedPaths"], json!(["code.txt"]));
    assert_eq!(plan["plan"]["commands"], json!([ACTIVE]));
    let checks: Vec<_> = events
        .iter()
        .filter(|row| row["step"] == "checks 1" && row["kind"] == "check ended")
        .collect();
    assert_eq!(checks.len(), 2);
    for (row, command) in checks.into_iter().zip([PACKAGE, ACTIVE]) {
        assert_eq!(row["tree"], plan["plan"]["tree"]);
        assert!(row["seq"].as_u64().unwrap() > plan["seq"].as_u64().unwrap());
        assert_eq!(row["result"]["command"], command);
    }
    f.resume(id).expect_code(0);
    assert_eq!(f.events(id), events);
}
