//! Durable wave inputs. Package launches must use these pinned bytes on every resume.

use super::plan::{Node, Plan};
use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_core::util::{sha256_hex, GatewayError, Result};
use zodchi_flow_engine::{git::Git, journal::Journal};

// Keep the validated graph alongside the original bytes. Reconciliation must not
// re-read an edited plan or args file to decide which nodes may be launched.
fn graph(plan: &Plan) -> Value {
    json!({
        "label": plan.label, "repo": plan.repo, "maxParallel": plan.max_parallel,
        "check": plan.check, "derived": plan.derived, "layers": plan.layers,
        "packages": plan.packages.iter().map(|node| json!({
            "id": node.id, "argsPath": node.args, "after": node.after,
            "files": node.files, "args": node.isolated_args,
        })).collect::<Vec<_>>(),
    })
}

/// Restore the validated graph without consulting any mutable input files.
pub fn restore(frozen: &Value) -> Result<Plan> {
    fn text(value: &Value, name: &str) -> Result<String> {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| GatewayError(format!("Invalid frozen wave field {name}")))
    }
    fn strings(value: &Value, name: &str) -> Result<Vec<String>> {
        let items = value
            .get(name)
            .and_then(Value::as_array)
            .ok_or_else(|| GatewayError(format!("Invalid frozen wave field {name}")))?;
        items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| GatewayError(format!("Invalid frozen wave field {name}")))
            })
            .collect()
    }
    let value = &frozen["graph"];
    let packages = value
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| GatewayError("Invalid frozen wave packages".into()))?;
    let packages = packages
        .iter()
        .map(|node| {
            Ok(Node {
                id: text(node, "id")?,
                args: text(node, "argsPath")?.into(),
                after: strings(node, "after")?,
                files: strings(node, "files")?,
                isolated_args: node
                    .get("args")
                    .filter(|args| args.is_object())
                    .cloned()
                    .ok_or_else(|| GatewayError("Invalid frozen wave args".into()))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let layers = value
        .get("layers")
        .and_then(Value::as_array)
        .ok_or_else(|| GatewayError("Invalid frozen wave layers".into()))?
        .iter()
        .map(|layer| strings(&json!({"layer": layer}), "layer"))
        .collect::<Result<Vec<_>>>()?;
    let plan = Plan {
        label: text(value, "label")?,
        repo: text(value, "repo")?,
        max_parallel: value
            .get("maxParallel")
            .and_then(Value::as_u64)
            .filter(|n| (1..=8).contains(n))
            .ok_or_else(|| GatewayError("Invalid frozen wave parallelism".into()))?
            as usize,
        check: strings(value, "check")?,
        derived: strings(value, "derived")?,
        layers,
        packages,
    };
    // derive() assumes each layer names a node once and follows its dependencies.
    // Reject a corrupt snapshot instead of panicking or launching an unsafe graph.
    let mut seen = std::collections::HashSet::new();
    if !(1..=8).contains(&plan.max_parallel) {
        return Err(GatewayError("Invalid frozen wave parallelism".into()));
    }
    for layer in &plan.layers {
        let mut in_layer = std::collections::HashSet::new();
        for id in layer {
            let matches: Vec<_> = plan.packages.iter().filter(|node| &node.id == id).collect();
            if matches.len() != 1
                || seen.contains(id)
                || !in_layer.insert(id)
                || !matches[0].after.iter().all(|dep| seen.contains(dep))
            {
                return Err(GatewayError("Invalid frozen wave graph".into()));
            }
        }
        seen.extend(layer.iter().cloned());
    }
    if seen.len() != plan.packages.len() {
        return Err(GatewayError("Invalid frozen wave graph".into()));
    }
    Ok(plan)
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map_err(|error| GatewayError(format!("Cannot read {}: {error}", path.display())))
}

/// Capture a fix package before recording an amend decision. The caller must
/// journal this value and use it on every subsequent reconciliation.
pub(crate) fn freeze_fix(path: &Path, repo: &str, expert: bool) -> Result<Value> {
    let raw = read(path)?;
    let mut value: Value = serde_json::from_str(&raw)
        .map_err(|error| GatewayError(format!("Cannot parse {}: {error}", path.display())))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| GatewayError(format!("{} is not an object", path.display())))?;
    object.insert("isolated".into(), Value::Bool(true));
    if expert {
        object.insert("kind".into(), json!("analysis"));
    }
    let parsed = super::plan::parse_args(&value).map_err(GatewayError)?;
    let expected = fs::canonicalize(repo)?;
    if fs::canonicalize(&parsed.repo)? != expected {
        return Err(GatewayError(
            "Fix package names a different repository".into(),
        ));
    }
    let brief = read(Path::new(&parsed.brief))?;
    if read(path)? != raw || read(Path::new(&parsed.brief))? != brief {
        return Err(GatewayError(
            "Fix package inputs changed during capture".into(),
        ));
    }
    Ok(
        json!({"argsPath": path, "argsText": raw, "argsSha256": sha256_hex(raw.as_bytes()),
        "args": value, "briefPath": parsed.brief, "briefSha256": sha256_hex(brief.as_bytes()), "brief": brief,
        "files": parsed.files}),
    )
}

/// Reconstruct amendments from journaled inputs, never from mutable files.
pub(crate) fn with_fixes(frozen: &Value, events: &[Value]) -> Result<Value> {
    let mut result = frozen.clone();
    for event in events.iter().filter(|e| e["kind"] == "wave-amend") {
        let node = event["node"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| GatewayError("Invalid amend node".into()))?;
        let fix = &event["fix"];
        let brief = fix["brief"]
            .as_str()
            .ok_or_else(|| GatewayError("Invalid amend brief".into()))?;
        if fix["briefSha256"] != sha256_hex(brief.as_bytes()) {
            return Err(GatewayError("Amend brief digest mismatch".into()));
        }
        let mut package = fix.clone();
        package["id"] = json!(node);
        result["packages"]
            .as_array_mut()
            .ok_or_else(|| GatewayError("Invalid frozen packages".into()))?
            .push(package);
        let graph = &mut result["graph"];
        graph["packages"]
            .as_array_mut()
            .ok_or_else(|| GatewayError("Invalid frozen graph".into()))?
            .push(json!({
                "id": node, "argsPath": fix["argsPath"], "after": event["after"],
                "files": fix["files"], "args": fix["args"]
            }));
        graph["layers"]
            .as_array_mut()
            .ok_or_else(|| GatewayError("Invalid frozen layers".into()))?
            .push(json!([node]));
    }
    Ok(result)
}

/// Capture all inputs before a reconciler can launch a package.
pub fn freeze(path: &Path, plan: &Plan) -> Result<Value> {
    let text = read(path)?;
    let validated = super::plan::load(path).map_err(GatewayError)?;
    if graph(&validated) != graph(plan) || read(path)? != text {
        return Err(GatewayError(format!(
            "{} changed while the wave was being validated",
            path.display()
        )));
    }
    let git = Git::new(Path::new(&plan.repo));
    let base = git.run(&["rev-parse", "--verify", "HEAD"])?;
    super::plan::validate_inputs(plan, base.trim()).map_err(GatewayError)?;
    let branch = git.run(&["symbolic-ref", "--short", "HEAD"])?;
    let mut packages = Vec::new();
    for node in &plan.packages {
        let raw = read(&node.args)?;
        let mut current: Value = serde_json::from_str(&raw).map_err(|error| {
            GatewayError(format!("Cannot parse {}: {error}", node.args.display()))
        })?;
        let object = current
            .as_object_mut()
            .ok_or_else(|| GatewayError(format!("{} is not an object", node.args.display())))?;
        object.insert("isolated".into(), Value::Bool(true));
        if current != node.isolated_args {
            return Err(GatewayError(format!(
                "{} changed while the wave was being validated",
                node.args.display()
            )));
        }
        let parsed = super::plan::parse_args(&node.isolated_args).map_err(GatewayError)?;
        let brief = read(Path::new(&parsed.brief))?;
        packages.push(json!({
            "id": node.id, "argsPath": node.args, "argsText": raw,
            "argsSha256": sha256_hex(raw.as_bytes()), "args": node.isolated_args,
            "briefPath": parsed.brief, "briefSha256": sha256_hex(brief.as_bytes()), "brief": brief,
        }));
    }
    Ok(json!({
        "planPath": path, "planSha256": sha256_hex(text.as_bytes()), "plan": text,
        "repo": plan.repo, "targetBranch": branch.trim(), "baseCommit": base.trim(), "graph": graph(plan),
        "packages": packages,
    }))
}

/// Create the wave in the same journal store and under the same lock protocol as packages.
pub fn create(home: &Path, id: &str, frozen: Value) -> Result<Journal> {
    Journal::create(
        home,
        id,
        &json!({ "workflow": "wave", "version": 1, "inputs": frozen }),
    )
}

/// A short label key: `w<last 6 of the wave id>-<name>-<suffix>-<8 hex of the full key>`,
/// at most 40 characters of the label alphabet. The name is cut to fit.
pub(crate) fn short_label(wave: &str, name: &str, suffix: &str, key: &Value) -> String {
    let clean = |text: &str| -> String {
        text.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
                    b as char
                } else {
                    '-'
                }
            })
            .collect()
    };
    let wave = clean(wave);
    let tail = &wave[wave.len().saturating_sub(6)..];
    let digest = sha256_hex(key.to_string().as_bytes());
    let end = format!("-{suffix}-{}", &digest[..8]);
    let room = 40usize
        .saturating_sub(1 + tail.len() + 1 + end.len())
        .min(20);
    let name: String = clean(name).chars().take(room).collect();
    format!("w{tail}-{name}{end}")
}

