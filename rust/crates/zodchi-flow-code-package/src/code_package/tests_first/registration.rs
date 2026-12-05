use super::*;

pub(super) fn validate_target(git: &Git, entries: &ParentEntries, frozen: &Value) -> Result<()> {
    let target = &frozen["target"];
    object(target, &["kind", "manifest", "package", "name"])?;
    let manifest = string(&target["manifest"])?;
    let package = string(&target["package"])?;
    let name = string(&target["name"])?;
    if !safe_path(manifest)
        || manifest.starts_with('-')
        || !(manifest == "Cargo.toml" || manifest.ends_with("/Cargo.toml"))
        || package.len() > 128
        || !package
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        || !package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || !name
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return fail(INVALID);
    }
    let integration = match target["kind"].as_str() {
        Some("integration") => {
            let directory = manifest.strip_suffix("Cargo.toml").unwrap();
            if frozen["path"].as_str() != Some(format!("{directory}tests/{name}.rs").as_str()) {
                return fail(INVALID);
            }
            true
        }
        Some("inline") if identifier(name) => false,
        _ => return fail(INVALID),
    };
    let (mode, blob) = entries.get(manifest).ok_or_else(invalid)?;
    if mode != "100644" && mode != "100755" {
        return fail(INVALID);
    }
    let text = git_bytes(git, &["--no-replace-objects", "cat-file", "blob", blob])?;
    let text = std::str::from_utf8(&text).map_err(|_| invalid())?;
    args::validate_preparation_cargo_manifest(text, package, name, integration)?;
    Ok(())
}

pub(super) fn registered_policy(
    request: &Preparation<'_>,
    manifest: &Value,
    entries: &ParentEntries,
) -> Result<Option<String>> {
    let mut policy_entries = Vec::new();
    let mut found = false;
    for registration in array(&manifest["registrations"])? {
        if registration["kind"] == "policy" {
            if registration["path"] != zodchi_flow_engine::verify::CONFIG {
                return fail(INVALID);
            }
            found = true;
            policy_entries.extend(array(&registration["entries"])?);
        }
    }
    if !found {
        return Ok(None);
    }
    let (_, blob) = entries
        .get(zodchi_flow_engine::verify::CONFIG)
        .ok_or_else(|| GatewayError(PRIOR.into()))?;
    let bytes = git_bytes(
        request.git,
        &["--no-replace-objects", "cat-file", "blob", blob],
    )?;
    let mut config: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let mut loops = BTreeSet::new();
    let mut additions: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
    for entry in policy_entries {
        object(entry, &["area", "loopId", "test"])?;
        let area = string(&entry["area"])?;
        let loop_id = string(&entry["loopId"])?;
        let test = string(&entry["test"])?;
        if !loops.insert((area.to_string(), loop_id.to_string())) {
            return fail(INVALID);
        }
        let frozen: Vec<_> = array(&manifest["frozen"])?
            .iter()
            .filter(|frozen| frozen["path"] == test)
            .collect();
        if frozen.len() != 1 {
            return fail(INVALID);
        }
        let target = &frozen[0]["target"];
        let name = string(&target["name"])?;
        let package = string(&target["package"])?;
        let cargo_manifest = string(&target["manifest"])?;
        let areas = config["levels"]["integration"]["areas"]
            .as_array()
            .ok_or_else(invalid)?;
        let matches: Vec<_> = areas
            .iter()
            .enumerate()
            .filter(|(_, value)| {
                value["paths"]
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(|path| path.as_str() == Some(area)))
            })
            .map(|(index, _)| index)
            .collect();
        if matches.len() != 1 {
            return fail(INVALID);
        }
        let area_index = matches[0];
        let commands = areas[area_index]["commands"]
            .as_array()
            .ok_or_else(invalid)?;
        let full_matches: Vec<_> = commands
            .iter()
            .enumerate()
            .filter(|(_, value)| {
                value.as_str().is_some_and(|command| {
                    args::preparation_cargo_command(command, cargo_manifest, package, true)
                })
            })
            .map(|(index, _)| index)
            .collect();
        if full_matches.len() != 1 {
            return fail(INVALID);
        }
        if target["kind"] == "integration"
            && string(&commands[full_matches[0]])?
                .split(' ')
                .collect::<Vec<_>>()
                .windows(2)
                .any(|pair| pair[0] == "--test" && pair[1].eq_ignore_ascii_case(name))
        {
            return fail(INVALID);
        }
        if target["kind"] == "inline" {
            let full = string(&commands[full_matches[0]])?;
            let words: Vec<_> = full.split(' ').collect();
            let explicit_lib = words
                .iter()
                .any(|word| matches!(*word, "--lib" | "--all-targets" | "--tests"));
            let other_targets = words
                .iter()
                .any(|word| matches!(*word, "--test" | "--tests"));
            if !explicit_lib && other_targets {
                return fail(INVALID);
            }
        }
        let loop_rows = config
            .get_mut("levels")
            .and_then(|value| value.get_mut("preReview"))
            .and_then(|value| value.get_mut("areas"))
            .and_then(|value| value.get_mut(area))
            .and_then(Value::as_array_mut)
            .ok_or_else(invalid)?;
        let selected: Vec<_> = loop_rows
            .iter_mut()
            .filter(|row| row["id"] == loop_id)
            .collect();
        if selected.len() != 1 {
            return fail(INVALID);
        }
        let row = selected.into_iter().next().unwrap();
        let command = string(&row["cmd"])?;
        if !args::preparation_cargo_command(command, cargo_manifest, package, false) {
            return fail(INVALID);
        }
        if target["kind"] == "inline" && !command.split(' ').any(|word| word == "--lib") {
            return fail(INVALID);
        }
        if target["kind"] == "integration" {
            let narrow = command
                .split(' ')
                .filter(|word| !matches!(*word, "--lib" | "--tests" | "--all-targets"))
                .chain(["--test", name])
                .collect::<Vec<_>>()
                .join(" ");
            row["cmd"] = json!(narrow);
            let full = string(
                &config["levels"]["integration"]["areas"][area_index]["commands"][full_matches[0]],
            )?;
            let words: Vec<_> = full.split(' ').collect();
            if !words
                .iter()
                .any(|word| matches!(*word, "--tests" | "--all-targets"))
                && words.iter().any(|word| matches!(*word, "--lib" | "--test"))
            {
                let targets = additions.entry((area_index, full_matches[0])).or_default();
                if targets
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(name))
                {
                    return fail(INVALID);
                }
                targets.push(name.to_string());
            }
        }
    }
    for ((area, command), targets) in additions {
        let value = &mut config["levels"]["integration"]["areas"][area]["commands"][command];
        let mut text = string(value)?.to_string();
        for target in targets {
            text.push_str(" --test ");
            text.push_str(&target);
        }
        *value = json!(text);
    }
    Policy::parse(
        request.parent,
        request.parent,
        blob.clone(),
        &config["levels"],
    )?;
    Ok(Some(
        serde_json::to_string_pretty(&config).map_err(|_| invalid())? + "\n",
    ))
}

