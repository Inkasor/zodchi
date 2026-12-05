//! Scenario directories remain available for diagnosis when the test unwinds.
use crate::harness;

use harness::{Scenario, Template};
use std::{env, fs, path::Path, process::Command};

fn seed(repo: &Path) {
    fs::write(repo.join("fixture.txt"), "retained evidence").unwrap();
}

#[test]
fn successful_drop_removes_the_scenario() {
    let scenario = Scenario::copy_from(Template::prepared("keep-success", seed), "demo");
    let root = scenario.root().to_path_buf();
    drop(scenario);
    assert!(!root.exists());
}

#[test]
fn failing_child() {
    if env::var_os("FLOW_FIXTURE_PANIC_CHILD").is_some() {
        let scenario = Scenario::copy_from(Template::prepared("keep-failure", seed), "demo");
        println!("fixture-root={}", scenario.root().display());
        panic!("intentional fixture failure");
    }
}

#[test]
fn failed_drop_preserves_evidence_and_reports_the_directory() {
    let child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "scenario_retention::failing_child",
            "--nocapture",
        ])
        .env("FLOW_FIXTURE_PANIC_CHILD", "1")
        .output()
        .unwrap();
    assert!(!child.status.success());
    let stdout = String::from_utf8(child.stdout).unwrap();
    let root = Path::new(
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("fixture-root="))
            .expect("child created the scenario"),
    );
    assert!(root.starts_with(env::temp_dir()));
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("zodchi-scenario-"));
    let evidence = fs::read_to_string(root.join("repo").join("fixture.txt"));
    let stderr = String::from_utf8(child.stderr).unwrap();
    if root.exists() {
        fs::remove_dir_all(root).unwrap();
    }
    assert_eq!(evidence.as_deref().ok(), Some("retained evidence"));
    assert!(
        stderr.contains(root.to_str().unwrap()),
        "missing retained directory in {stderr}"
    );
}
