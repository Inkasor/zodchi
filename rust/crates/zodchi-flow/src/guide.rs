//! A read-only entry point for choosing and supervising Flow work in one repository.

use crate::{catalog, cli as flow, git::Git, journal, registry, runs, Exit, HELP_FLAGS};
use serde_json::{json, Value};
use std::{
    env,
    fmt::Write,
    path::{Path, PathBuf},
};
use zodchi_core::{
    config::{dev_build_commit, user_home},
    util::{fail, GatewayError, Result},
};
use zodchi_flow_engine::verify;

pub(crate) const USAGE: &str = "Usage: zodchi flow guide --repo <directory> [--json]";

pub(crate) fn cli(args: &[String], text: Option<&mut Option<String>>) -> Result<Exit> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    if let [flag] = args.as_slice() {
        if HELP_FLAGS.contains(flag) {
            return Ok(Exit {
                code: 0,
                result: json!({ "usage": USAGE }),
            });
        }
    }
    let (directory, as_json) = parse(&args)?;
    let result = Git::with_preview(|| guide(directory))?;
    if let Some(text) = text.filter(|_| !as_json) {
        *text = Some(render(&result));
    }
    Ok(Exit { code: 0, result })
}

fn parse<'a>(args: &[&'a str]) -> Result<(&'a Path, bool)> {
    let (path, as_json) = match args {
        ["--repo", path] => (*path, false),
        ["--repo", path, "--json"] | ["--json", "--repo", path] => (*path, true),
        _ => return fail(USAGE),
    };
    if path.is_empty() || path.starts_with("--") {
        return fail(USAGE);
    }
    Ok((Path::new(path), as_json))
}

fn command(args: &[&str]) -> Value {
    json!(["zodchi", "flow"]
        .into_iter()
        .chain(args.iter().copied())
        .collect::<Vec<_>>())
}