pub(super) fn inline_registrations(
    request: &Preparation<'_>,
    manifest: &Value,
    claims: &[String],
    entries: &ParentEntries,
    overlay: &mut Overlay,
) -> Result<()> {
    let mut groups: BTreeMap<&str, (&str, Vec<&Value>)> = BTreeMap::new();
    let mut tests = BTreeSet::new();
    for registration in array(&manifest["registrations"])? {
        if registration["kind"] != "inline" {
            continue;
        }
        let path = string(&registration["path"])?;
        if !claims.iter().any(|claim| claim == path)
            || groups
                .keys()
                .any(|existing| existing.to_lowercase() == path.to_lowercase() && *existing != path)
        {
            return fail(UNSAFE_PATH);
        }
        let prior = string(&registration["prior"])?;
        if prior == "absent" {
            return fail(PRIOR);
        }
        let group = groups.entry(path).or_insert((prior, Vec::new()));
        if group.0 != prior {
            return fail(PRIOR);
        }
        group.1.extend(array(&registration["entries"])?);
    }
    for (path, (prior, group)) in groups {
        let original = git_bytes(
            request.git,
            &["--no-replace-objects", "cat-file", "blob", prior],
        )?;
        let source = std::str::from_utf8(&original).map_err(|_| invalid())?;
        let mut insertions = Vec::new();
        for entry in group {
            object(entry, &["anchor", "module", "test"])?;
            let anchor = string(&entry["anchor"])?;
            let module = string(&entry["module"])?;
            let test = string(&entry["test"])?;
            let frozen = array(&manifest["frozen"])?
                .iter()
                .find(|frozen| frozen["path"] == test && frozen["target"]["kind"] == "inline")
                .ok_or_else(invalid)?;
            let cargo_manifest = string(&frozen["target"]["manifest"])?;
            let directory = cargo_manifest
                .strip_suffix("Cargo.toml")
                .ok_or_else(invalid)?;
            if path != format!("{directory}src/lib.rs") {
                return fail(INVALID);
            }
            if !identifier(module) || !tests.insert(test.to_string()) {
                return fail(INVALID);
            }
            let parent = path.strip_suffix(".rs").ok_or_else(invalid)?;
            let child = if matches!(parent, "mod" | "lib" | "main")
                || parent.ends_with("/mod")
                || parent.ends_with("/lib")
                || parent.ends_with("/main")
            {
                let directory = parent.rsplit_once('/').map_or("", |(dir, _)| dir);
                format!("{directory}/{module}.rs")
            } else {
                format!("{parent}/{module}.rs")
            };
            if test != child.trim_start_matches('/')
                || !array(&manifest["frozen"])?.iter().any(|frozen| {
                    frozen["path"] == test
                        && frozen["target"]["kind"] == "inline"
                        && frozen["target"]["name"] == module
                })
            {
                return fail(INVALID);
            }
            let matches: Vec<_> = source
                .match_indices(anchor)
                .filter(|(offset, _)| {
                    let rest = &source[*offset + anchor.len()..];
                    (*offset == 0 || source.as_bytes().get(offset - 1) == Some(&b'\n'))
                        && (anchor.ends_with('\n')
                            || rest.is_empty()
                            || rest.starts_with('\n')
                            || rest.starts_with("\r\n"))
                })
                .map(|(offset, _)| offset)
                .collect();
            if matches.len() != 1
                || !args::preparation_item_anchor(source, matches[0], anchor, module)
            {
                return fail(INVALID);
            }
            let newline = if anchor.ends_with('\n') { "" } else { "\n" };
            insertions.push((
                matches[0] + anchor.len(),
                format!("{newline}#[cfg(test)]\nmod {module};\n"),
            ));
        }
        insertions.sort_by_key(|(offset, _)| *offset);
        let mut updated = source.to_string();
        for (offset, addition) in insertions.into_iter().rev() {
            updated.insert_str(offset, &addition);
        }
        if !entries.contains_key(path)
            || overlay
                .insert(path.to_string(), updated.into_bytes())
                .is_some()
        {
            return fail(UNSAFE_PATH);
        }
    }
    for frozen in array(&manifest["frozen"])? {
        if frozen["target"]["kind"] == "inline" && !tests.contains(string(&frozen["path"])?) {
            return fail(INVALID);
        }
    }
    Ok(())
}
