#[path = "support/harness.rs"]
mod harness;

use harness::{git, Scenario, Template};
use std::{fs, path::Path};

const MAINTENANCE_MODE: &[&str] = &[
    "config",
    "--type=bool",
    "--default=true",
    "--get",
    "maintenance.autoDetach",
];

fn build(repo: &Path) {
    git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("seed.txt"), "stable fixture\n").unwrap();
    git(repo, &["add", "seed.txt"]);
    git(repo, &["commit", "-qm", "Seed"]);
    assert_eq!(
        git(repo, MAINTENANCE_MODE),
        "false",
        "template Git commands must finish automatic maintenance before copying begins"
    );
}

#[test]
fn template_build_uses_foreground_git_maintenance_without_changing_the_copy() {
    let source = Template::prepared("foreground-maintenance", build);
    let copy = Scenario::copy_from(source, "fixture");
    assert_eq!(copy.git(MAINTENANCE_MODE), "true");
    assert_eq!(copy.git(&["show", "HEAD:seed.txt"]), "stable fixture");
    assert!(copy.git(&["status", "--porcelain"]).is_empty());
}
