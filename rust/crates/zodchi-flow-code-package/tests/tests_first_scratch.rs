#[path = "support/tests_first_temp.rs"]
mod tests_first_temp;

use std::{env, fs, path::Path, process::Command};
use tests_first_temp::TempDir;

#[test]
fn successful_drop_removes_only_its_own_root() {
    let first = TempDir::new();
    let second = TempDir::new();
    let root = first.path().to_path_buf();
    fs::write(first.path().join("evidence.txt"), "first").unwrap();
    let sibling = second.path().join("evidence.txt");
    fs::write(&sibling, "second").unwrap();

    drop(first);
    assert_eq!(
        fs::symlink_metadata(root).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert_eq!(fs::read_to_string(sibling).unwrap(), "second");
}

#[test]
#[ignore = "run only as a child by panic_retains_evidence_and_reports_its_root"]
fn panic_child() {
    let temp = TempDir::new();
    fs::write(temp.path().join("evidence.txt"), "retained evidence").unwrap();
    println!("fixture-root={}", temp.path().display());
    panic!("intentional preparation fixture failure");
}

#[test]
fn panic_retains_evidence_and_reports_its_root() {
    let output = Command::new(env::current_exe().unwrap())
        .args(["--ignored", "--exact", "panic_child", "--nocapture"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let root = Path::new(
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("fixture-root="))
            .expect("child did not report a fixture root"),
    );
    assert!(fs::symlink_metadata(root).unwrap().is_dir());
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("zodchi-tests-first-"));
    assert_eq!(
        root.canonicalize().unwrap().parent().unwrap(),
        env::temp_dir().canonicalize().unwrap()
    );

    let evidence = fs::read_to_string(root.join("evidence.txt"));
    fs::remove_dir_all(root).unwrap();
    assert_eq!(evidence.as_deref().ok(), Some("retained evidence"));
    assert!(
        stderr.contains(&format!(
            "Preparation fixture directory retained: {}",
            root.display()
        )),
        "{stderr}"
    );
}
