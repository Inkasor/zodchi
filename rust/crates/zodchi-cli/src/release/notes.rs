use super::{bundle, managed};
use serde_json::{json, Value};
use std::{env, fs};
use zodchi_core::{
    config::{dev_build_commit, is_source_commit},
    util::Result,
};

pub(super) fn report(hook: bool) -> Result<Value> {
    let home = managed::home()?;
    let executable = env::current_exe()?;
    let mut channel = "direct";
    let mut version = bundle::VERSION.to_owned();
    let mut revision = dev_build_commit(&home);
    if revision.is_some() {
        channel = "dev";
    } else if let Ok(Some(selected)) = managed::current(&home) {
        let same = selected["cli"]
            .as_str()
            .and_then(|p| fs::canonicalize(p).ok())
            .zip(fs::canonicalize(&executable).ok())
            .is_some_and(|(a, b)| a == b);
        if same {
            channel = "stable";
            version = selected["version"]
                .as_str()
                .unwrap_or(bundle::VERSION)
                .to_owned();
            revision = executable
                .parent()
                .and_then(|p| p.parent())
                .and_then(|root| {
                    bundle::read_json(&root.join("marketplace/plugins/zodchi/zodchi-build.json"))
                        .ok()
                })
                .and_then(|v| {
                    v["sourceCommit"]
                        .as_str()
                        .filter(|s| is_source_commit(s))
                        .map(str::to_owned)
                });
        }
    }
    if hook {
        let stamp = revision.as_deref().unwrap_or(env!("ZODCHI_BUILD_COMMIT"));
        let commit = stamp.strip_suffix("-dirty").unwrap_or(stamp);
        let build = if is_source_commit(commit) {
            format!(" ({}{})", &commit[..7], &stamp[commit.len()..])
        } else {
            String::new()
        };
        let context = format!(
            "Zodchi {channel} {version}{build}. Delegate work through Zodchi Flow. \
             Start with zodchi flow guide --repo \"<directory>\" for the target worktree. \
             As soon as you receive a run ID, run zodchi flow wait <run-id>. \
             Discover workflows with zodchi flow list and zodchi flow <workflow> --help. \
             Use candidate-acceptance for a candidate build and release-acceptance for a deployed release."
        );
        Ok(
            json!({"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": context}}),
        )
    } else {
        let notes: Value =
            serde_json::from_str(include_str!("../../../../../install/release-notes.json"))
                .expect("valid curated release notes");
        Ok(
            json!({"channel": channel, "version": version, "sourceCommit": revision, "highlights": notes["highlights"]}),
        )
    }
}
