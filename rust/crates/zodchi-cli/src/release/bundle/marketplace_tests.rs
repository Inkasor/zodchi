use super::{read_json, write_marketplace, VERSION};
use serde_json::json;
use std::{fs, path::Path};

#[test]
fn installed_host_contract() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("repository root");
    let temp = tempfile::tempdir().unwrap();
    let marketplace = temp.path().join("marketplace");

    // The catalog is written through unchanged; it is not under test.
    write_marketplace(&marketplace, source, None, &json!([])).unwrap();

    let plugin = marketplace.join("plugins").join("zodchi");
    let claude = read_json(&plugin.join(".claude-plugin").join("plugin.json")).unwrap();
    let codex = read_json(&plugin.join(".codex-plugin").join("plugin.json")).unwrap();

    for manifest in [&claude, &codex] {
        assert_eq!(manifest["name"], "zodchi");
        assert_eq!(manifest["version"], VERSION);
        assert!(manifest.get("hooks").is_none());
    }
    assert_eq!(
        claude["mcpServers"],
        json!({
            "zodchi-flow": {
                "command": "zodchi",
                "args": ["claude-channel", "stdio"]
            }
        })
    );
    let monitors = claude["experimental"]["monitors"]
        .as_array()
        .expect("native Claude plugin monitors");
    assert!(monitors
        .iter()
        .any(|monitor| monitor["name"] == "zodchi-flow-notices"
            && monitor["command"] == "zodchi claude-monitor"
            && monitor["when"] == "always"
            && monitor["description"]
                .as_str()
                .is_some_and(|value| !value.is_empty())));
    assert!(codex.get("experimental").is_none());
    assert!(codex.get("mcpServers").is_none());
    assert_eq!(codex["skills"], "./skills/");
    assert_eq!(
        fs::read(plugin.join("hooks").join("hooks.json")).unwrap(),
        fs::read(source.join("install").join("session-start-hooks.json")).unwrap()
    );

    let skill = Path::new("skills").join("zodchi-flow").join("SKILL.md");
    let canonical = fs::read(source.join(&skill)).unwrap();
    for root in [
        plugin,
        source.join("plugins").join("codex"),
        source.join("plugins").join("claude-code").join("core"),
    ] {
        let file = root.join(&skill);
        let actual = fs::read(&file).unwrap_or_else(|err| panic!("{}: {err}", file.display()));
        assert!(
            actual == canonical,
            "{} differs from canonical",
            file.display()
        );
    }
}
