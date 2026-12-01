use serde_json::Value;
use std::{path::PathBuf, process::Command, sync::OnceLock};

pub(super) struct FixtureBinaries {
    // Shared by several test targets; not every target starts the CLI.
    #[allow(dead_code)]
    pub(super) cli: PathBuf,
    pub(super) flow_codex: PathBuf,
}

pub(super) fn binaries() -> &'static FixtureBinaries {
    static BINARIES: OnceLock<FixtureBinaries> = OnceLock::new();
    BINARIES.get_or_init(|| {
        if let Some(file) = std::env::var_os("ZODCHI_TEST_BINARIES") {
            let manifest = std::env::current_dir().unwrap().join(file);
            let bytes = std::fs::read(&manifest).unwrap_or_else(|error| {
                panic!(
                    "cannot read ZODCHI_TEST_BINARIES {}: {error}",
                    manifest.display()
                )
            });
            let paths: Value = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                panic!(
                    "invalid ZODCHI_TEST_BINARIES {}: {error}",
                    manifest.display()
                )
            });
            let executable = |key: &str| {
                let path = paths[key]
                    .as_str()
                    .filter(|path| !path.is_empty())
                    .unwrap_or_else(|| {
                        panic!(
                            "missing {key} executable path in ZODCHI_TEST_BINARIES {}",
                            manifest.display()
                        )
                    });
                let path = manifest.parent().unwrap().join(path);
                assert!(
                    path.is_file(),
                    "ZODCHI_TEST_BINARIES {key} executable not found: {}",
                    path.display()
                );
                path
            };
            return FixtureBinaries {
                cli: executable("cli"),
                flow_codex: executable("flowCodex"),
            };
        }
        // These binaries belong to sibling packages. Cargo reports their paths in the build output.
        const FAKE: &str = "zodchi-e2e-fake-codex-flow";
        let test = std::env::current_exe().unwrap();
        let directory = test
            .ancestors()
            .find(|p| {
                matches!(
                    p.file_name().and_then(|n| n.to_str()),
                    Some("deps" | "build")
                )
            })
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name());
        let profile = match directory.and_then(|name| name.to_str()) {
            Some("flow-check") => "flow-check",
            Some("release") => "release",
            _ => "dev",
        };
        let output = Command::new(env!("CARGO"))
            .current_dir(super::checkout().join("rust"))
            .args([
                "build",
                "--profile",
                profile,
                "--offline",
                "--locked",
                "-p",
                "zodchi-cli",
                "-p",
                "zodchi-e2e",
                "--bin",
                "zodchi",
                "--bin",
                FAKE,
                "--message-format=json",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let artifacts: Vec<Value> = stdout
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| row["reason"] == "compiler-artifact")
            .collect();
        let executable = |name: &str| {
            artifacts
                .iter()
                .filter(|row| row["target"]["name"] == name)
                .find_map(|row| row["executable"].as_str())
                .map(PathBuf::from)
                .unwrap_or_else(|| panic!("Cargo did not report the {name} executable"))
        };
        FixtureBinaries {
            cli: executable("zodchi"),
            flow_codex: executable(FAKE),
        }
    })
}