fn guide(directory: &Path) -> Result<Value> {
    if !directory.is_dir() {
        return fail("--repo must name an existing Git worktree directory.");
    }
    let root = Git::new(directory)
        .run(&["rev-parse", "--show-toplevel"])
        .map_err(|_| GatewayError("--repo must name a readable Git worktree.".into()))?;
    let root = root.trim_end_matches(['\r', '\n']);
    // A bad scope is a command error. Only reader failures belong in the work section.
    runs::repo_identity(Path::new(root))
        .map_err(|_| GatewayError("--repo must name a readable Git worktree.".into()))?;
    let git = Git::new(Path::new(root));
    let head = git
        .test(&["rev-parse", "--verify", "--quiet", "HEAD"])?
        .then(|| git.rev("HEAD^{commit}"))
        .transpose()?;
    let installed = registry::compiled_catalog();
    let enabled = if head.is_some() {
        catalog::project(Path::new(root), registry::compiled_catalog)?
    } else {
        installed.clone()
    };
    let home = env::var_os("ZODCHI_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".zodchi"));
    Ok(json!({
        "schemaVersion": 1,
        "target": {
            "repo": root,
            "head": head,
            "build": { "version": env!("CARGO_PKG_VERSION"), "devSourceCommit": dev_build_commit(&home) },
            "buildDetails": ["zodchi", "release", "notes"],
        },
        "routes": routes(root, &enabled),
        "project": project(&git, head.as_deref(), &installed, &enabled)?,
        "supervise": {
            "dryRun": registry::get("code-package").filter(|entry| entry.dry_run.is_some())
                .map(|_| command(&["code-package", "--args", "<file.json>", "--dry-run"])),
            "detach": command(&["code-package", "--args", "<file.json>", "--detach"]),
            "startPolicy": "Preview checks the proposed package gates. A detached start returns a run ID. Read its journal for the outcome.",
            "status": command(&["status", "<run-id>", "--short"]),
            "wait": command(&["wait", "<run-id>", "--on", "stage", "--after", "<cursor>", "--json"]),
            "cursorPolicy": "Use start for stage history on the first wait. Pass the returned cursor to the next wait after a change or timeout. Notify the owner on a finish, question, or stop.",
            "handoff": command(&["status", "<run-id>", "--handoff", "--text"]),
        },
        "recover": {
            "reply": command(&["reply", "<run-id>", "--file", "<answer-file>"]),
            "reviewGapReply": command(&["reply", "<run-id>", "--file", "<answer-file>", "--context", "<path>"]),
            "scopeReply": command(&["reply", "<run-id>", "--allow-files", "<paths.json>"]),
            "resume": command(&["<workflow>", "--resume", "<run-id>"]),
            "rerun": command(&["<workflow>", "--resume", "<run-id>", "--rerun", "<step>"]),
            "waveResume": command(&["wave", "resume", "<wave-id>"]),
            "policy": "Use the offered answer form. For an approved scope extension, supply a JSON array of exact paths. For a review-gap reply, repeat --context for each exact path in the checked candidate. Record the reply, then resume with the same ID. Rerun the exact stopped step when the run calls for an explicit retry.",
        },
        "work": {
            "runs": scoped_work("runs", root),
            "attention": scoped_work("attention", root),
        },
    }))
}

fn workflows(catalog: &Value) -> impl Iterator<Item = &Value> {
    catalog["workflows"]
        .as_array()
        .expect("workflow catalog")
        .iter()
}

fn routes(root: &str, enabled: &Value) -> Value {
    let workflows: Vec<_> = workflows(enabled)
        .map(|entry| {
            let name = entry["name"].as_str().expect("workflow name");
            let mut route = json!({
                "name": name, "domain": entry["domain"], "version": entry["version"],
                "purpose": entry["purpose"], "help": command(&[name, "--help"]),
            });
            if name == verify::NAME {
                route["command"] = command(&[name, "<commit-or-ref>", "--repo", root]);
            }
            route
        })
        .collect();
    json!({
        "catalog": command(&["list", "--repo", root]),
        "workflowHelp": command(&["<workflow>", "--help"]),
        "workflows": workflows,
        "controls": [
            { "purpose": "Validate a plan of dependent code packages before starting a wave.",
              "command": command(&["wave", "validate", "<plan.json>"]) },
            { "purpose": "Apply an approved isolated code package to its recorded target.",
              "command": command(&["apply", "<run-id>"]) },
            { "purpose": "Integrate a retained candidate onto an integration ref and run specified checks.",
              "command": command(&["integrate", "<run-id>", "--onto", "<ref>"]) },
        ],
    })
}

fn domains(catalog: &Value) -> std::collections::BTreeSet<&str> {
    workflows(catalog)
        .filter_map(|entry| entry["domain"].as_str())
        .collect()
}

fn project(git: &Git, head: Option<&str>, installed: &Value, enabled: &Value) -> Result<Value> {
    let mut settings = Vec::new();
    for path in [
        catalog::PROJECT,
        ".zodchi/models.json",
        verify::CONFIG,
        verify::PROJECT_SKILL,
        verify::LEGACY_SKILL,
    ] {
        let entry = head
            .map(|head| git.entry_at(head, path))
            .transpose()?
            .flatten();
        let state = match entry {
            Some((mode, kind, _))
                if kind == "blob" && matches!(mode.as_str(), "100644" | "100755") =>
            {
                "committed"
            }
            Some(_) => "nonRegular",
            None => "absent",
        };
        settings.push(json!({ "path": path, "state": state }));
    }
    let enabled_domains = domains(enabled);
    let disabled_domains: Vec<_> = domains(installed)
        .difference(&enabled_domains)
        .copied()
        .collect();
    Ok(json!({
        "settingsAtHead": settings,
        "enabledDomains": enabled_domains,
        "disabledDomains": disabled_domains,
        "verificationPolicy": "Verification uses the committed plan and supported run overrides. If a package has a verify skill and no committed plan, supply its verify commands in the package args.",
        "scopePolicy": "For code-package declare exact files. Use allowCheckChanges for explicitly approved protected paths. Launch gates evaluate the proposed inputs.",
        "rolePolicy": "Model candidates are configured in shipped defaults, ~/.zodchi/models.json, .zodchi/models.json, then args.models where supported. Run gates select models. The handoff shows selected models and recorded answers when available.",
    }))
}

fn scoped_work(name: &str, root: &str) -> Value {
    let args = [name.to_owned(), "--repo".into(), root.to_owned()];
    let mut section = json!({ "command": command(&[name, "--repo", root]) });
    match flow(&args) {
        Ok(exit)
            if (exit.code == 0 || (name == "attention" && exit.code == 2))
                && exit.result.is_array() =>
        {
            let rows = exit.result.as_array().expect("scoped rows");
            let items: Vec<_> = rows.iter().filter_map(|row| work_item(name, row)).collect();
            section["state"] = json!("available");
            section["items"] = json!(items);
        }
        _ => section["state"] = json!("unavailable"),
    }
    section
}

fn work_item(name: &str, row: &Value) -> Option<Value> {
    let id = row["runId"].as_str().filter(|id| journal::is_run_id(id))?;
    let state = match (name, row["status"].as_str(), row["kind"].as_str()) {
        ("runs", Some("finished" | "closed"), _) => return None,
        (
            "runs",
            Some(
                state
                @ ("running" | "waiting" | "stopped" | "ready" | "interrupted" | "processing"),
            ),
            _,
        ) => state,
        (
            "attention",
            _,
            Some(
                kind @ ("waiting" | "stopped" | "interrupted" | "candidate" | "integrated"
                | "stale"),
            ),
        ) => kind,
        _ => "unknown",
    };
    let workflow = row["workflow"]
        .as_str()
        .filter(|name| *name == "wave" || registry::catalog_entry(name).is_some());
    // Journal prose, arbitrary labels and paths belong to the explicit run readers.
    Some(json!({ "runId": id, "workflow": workflow, "state": state }))
}

fn render(guide: &Value) -> String {
    let label = |value: &Value| value.as_str().unwrap_or("unknown").to_owned();
    let argv = |value: &Value| {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|arg| {
                if arg
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || c == '"')
                {
                    format!("{arg:?}")
                } else {
                    arg.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let target = &guide["target"];
    let build = &target["build"];
    let project = &guide["project"];
    let routes = &guide["routes"];
    let supervise = &guide["supervise"];
    let recover = &guide["recover"];
    let mut out = format!(
        "target\n  {} @ {}\n  Zodchi {}",
        label(&target["repo"]),
        target["head"].as_str().unwrap_or("no commits"),
        label(&build["version"])
    );
    if let Some(commit) = build["devSourceCommit"].as_str() {
        let _ = write!(out, " (DEV {commit})");
    }
    let _ = writeln!(out, "  |  {}", argv(&target["buildDetails"]));
    let _ = writeln!(
        out,
        "\nroutes\n  {}\n  {}",
        argv(&routes["catalog"]),
        argv(&routes["workflowHelp"])
    );
    for route in routes["workflows"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "  {} [{}]  {}",
            label(&route["name"]),
            label(&route["domain"]),
            label(&route["purpose"])
        );
        if let Some(cmd) = route.get("command") {
            let _ = writeln!(out, "    {}", argv(cmd));
        }
    }
    for control in routes["controls"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "  {}  |  {}",
            argv(&control["command"]),
            label(&control["purpose"])
        );
    }
    let _ = writeln!(out, "\nproject");
    for (key, name) in [
        ("enabledDomains", "Enabled"),
        ("disabledDomains", "Disabled"),
    ] {
        let names: Vec<_> = project[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let _ = writeln!(
            out,
            "  {name} domains  {}",
            if names.is_empty() {
                "none".into()
            } else {
                names.join(", ")
            }
        );
    }
    for setting in project["settingsAtHead"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "  {}  {}",
            label(&setting["path"]),
            label(&setting["state"])
        );
    }
    for key in ["verificationPolicy", "scopePolicy", "rolePolicy"] {
        let _ = writeln!(out, "  {}", label(&project[key]));
    }
    let _ = writeln!(out, "\nsupervise");
    for key in ["dryRun", "detach", "status", "wait", "handoff"] {
        if !supervise[key].is_null() {
            let _ = writeln!(out, "  {}", argv(&supervise[key]));
        }
    }
    let _ = writeln!(
        out,
        "  {}\n  {}",
        label(&supervise["startPolicy"]),
        label(&supervise["cursorPolicy"])
    );
    let _ = writeln!(out, "\nrecover");
    for key in [
        "reply",
        "reviewGapReply",
        "scopeReply",
        "resume",
        "rerun",
        "waveResume",
    ] {
        let _ = writeln!(out, "  {}", argv(&recover[key]));
    }
    let _ = writeln!(out, "  {}\n\nwork", label(&recover["policy"]));
    for key in ["runs", "attention"] {
        let section = &guide["work"][key];
        let _ = write!(out, "  {}", argv(&section["command"]));
        match section["items"].as_array() {
            None => {
                let _ = writeln!(out, "  ({})", label(&section["state"]));
            }
            Some(items) => {
                let _ = writeln!(
                    out,
                    "  ({} {})",
                    items.len(),
                    if key == "runs" {
                        "open"
                    } else {
                        "need attention"
                    }
                );
                for item in items.iter().take(5) {
                    let _ = writeln!(
                        out,
                        "    {}  {}  {}",
                        label(&item["runId"]),
                        label(&item["workflow"]),
                        label(&item["state"])
                    );
                }
            }
        }
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_rejects_missing_duplicate_and_unrelated_flags() {
        for args in [
            &[][..],
            &["--repo"],
            &["--repo", ""],
            &["--repo", "--json"],
            &["--repo", ".", "--repo", "."],
            &["--repo", ".", "--json", "--json"],
            &["--repo", ".", "--detach"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
        let (path, json) = parse(&["--json", "--repo", "folder with spaces"]).unwrap();
        assert_eq!(path, Path::new("folder with spaces"));
        assert!(json);
        assert!(!crate::starts_run(&[
            "guide".into(),
            "--args".into(),
            "file.json".into()
        ]));
    }

    #[test]
    fn work_projects_only_run_identity_and_state() {
        let row = json!({ "runId": "example", "workflow": "code-package", "status": "waiting",
            "kind": "waiting", "question": "private words", "label": "secret", "repo": "/private/path" });
        let expected =
            json!({ "runId": "example", "workflow": "code-package", "state": "waiting" });
        assert_eq!(work_item("runs", &row), Some(expected.clone()));
        assert_eq!(work_item("attention", &row), Some(expected));
        assert!(work_item("runs", &json!({ "runId": "example", "status": "finished" })).is_none());
    }
}