/// The package label is a lookup key that keeps the node readable, not the
/// authoritative identity. The intent stores the entire tuple as well.
pub fn launch_label(wave: &str, node: &str, attempt: u32) -> String {
    short_label(
        wave,
        node,
        &format!("a{attempt}"),
        &json!([wave, node, attempt]),
    )
}

/// Call under the wave lock before invoking the package launcher. Reuse the
/// recorded label after a crash, even if the label algorithm changes later.
/// The boolean is true only when this call wrote the intent. An existing
/// intent must be reconciled by lookup and must never launch another worker.
pub fn launch_intent(
    journal: &mut Journal,
    wave: &str,
    node: &str,
    attempt: u32,
    base: &str,
    deps: &Value,
) -> Result<(String, bool)> {
    if let Some(event) = journal
        .events()
        .iter()
        .find(|e| e["kind"] == "wave-launch-intent" && e["node"] == node && e["attempt"] == attempt)
    {
        if event["wave"] != wave {
            return Err(GatewayError(
                "Wave launch intent has a mismatched identity".into(),
            ));
        }
        return event["label"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| (s.to_owned(), false))
            .ok_or_else(|| GatewayError("Wave launch intent has no label".into()));
    }
    let label = launch_label(wave, node, attempt);
    journal.append(
        json!({"kind": "wave-launch-intent", "wave": wave, "node": node,
        "attempt": attempt, "label": label, "base": base, "deps": deps}),
    )?;
    Ok((label, true))
}

