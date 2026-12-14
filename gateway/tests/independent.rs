use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs, path::Path, process};

const ALLOWED: [&str; 5] = ["base64", "keyring", "serde_json", "sha2", "time"];
const LOCAL: [&str; 3] = ["path", "git", ".."];
const REGISTRY: &str = "source = \"registry+https://github.com/rust-lang/crates.io-index\"";
const SECTIONS: [&str; 5] = [
    "[workspace]",
    "[package]",
    "[dependencies]",
    "[profile.dev]",
    "[profile.release]",
];

#[test]
fn manifests_name_no_legacy_core() {
    let version = Command::new(env!("CARGO_BIN_EXE_zodchi-gateway"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        format!("zodchi-gateway {}", env!("CARGO_PKG_VERSION"))
    );
    let mut section = "";
    for line in include_str!("../Cargo.toml").lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            assert!(SECTIONS.contains(&line), "{line}");
            section = line;
            continue;
        }
        let local = LOCAL.iter().any(|word| line.contains(word));
        assert!(!local, "{line}");
        if section == "[dependencies]" {
            let (key, value) = line.split_once('=').expect(line);
            assert!(ALLOWED.contains(&key.trim()), "{line}");
            assert!(!value.contains("package"), "{line}");
        }
    }

    let lock = include_str!("../Cargo.lock");
    let name = format!("name = \"{}\"", env!("CARGO_PKG_NAME"));
    assert!(lock.contains(&name));
    for block in lock.split("[[package]]").skip(1) {
        if block.lines().any(|line| line == REGISTRY) {
            continue;
        }
        assert!(block.lines().any(|line| line == name), "{block}");
    }
}

#[test]
fn copied_binary_runs_alone() {
    let binary = Path::new(env!("CARGO_BIN_EXE_zodchi-gateway"));
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let folder = format!("zodchi-alone-{}-{}", process::id(), stamp.as_nanos());
    let dir = env::temp_dir().join(folder);
    fs::create_dir(&dir).unwrap();
    let copy = dir.join(binary.file_name().unwrap());
    fs::copy(binary, &copy).unwrap();
    let out = Command::new(&copy)
        .arg("--version")
        .current_dir(&dir)
        .env_clear()
        .output();
    let _ = fs::remove_dir_all(&dir);
    let out = out.unwrap();
    let version = format!("zodchi-gateway {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, version.as_bytes());
    assert!(out.stderr.is_empty());
}
