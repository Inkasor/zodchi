use super::{
    ancestor, merge, object, parents, policy_entry, wrapper, GatewayError, Path, Result, DRIFT,
    POLICY, PROVENANCE,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use zodchi_core::util::fail;
use zodchi_flow_engine::{git::Git, verify::levels};

type PolicyEntry = (String, String, String);
type Registrations = BTreeMap<(String, String), BTreeSet<String>>;
type AreaIndex = BTreeMap<String, BTreeMap<String, Vec<usize>>>;

fn tree_with_entry(
    git: &Git,
    tree: &str,
    entry: Option<&PolicyEntry>,
    scratch: &Path,
) -> Result<String> {
    let index = scratch.join(format!("{:x}", rand::random::<u64>()));
    let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
    let zero = "0".repeat(tree.len());
    let row = match entry {
        Some((mode, _, blob)) => format!("{mode} {blob}\t{POLICY}\0"),
        None => format!("0 {zero}\t{POLICY}\0"),
    };
    let result = git
        .run_env(&["--no-replace-objects", "read-tree", tree], &env, None)
        .and_then(|_| {
            git.run_env(
                &["update-index", "-z", "--index-info"],
                &env,
                Some(row.as_bytes()),
            )
        })
        .and_then(|_| git.run_env(&["write-tree"], &env, None));
    let _ = std::fs::remove_file(index);
    let tree = result?.trim().to_owned();
    if policy_entry(git, &tree)?.as_ref() != entry {
        return fail("Cannot preserve policy entry.");
    }
    Ok(tree)
}

pub(super) fn stage(
    git: &Git,
    base: &str,
    candidate: &str,
    candidate_tree: &str,
    target: &str,
    scratch: &Path,
) -> Result<Option<(String, String)>> {
    if object(git, &format!("{candidate}^{{tree}}"))? != candidate_tree
        || (candidate != base && parents(git, candidate)?.as_slice() != [base])
    {
        return fail(PROVENANCE);
    }
    if policy_entry(git, base)? != policy_entry(git, candidate)? {
        return fail(DRIFT);
    }
    let mut current = target.to_owned();
    let mut red_parent = None;
    if !ancestor(git, base, target)? {
        let parent = parents(git, base)?;
        if parent.len() != 1 || !ancestor(git, &parent[0], target)? {
            return fail(PROVENANCE);
        }
        let parent_entry = policy_entry(git, &parent[0])?;
        let red = tree_with_entry(git, base, parent_entry.as_ref(), scratch)
            .map_err(|_| GatewayError(DRIFT.into()))?;
        let red_commit = wrapper(git, &red, &parent[0])?;
        let Some(tree) = merge(git, &parent[0], &current, &red_commit)? else {
            return Ok(None);
        };
        current = wrapper(git, &tree, &current)?;
        if policy_entry(git, base)? != parent_entry {
            red_parent = Some(parent[0].clone());
        }
    }
    let mut tree = if candidate == base {
        object(git, &format!("{current}^{{tree}}"))?
    } else {
        let Some(tree) = merge(git, base, &current, candidate)? else {
            return Ok(None);
        };
        tree
    };
    if policy_entry(git, &tree)? != policy_entry(git, target)? {
        return fail(DRIFT);
    }
    if let Some(parent) = red_parent {
        let Some(carried) = carry(git, &parent, base, candidate_tree, target, &tree, scratch)?
        else {
            return Ok(None);
        };
        tree = carried;
    }
    let target_tree = object(git, &format!("{target}^{{tree}}"))?;
    let commit = if tree == target_tree {
        target.to_owned()
    } else {
        wrapper(git, &tree, target)?
    };
    Ok(Some((commit, tree)))
}

fn changed_paths(
    git: &Git,
    before: &str,
    after: &str,
    adds_only: bool,
) -> Result<BTreeSet<String>> {
    let mut args = vec![
        "--no-replace-objects",
        "diff-tree",
        "-r",
        "-z",
        "--name-only",
        "--no-renames",
        "--ignore-submodules=none",
    ];
    if adds_only {
        args.push("--diff-filter=A");
    }
    args.extend([before, after, "--"]);
    let output = git.output(&args, &[], None)?;
    if !output.status.success() || (!output.stdout.is_empty() && output.stdout.last() != Some(&0)) {
        return fail(DRIFT);
    }
    let paths = std::str::from_utf8(&output.stdout).map_err(|_| GatewayError(DRIFT.into()))?;
    if paths.split_terminator('\0').any(str::is_empty) {
        return fail(DRIFT);
    }
    Ok(paths.split_terminator('\0').map(str::to_owned).collect())
}

fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn native_test(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("rust/crates/")?;
    let (package, rest) = rest.split_once("/tests/")?;
    let name = rest
        .strip_suffix("/main.rs")
        .or_else(|| rest.strip_suffix(".rs"))?;
    (identifier(package) && identifier(name)).then_some((package, name))
}

fn parse_registration(command: &str) -> Option<(&str, &str)> {
    let rest = command.strip_prefix("cargo test --manifest-path rust/Cargo.toml ")?;
    let rest = rest.strip_prefix("--profile check ").unwrap_or(rest);
    let rest = rest.strip_prefix("-p ")?;
    let (package, test) = rest.split_once(" --test ")?;
    (identifier(package) && identifier(test)).then_some((package, test))
}

fn registrations(config: &Value) -> Registrations {
    let mut result = Registrations::new();
    let mut add = |value: &Value| {
        if let Some((command, (package, test))) = value
            .as_str()
            .and_then(|command| parse_registration(command).map(|identity| (command, identity)))
        {
            result
                .entry((package.to_owned(), test.to_owned()))
                .or_default()
                .insert(command.to_owned());
        }
    };
    let levels = &config["levels"];
    if let Some(items) = levels["package"].as_array() {
        for item in items {
            add(item);
        }
    }
    if let Some(areas) = levels["integration"]["areas"].as_array() {
        for area in areas {
            if let Some(items) = area["commands"].as_array() {
                for item in items {
                    add(item);
                }
            }
        }
    }
    if let Some(items) = levels["integration"]["fallback"]["commands"].as_array() {
        for item in items {
            add(item);
        }
    }
    if let Some(items) = levels["preReview"]["always"].as_array() {
        for item in items {
            add(&item["cmd"]);
        }
    }
    if let Some(areas) = levels["preReview"]["areas"].as_object() {
        for items in areas.values().filter_map(Value::as_array) {
            for item in items {
                add(&item["cmd"]);
            }
        }
    }
    result
}

fn index_areas(config: &Value) -> AreaIndex {
    let mut index = AreaIndex::new();
    if let Some(areas) = config["levels"]["integration"]["areas"].as_array() {
        for (number, area) in areas.iter().enumerate() {
            if let (Some(packages), Some(paths)) =
                (area["cargo"].as_array(), area["paths"].as_array())
            {
                for package in packages.iter().filter_map(Value::as_str) {
                    for path in paths.iter().filter_map(Value::as_str) {
                        index
                            .entry(package.to_owned())
                            .or_default()
                            .entry(path.to_owned())
                            .or_default()
                            .push(number);
                    }
                }
            }
        }
    }
    index
}

fn area_for(index: &AreaIndex, package: &str, path: &str) -> Result<usize> {
    let mut matches: BTreeSet<&usize> = BTreeSet::new();
    if let Some(rules) = index.get(package) {
        if let Some(areas) = rules.get(path) {
            matches.extend(areas);
        }
        for (offset, _) in path.match_indices('/') {
            if let Some(areas) = rules.get(&path[..=offset]) {
                matches.extend(areas);
            }
        }
    }
    if matches.len() != 1 {
        return fail(DRIFT);
    }
    Ok(*matches
        .into_iter()
        .next()
        .ok_or_else(|| GatewayError(DRIFT.into()))?)
}

fn config(git: &Git, tree: &str) -> Result<(PolicyEntry, Value)> {
    let entry = policy_entry(git, tree)?.ok_or_else(|| GatewayError(DRIFT.into()))?;
    let value = levels::read_config(git, &entry.2).map_err(|_| GatewayError(DRIFT.into()))?;
    levels::Policy::parse(tree, tree, entry.2.clone(), &value["levels"])
        .map_err(|_| GatewayError(DRIFT.into()))?;
    Ok((entry, value))
}

fn carry(
    git: &Git,
    red_parent: &str,
    red_base: &str,
    candidate_tree: &str,
    target: &str,
    merged_tree: &str,
    scratch: &Path,
) -> Result<Option<String>> {
    let added = changed_paths(git, red_parent, red_base, true)?;
    let candidate_changes = changed_paths(git, red_base, candidate_tree, false)?;
    let reviewed = changed_paths(git, red_parent, candidate_tree, false)?;
    let merged_changes = changed_paths(git, candidate_tree, merged_tree, false)?;
    if reviewed
        .iter()
        .any(|path| path != POLICY && merged_changes.contains(path))
    {
        return Ok(None);
    }
    if !added.iter().any(|path| native_test(path).is_some()) {
        return Ok(Some(merged_tree.to_owned()));
    }
    let (_, red_config) = config(git, red_base)?;
    let red_registrations = registrations(&red_config);
    let (entry, mut target_config) = config(git, target)?;
    let target_registrations = registrations(&target_config);
    let index = index_areas(&target_config);
    let mut identities = BTreeSet::new();
    let mut additions = Vec::new();
    for path in &added {
        let Some((package, test)) = native_test(path) else {
            continue;
        };
        let identity = (package.to_owned(), test.to_owned());
        if !identities.insert(identity.clone()) || candidate_changes.contains(path) {
            return fail(DRIFT);
        }
        let commands = red_registrations
            .get(&identity)
            .ok_or_else(|| GatewayError(DRIFT.into()))?;
        if commands.len() != 1 {
            return fail(DRIFT);
        }
        let command = commands
            .iter()
            .next()
            .ok_or_else(|| GatewayError(DRIFT.into()))?;
        if let Some(existing) = target_registrations.get(&identity) {
            if existing.len() != 1 || !existing.contains(command) {
                return Ok(None);
            }
            continue;
        }
        let area = area_for(&index, package, path)?;
        additions.push((area, command.clone()));
    }
    if additions.is_empty() {
        return Ok(Some(merged_tree.to_owned()));
    }
    for (area, command) in additions {
        target_config["levels"]["integration"]["areas"][area]["commands"]
            .as_array_mut()
            .ok_or_else(|| GatewayError(DRIFT.into()))?
            .push(Value::String(command));
    }
    levels::Policy::parse(target, target, entry.2.clone(), &target_config["levels"])
        .map_err(|_| GatewayError(DRIFT.into()))?;
    let bytes =
        serde_json::to_vec_pretty(&target_config).map_err(|_| GatewayError(DRIFT.into()))?;
    let blob = git.run_env(
        &["hash-object", "-t", "blob", "-w", "--stdin"],
        &[],
        Some(&bytes),
    )?;
    let amended = (entry.0, entry.1, blob.trim().to_owned());
    Ok(Some(tree_with_entry(
        git,
        merged_tree,
        Some(&amended),
        scratch,
    )?))
}

pub(super) fn added_commands(git: &Git, target: &str, tree: &str) -> Result<Vec<String>> {
    if policy_entry(git, target)? == policy_entry(git, tree)? {
        return Ok(Vec::new());
    }
    let (original_entry, original) = config(git, target)?;
    let (staged_entry, mut staged) = config(git, tree)?;
    if original_entry.0 != staged_entry.0 {
        return fail(DRIFT);
    }
    let existing = registrations(&original);
    let original_areas = original["levels"]["integration"]["areas"]
        .as_array()
        .ok_or_else(|| GatewayError(DRIFT.into()))?;
    let staged_areas = staged["levels"]["integration"]["areas"]
        .as_array_mut()
        .ok_or_else(|| GatewayError(DRIFT.into()))?;
    if original_areas.len() != staged_areas.len() {
        return fail(DRIFT);
    }
    let mut additions = Vec::new();
    let mut seen = BTreeSet::new();
    for (old, new) in original_areas.iter().zip(staged_areas.iter_mut()) {
        let old_commands = old["commands"]
            .as_array()
            .ok_or_else(|| GatewayError(DRIFT.into()))?;
        let commands = new["commands"]
            .as_array_mut()
            .ok_or_else(|| GatewayError(DRIFT.into()))?;
        if !commands.starts_with(old_commands) {
            return fail(DRIFT);
        }
        for value in &commands[old_commands.len()..] {
            let command = value.as_str().ok_or_else(|| GatewayError(DRIFT.into()))?;
            let (package, test) =
                parse_registration(command).ok_or_else(|| GatewayError(DRIFT.into()))?;
            let identity = (package.to_owned(), test.to_owned());
            if existing.contains_key(&identity) || !seen.insert(identity) {
                return fail(DRIFT);
            }
            additions.push(command.to_owned());
        }
        commands.truncate(old_commands.len());
    }
    if staged != original {
        return fail(DRIFT);
    }
    Ok(additions)
}