/// Find an already-created package after a reconciler died between launch and
/// recording its run id. Ambiguity or unreadable journals are unsafe: callers
/// must escalate rather than infer that another launch is permissible.
pub fn find_launch(home: &Path, label: &str) -> Result<Option<String>> {
    let dir = zodchi_flow_engine::journal::flows_dir(home);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut found = None;
    for entry in entries {
        let entry = entry?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if !zodchi_flow_engine::journal::is_run_id(&id) || !entry.file_type()?.is_dir() {
            continue;
        }
        let (_, run) = Journal::open(home, &id)?;
        if run["workflow"] == "code-package" && run["inputs"]["args"]["label"] == label {
            if found.is_some() {
                return Err(GatewayError(format!(
                    "Multiple package runs have wave launch label {label}"
                )));
            }
            found = Some(id);
        }
    }
    Ok(found)
}

/// Resolve an existing intent under the wave lock. `None` means the launch is
/// uncertain, not that it is safe to launch again. A matching package may
/// appear on a later tick after its creator finishes writing the journal.
pub fn reconcile_launch(
    home: &Path,
    journal: &mut Journal,
    wave: &str,
    node: &str,
    attempt: u32,
) -> Result<Option<String>> {
    let matching = |event: &&Value| {
        event["wave"] == wave && event["node"] == node && event["attempt"] == attempt
    };
    let intents: Vec<_> = journal
        .events()
        .iter()
        .filter(|e| e["kind"] == "wave-launch-intent")
        .filter(matching)
        .collect();
    if intents.len() != 1 {
        return Err(GatewayError(format!(
            "Expected one launch intent for {node} attempt {attempt}"
        )));
    }
    let label = intents[0]["label"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError("Wave launch intent has no label".into()))?
        .to_owned();
    let links: Vec<_> = journal
        .events()
        .iter()
        .filter(|e| e["kind"] == "wave-launch-run")
        .filter(matching)
        .collect();
    if links.len() > 1 {
        return Err(GatewayError(format!(
            "Multiple run links for {node} attempt {attempt}"
        )));
    }
    if let Some(link) = links.first() {
        let id = link["runId"]
            .as_str()
            .filter(|s| zodchi_flow_engine::journal::is_run_id(s))
            .ok_or_else(|| GatewayError("Invalid wave launch run id".into()))?;
        let (_, run) = Journal::open(home, id)?;
        if run["workflow"] != "code-package" || run["inputs"]["args"]["label"] != label {
            return Err(GatewayError(format!(
                "Wave launch link {id} does not match its intent"
            )));
        }
        return Ok(Some(id.to_owned()));
    }
    let found = find_launch(home, &label)?;
    if let Some(id) = &found {
        journal.append(
            json!({"kind": "wave-launch-run", "wave": wave, "node": node,
            "attempt": attempt, "runId": id}),
        )?;
    }
    Ok(found)
}

