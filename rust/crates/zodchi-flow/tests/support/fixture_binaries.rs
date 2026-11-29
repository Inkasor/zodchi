use serde_json::Value;
use std::{path::PathBuf, process::Command, sync::OnceLock};

pub(super) struct FixtureBinaries {
    pub(super) cli: PathBuf,
    pub(super) flow_codex: PathBuf,
}

pub(super) fn binaries() -> &'static FixtureBinaries {
    static BINARIES: OnceLock<FixtureBinaries> = OnceLock::new();
    BINARIES.get_or_init(|| {
        // These binaries belong to sibling packages. Cargo reports their paths in the build output.
        const FAKE: &str = "zodchi-e2e-fake-codex-flow";
        let output = Command::new(env!("CARGO"))
            .current_dir(super::checkout().join("rust"))
            .args([
                "build",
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