/// Prepare launch arguments from the snapshot, never from the original brief.
/// The caller holds the wave lock. Existing files must match the snapshot: a
/// resume must not silently replace bytes already handed to a package worker.
/// Every attempt names its base explicitly (`args.base`): the frozen base for a
/// root, the integration tip containing its dependencies otherwise. A rework
/// attempt's brief is the frozen brief followed by `rework`, written once per
/// attempt and verified on reuse.
pub fn launch_args(
    journal: &Journal,
    frozen: &Value,
    node: &str,
    label: &str,
    base: &str,
    attempt: u32,
    rework: Option<&str>,
) -> Result<Value> {
    let packages = frozen["packages"]
        .as_array()
        .ok_or_else(|| GatewayError("Invalid frozen wave packages".into()))?;
    let matches: Vec<_> = packages.iter().filter(|p| p["id"] == node).collect();
    if matches.len() != 1 {
        return Err(GatewayError(format!(
            "Invalid frozen inputs for node {node}"
        )));
    }
    // Use an index instead of an id as a path component, even for a corrupt journal.
    let index = packages.iter().position(|p| p["id"] == node).unwrap();
    let package = matches[0];
    let brief = package["brief"]
        .as_str()
        .ok_or_else(|| GatewayError("Invalid frozen brief".into()))?;
    if package["briefSha256"] != sha256_hex(brief.as_bytes()) {
        return Err(GatewayError(format!(
            "Frozen brief digest mismatch for node {node}"
        )));
    }
    let (name, text) = match rework {
        None => (format!("wave-inputs/{index}/brief.md"), brief.to_owned()),
        Some(extra) => (
            format!("wave-inputs/{index}/brief-a{attempt}.md"),
            format!("{}\n\n{extra}", brief.trim_end()),
        ),
    };
    let path = journal.file(&name);
    if path.exists() {
        journal.read_verified(&name, &json!(sha256_hex(text.as_bytes())))?;
    } else {
        journal.write_text(&name, &text)?;
    }
    let mut args = package["args"].clone();
    let object = args
        .as_object_mut()
        .ok_or_else(|| GatewayError("Invalid frozen arguments".into()))?;
    object.insert("brief".into(), json!(path));
    object.insert("label".into(), json!(label));
    object.insert("base".into(), json!(base));
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowances_survive_freeze_restore_launch_and_fix_capture() {
        let (dir, path, _) = super::super::plan::tests::input_fixture();
        let expected = json!(["claimed.txt:2"]);
        super::super::plan::tests::set_allowance(&dir, expected.clone());
        let plan = super::super::plan::load(&path).unwrap();
        let frozen = freeze(&path, &plan).unwrap();
        assert_eq!(
            restore(&frozen).unwrap().packages[0].isolated_args["allowInputLines"],
            expected
        );
        let fix = freeze_fix(&dir.join("args.json"), dir.to_str().unwrap(), false).unwrap();
        assert_eq!(fix["args"]["allowInputLines"], expected);
        let amended = with_fixes(
            &frozen,
            &[json!({"kind":"wave-amend", "node":"amend-1",
            "after":["one"], "fix":fix})],
        )
        .unwrap();
        assert_eq!(
            restore(&amended).unwrap().packages[1].isolated_args["allowInputLines"],
            expected
        );
        let home = dir.join("home");
        let journal = Journal::create(&home, "wave-inputs", &json!({"workflow":"wave"})).unwrap();
        for (attempt, rework) in [(1, None), (2, Some("Please correct the failure."))] {
            let args =
                launch_args(&journal, &frozen, "one", "label", "base", attempt, rework).unwrap();
            assert_eq!(args["allowInputLines"], expected);
            let args = launch_args(
                &journal, &amended, "amend-1", "label", "base", attempt, rework,
            )
            .unwrap();
            assert_eq!(args["allowInputLines"], expected);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn amendments_restore_frozen_graph_and_reject_tampered_brief() {
        let frozen = json!({"packages": [], "graph": {"label":"w", "repo":"repo", "maxParallel":1,
            "check":[], "derived":[], "layers":[], "packages":[]}});
        let mut event = json!({"kind":"wave-amend", "node":"amend-1", "after":[], "fix": {
            "argsPath":"fix.json", "args":{}, "files":["src"], "brief":"frozen", "briefSha256":sha256_hex(b"frozen")}});
        let restored = with_fixes(&frozen, &[event.clone()]).unwrap();
        let plan = restore(&restored).unwrap();
        assert_eq!(plan.layers, vec![vec!["amend-1"]]);
        assert_eq!(restored["packages"][0]["brief"], "frozen");
        event["fix"]["brief"] = json!("changed");
        assert!(with_fixes(&frozen, &[event]).is_err());
    }

    #[test]
    fn fix_inputs_are_frozen_and_foreign_repositories_refused() {
        let dir = std::env::temp_dir().join(format!(
            "wave-fix-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let brief = dir.join("brief.md");
        let args_path = dir.join("args.json");
        fs::write(&brief, "original").unwrap();
        fs::write(
            &args_path,
            json!({"label":"fix", "brief":brief, "repo":dir, "files":["src"]}).to_string(),
        )
        .unwrap();
        let snapshot = freeze_fix(&args_path, dir.to_str().unwrap(), false).unwrap();
        let expert = freeze_fix(&args_path, dir.to_str().unwrap(), true).unwrap();
        assert_eq!(expert["args"]["kind"], "analysis");
        assert_eq!(expert["args"]["isolated"], true);
        fs::write(&brief, "changed").unwrap();
        assert_eq!(snapshot["brief"], "original");
        assert_eq!(snapshot["args"]["isolated"], true);
        assert_eq!(snapshot["briefSha256"], sha256_hex(b"original"));
        assert!(freeze_fix(&args_path, std::env::temp_dir().to_str().unwrap(), false).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compact_launch_labels_are_stable_bounded_and_distinct() {
        let wave = "20261128-181615-5d00bc";
        let node = "a-very-long-node-name-with-common-prefix";
        let label = launch_label(wave, node, 1);
        assert!(label.len() <= 40);
        assert!(label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')));
        assert_eq!(label, launch_label(wave, node, 1));
        assert_ne!(label, launch_label(wave, node, 2));
        assert_ne!(
            label,
            launch_label(wave, "a-very-long-node-name-with-other-suffix", 1)
        );
        assert_ne!(launch_label("a-b", "c", 1), launch_label("a", "b-c", 1));
        // The node stays readable: w<last 6 of the wave>-<node, up to 20>-a<attempt>-<8 hex>.
        assert!(
            label.starts_with("w5d00bc-a-very-long-node-nam-a1-"),
            "{label}"
        );
        assert_eq!(
            launch_label(wave, "math", 2).len(),
            "w5d00bc-math-a2-".len() + 8
        );
        assert!(launch_label(wave, "math", 2).starts_with("w5d00bc-math-a2-"));
        assert!(launch_label(wave, "n", 12345).len() <= 40);
        let long = launch_label(wave, "abcdefghijklmnopqrstuvwxyz", 123);
        assert!(
            long.len() <= 40 && long.starts_with("w5d00bc-abcdefghijklmnopqr-a123-"),
            "{long}"
        );
    }

    #[test]
    fn restore_rejects_duplicate_node_in_same_layer() {
        let frozen = json!({"graph": {
            "label": "wave", "repo": "repo", "maxParallel": 2,
            "check": [], "derived": [], "layers": [["a", "a"]],
            "packages": [{"id": "a", "argsPath": "a.json", "after": [], "files": [], "args": {}}]
        }});
        assert!(restore(&frozen).is_err());
    }

    #[test]
    fn launch_lookup_refuses_ambiguous_labels() {
        let home = std::env::temp_dir().join(format!(
            "wave-lookup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let label = "wave-node-a1";
        assert_eq!(find_launch(&home, label).unwrap(), None);
        let run = json!({"workflow": "code-package", "inputs": {"args": {"label": label}}});
        let first = "20261128-181615-000001";
        Journal::create(&home, first, &run).unwrap();
        assert_eq!(find_launch(&home, label).unwrap().as_deref(), Some(first));
        Journal::create(&home, "20261128-181615-000002", &run).unwrap();
        assert!(find_launch(&home, label).is_err());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn reconcile_intent_links_existing_run_once() {
        let home = std::env::temp_dir().join(format!(
            "wave-reconcile-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000010";
        let id = "20261128-181615-000011";
        let mut journal = Journal::create(&home, wave, &json!({"workflow": "wave"})).unwrap();
        let (label, fresh) =
            launch_intent(&mut journal, wave, "node", 1, "base", &json!({})).unwrap();
        assert!(fresh);
        assert_eq!(
            reconcile_launch(&home, &mut journal, wave, "node", 1).unwrap(),
            None
        );
        assert!(
            !launch_intent(&mut journal, wave, "node", 1, "base", &json!({}))
                .unwrap()
                .1
        );
        Journal::create(
            &home,
            id,
            &json!({"workflow": "code-package", "inputs": {"args": {"label": label}}}),
        )
        .unwrap();
        assert_eq!(
            reconcile_launch(&home, &mut journal, wave, "node", 1)
                .unwrap()
                .as_deref(),
            Some(id)
        );
        assert_eq!(
            reconcile_launch(&home, &mut journal, wave, "node", 1)
                .unwrap()
                .as_deref(),
            Some(id)
        );
        assert_eq!(
            journal
                .events()
                .iter()
                .filter(|e| e["kind"] == "wave-launch-run")
                .count(),
            1
        );
        fs::remove_dir_all(home).unwrap();
    }
}
