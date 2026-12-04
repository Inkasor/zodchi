use super::*;

const MANIFEST: &str = "scripts/e2e/oracle/manifest.json";
const LAUNCH: &str = "node scripts/e2e.mjs --cargo-profile check";

fn scenario_id(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn doc(path: &str) -> bool {
    if path.starts_with("docs/")
        || matches!(path, "rust/README.md" | "scripts/e2e/scenarios/README.md")
    {
        return true;
    }
    path.ends_with(".md")
        && ![
            ".agents/",
            ".claude/",
            ".github/",
            ".zodchi/",
            "install/",
            "plugins/",
            "roles/",
            "rust/",
            "scripts/",
            "skills/",
            "workflows/",
        ]
        .iter()
        .any(|p| path.starts_with(p))
}

fn shared(path: &str) -> bool {
    [
        "rust/crates/zodchi-cli/",
        "rust/crates/zodchi-core/",
        "rust/crates/zodchi-flow/",
        "rust/crates/zodchi-flow-engine/",
        "rust/crates/zodchi-server/",
        "rust/crates/zodchi-e2e/",
        "scripts/e2e/",
    ]
    .iter()
    .any(|p| path.starts_with(p))
        || matches!(
            path,
            "rust/Cargo.toml"
                | "rust/Cargo.lock"
                | "scripts/e2e.mjs"
                | "scripts/ci-select.mjs"
                | ".github/workflows/ci.yml"
        )
}

fn cargo_command(words: &[&str], verb: &str) -> bool {
    matches!(words.first(), Some(&"cargo" | &"cargo.exe")) && words.get(1) == Some(&verb)
}

fn has_package_option(words: &[&str]) -> bool {
    words.iter().any(|word| {
        *word == "-p"
            || *word == "--package"
            || word.starts_with("--package=")
            || (word.starts_with("-p") && word.len() > 2)
    })
}

impl Policy {
    /// Pinned in the integration receipt so older wave and draft plans replay as written.
    pub const AFFECTED_MODE: &'static str = "dependents-v2";

    pub fn round_package_commands(commands: &[String], plan: &Value) -> (Vec<String>, Vec<Value>) {
        let (mut selected, mut skipped) = plan.get("affectedPackages").map_or_else(
            || (commands.to_vec(), Vec::new()),
            |affected| Self::narrow_cargo_commands(commands, affected),
        );
        if plan["draftMode"] == "narrow-v1" {
            selected.retain(|command| {
                let keep = Self::draft_command(command, plan, false);
                if !keep {
                    skipped.push(json!({"command": command, "status": "skipped", "reason": "deferred until round checks"}));
                }
                keep
            });
        }
        (selected, skipped)
    }

    pub fn draft_command(command: &str, plan: &Value, named: bool) -> bool {
        let words: Vec<_> = command.split_whitespace().collect();
        if cargo_command(&words, "clippy") {
            return true;
        }
        if cargo_command(&words, "test") {
            if plan["affectedPackages"]["metadataFallback"] == true
                && (named || words.contains(&"--test"))
            {
                return true;
            }
            if !has_package_option(&words) {
                return false;
            }
            let own: Vec<_> = if plan["affectedPackages"]["metadataFallback"] == true
                && plan["affectedMode"] == Self::AFFECTED_MODE
            {
                plan["cargo"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect()
            } else {
                plan["affectedPackages"]["reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|reason| reason.get("path").is_some())
                    .filter_map(|reason| reason["package"].as_str())
                    .collect()
            };
            let affected = json!({"packages": own, "wholeWorkspace": false});
            return !Self::narrow_cargo_commands(&[command.to_owned()], &affected)
                .0
                .is_empty();
        }
        named || words.contains(&"--test")
    }
    /// Compute the workspace reverse-dependency closure from Cargo's offline metadata.
    /// Paths are relative to the repository containing `checkout`.
    pub fn affected_packages(
        metadata: &Value,
        checkout: &std::path::Path,
        paths: &[&str],
    ) -> Result<Value> {
        let members = metadata["workspace_members"]
            .as_array()
            .ok_or_else(|| GatewayError("Cargo metadata has no workspace members.".into()))?;
        let packages = metadata["packages"]
            .as_array()
            .ok_or_else(|| GatewayError("Cargo metadata has no packages.".into()))?;
        let nodes = metadata["resolve"]["nodes"]
            .as_array()
            .ok_or_else(|| GatewayError("Cargo metadata has no resolved dependencies.".into()))?;
        let ids: BTreeSet<&str> = members.iter().filter_map(Value::as_str).collect();
        let mut workspace = BTreeMap::new();
        let mut external_targets = BTreeSet::new();
        for package in packages {
            let Some(id) = package["id"].as_str().filter(|id| ids.contains(id)) else {
                continue;
            };
            let name = package["name"]
                .as_str()
                .ok_or_else(|| GatewayError("Cargo package has no name.".into()))?;
            let manifest = package["manifest_path"]
                .as_str()
                .ok_or_else(|| GatewayError("Cargo package has no manifest path.".into()))?;
            let dir = std::path::Path::new(manifest)
                .parent()
                .and_then(|p| p.strip_prefix(checkout).ok())
                .ok_or_else(|| GatewayError("Cargo package is outside the checkout.".into()))?;
            for target in package["targets"].as_array().into_iter().flatten() {
                if let Some(path) = target["src_path"]
                    .as_str()
                    .and_then(|p| std::path::Path::new(p).strip_prefix(checkout).ok())
                {
                    if !path.starts_with(dir) {
                        external_targets.insert(path.to_path_buf());
                    }
                }
            }
            workspace.insert(id.to_owned(), (name.to_owned(), dir.to_path_buf()));
        }
        if workspace.len() != ids.len() {
            return fail("Cargo metadata omits a workspace package.");
        }
        let mut selected = BTreeSet::new();
        let mut reasons = Vec::new();
        let mut fallback = false;
        for path in paths {
            let relative = std::path::Path::new(path);
            let owner = workspace
                .iter()
                .filter(|(_, (_, dir))| relative.starts_with(dir))
                .max_by_key(|(_, (_, dir))| dir.components().count());
            let root_input = matches!(
                *path,
                "Cargo.toml"
                    | "Cargo.lock"
                    | "rust/Cargo.toml"
                    | "rust/Cargo.lock"
                    | "rust-toolchain"
                    | "rust-toolchain.toml"
                    | "rust/rust-toolchain"
                    | "rust/rust-toolchain.toml"
            ) || path.contains(".cargo/config");
            let unmapped_build = external_targets.contains(relative)
                || (owner.is_none()
                    && (path.ends_with("build.rs")
                        || path.ends_with("/Cargo.toml")
                        || path.ends_with("/Cargo.lock")));
            if root_input || unmapped_build {
                fallback = true;
                reasons.push(json!({"path": path, "reason": "unmapped build input"}));
            } else if let Some((id, (name, _))) = owner {
                selected.insert(id.clone());
                reasons.push(json!({"path": path, "package": name}));
            }
        }
        if fallback {
            selected.extend(workspace.keys().cloned());
        } else {
            // A workspace consumer may depend on the changed member through a
            // nonmember path dependency. Walk the resolved graph before projecting
            // the closure back onto workspace members.
            let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for node in nodes {
                let id = node["id"]
                    .as_str()
                    .ok_or_else(|| GatewayError("Cargo resolve node has no id.".into()))?;
                let deps = node["deps"].as_array().ok_or_else(|| {
                    GatewayError("Cargo resolve node has no dependencies.".into())
                })?;
                for dep in deps {
                    let package = dep["pkg"]
                        .as_str()
                        .ok_or_else(|| GatewayError("Cargo dependency has no package.".into()))?;
                    dependents.entry(package).or_default().push(id);
                }
            }
            let names: BTreeMap<_, _> = packages
                .iter()
                .filter_map(|package| Some((package["id"].as_str()?, package["name"].as_str()?)))
                .collect();
            let mut pending: std::collections::VecDeque<_> = selected.iter().cloned().collect();
            while let Some(dependency) = pending.pop_front() {
                for &id in dependents.get(dependency.as_str()).into_iter().flatten() {
                    if selected.insert(id.to_owned()) {
                        if let Some((name, _)) = workspace.get(id) {
                            let source = names.get(dependency.as_str()).ok_or_else(|| {
                                GatewayError("Cargo dependency has no name.".into())
                            })?;
                            reasons.push(json!({"package": name, "dependsOn": source}));
                        }
                        pending.push_back(id.to_owned());
                    }
                }
            }
        }
        let names: BTreeSet<_> = selected
            .iter()
            .filter_map(|id| workspace.get(id).map(|(name, _)| name))
            .collect();
        Ok(json!({"packages": names, "wholeWorkspace": fallback, "reasons": reasons}))
    }

    /// Narrow literal Cargo commands and retain an explicit receipt for omitted tests.
    pub fn narrow_cargo_commands(
        commands: &[String],
        affected: &Value,
    ) -> (Vec<String>, Vec<Value>) {
        if affected["wholeWorkspace"] == true {
            return (commands.to_vec(), Vec::new());
        }
        let packages: BTreeSet<&str> = affected["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mut selected = Vec::new();
        let mut skipped = Vec::new();
        for command in commands {
            let words: Vec<_> = command.split_whitespace().collect();
            if cargo_command(&words, "test") {
                let args: Vec<_> = words
                    .iter()
                    .copied()
                    .take_while(|word| *word != "--")
                    .collect();
                let named: Vec<_> = args
                    .iter()
                    .enumerate()
                    .filter_map(|(i, word)| {
                        if *word == "-p" || *word == "--package" {
                            args.get(i + 1).copied()
                        } else {
                            word.strip_prefix("--package=").or_else(|| {
                                word.strip_prefix("-p")
                                    .filter(|s| !s.is_empty())
                                    .map(|s| s.strip_prefix('=').unwrap_or(s))
                            })
                        }
                    })
                    .collect();
                if !named.is_empty() && named.iter().all(|name| !packages.contains(name)) {
                    skipped.push(json!({"command": command, "status": "skipped", "reason": "package is outside the affected set"}));
                    continue;
                }
            }
            if cargo_command(&words, "clippy") && words.contains(&"--workspace") {
                if packages.is_empty() {
                    skipped.push(json!({"command": command, "status": "skipped", "reason": "no affected packages"}));
                } else {
                    let replacement = packages
                        .iter()
                        .map(|p| format!("-p {p}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    selected.push(command.replace("--workspace", &replacement));
                }
            } else {
                selected.push(command.clone());
            }
        }
        (selected, skipped)
    }

    pub fn replay_round_integration(
        &self,
        tree: &str,
        plan: &Value,
        wave: bool,
    ) -> Result<Vec<String>> {
        let mut commands = self.replay_package(tree, plan)?;
        if !wave {
            return Ok(commands);
        }
        if !matches!(
            plan["affectedMode"].as_str(),
            Some("dependents-v1" | Self::AFFECTED_MODE)
        ) {
            commands.clear();
        } else if plan["draftMode"] != "narrow-v1" {
            commands.retain(|command| {
                let mut words = command.split_whitespace();
                matches!(words.next(), Some("cargo" | "cargo.exe")) && words.next() == Some("test")
            });
        }
        Ok(commands)
    }
    pub(super) fn bind_committed_package_manifest(&mut self, git: &Git) -> Result<()> {
        let read = || -> Result<Value> {
            if !oid(&self.trust) {
                return fail("invalid commit");
            }
            let entry = git.run(&[
                "--no-replace-objects",
                "ls-tree",
                "-z",
                &self.trust,
                "--",
                MANIFEST,
            ])?;
            let (metadata, path) = entry.split_once('\t').unwrap_or_default();
            let parts: Vec<_> = metadata.split(' ').collect();
            let id = match parts.as_slice() {
                ["100644" | "100755", "blob", id]
                    if oid(id) && path.strip_suffix('\0') == Some(MANIFEST) =>
                {
                    *id
                }
                _ => return fail("invalid manifest blob"),
            };
            let output =
                git.output(&["--no-replace-objects", "cat-file", "blob", id], &[], None)?;
            if !output.status.success() {
                return fail("unreadable manifest");
            }
            serde_json::from_slice(&output.stdout)
                .map_err(|_| GatewayError("invalid manifest".into()))
        };
        let result = read().and_then(|value| self.bind_package_manifest(&value));
        result.map_err(|_| {
            GatewayError("Cannot bind the committed package scenario manifest.".into())
        })
    }

    pub fn bind_package_manifest(&mut self, manifest: &Value) -> Result<()> {
        let invalid_manifest =
            || GatewayError("Cannot bind the committed package scenario manifest.".into());
        let rows = manifest["scenarios"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or_else(invalid_manifest)?;
        if manifest["runner"] != "rust" {
            return Err(invalid_manifest());
        }
        let mut sources: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for row in rows {
            let id = row["id"]
                .as_str()
                .filter(|s| scenario_id(s) && ids.insert((*s).to_owned()))
                .ok_or_else(invalid_manifest)?;
            let file = row["rust"]["file"].as_str().ok_or_else(invalid_manifest)?;
            let name = file
                .strip_prefix("rust/crates/zodchi-e2e/src/scenarios/")
                .and_then(|s| s.strip_suffix(".rs"))
                .filter(|s| {
                    !s.is_empty()
                        && s.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'
                        })
                })
                .ok_or_else(invalid_manifest)?;
            let _ = name;
            sources.entry(file.into()).or_default().push(id.into());
            if let Some(source) = row.get("source") {
                let source = source.as_str().ok_or_else(invalid_manifest)?;
                if source != "scripts/e2e.mjs" {
                    let name = source
                        .strip_prefix("scripts/e2e/scenarios/")
                        .and_then(|s| s.strip_suffix(".mjs"))
                        .filter(|s| {
                            !s.is_empty()
                                && s.bytes().all(|b| {
                                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
                                })
                        })
                        .ok_or_else(invalid_manifest)?;
                    let _ = name;
                    sources.entry(source.into()).or_default().push(id.into());
                }
            }
        }
        self.package_sources = sources;
        Ok(())
    }

    pub fn package_plan(&self, tree: &str, paths: &[&str]) -> Result<Value> {
        if !self.package_selection {
            return Ok(self.plan(tree, paths.to_vec()));
        }
        let mut paths = paths.to_vec();
        paths.sort_unstable();
        paths.dedup();
        let mut matched = BTreeSet::new();
        let mut scenarios = BTreeSet::new();
        let mut launches = BTreeSet::new();
        let mut uncovered = Vec::new();
        let mut fallback = paths.is_empty();
        for path in &paths {
            if path.split('/').any(|p| p == "fixtures") {
                fallback = true;
            }
            if let Some(ids) = self.package_sources.get(*path) {
                scenarios.extend(ids.iter().cloned());
                launches.extend(ids.iter().cloned());
                continue;
            }
            if doc(path) && !path.split('/').any(|p| p == "fixtures") {
                continue;
            }
            let mut found = false;
            for (i, area) in self.areas.iter().enumerate() {
                if area.matches(path) {
                    matched.insert(i);
                    found = true;
                }
            }
            if !found {
                uncovered.push(*path);
                fallback = true;
            }
            if shared(path)
                || path.starts_with("scripts/e2e/scenarios/")
                || path.starts_with("rust/crates/zodchi-e2e/src/scenarios/")
            {
                fallback = true;
            }
        }
        let coverage: Vec<_> = matched
            .iter()
            .map(|&i| &self.areas[i].coverage)
            .chain(fallback.then_some(&self.fallback))
            .collect();
        let mut cargo = Vec::new();
        let mut commands = Vec::new();
        for c in coverage {
            for item in &c.cargo {
                if !cargo.contains(item) {
                    cargo.push(item.clone());
                }
            }
            scenarios.extend(c.e2e.iter().cloned());
            for cmd in &c.commands {
                if self.package_checks.contains(cmd) {
                    continue;
                }
                let words: Vec<_> = cmd.split(' ').collect();
                let prefix = ["node", "scripts/e2e.mjs", "--cargo-profile", "check"];
                if words.len() > 4
                    && words[..4] == prefix
                    && words[4..].iter().all(|s| scenario_id(s))
                {
                    launches.extend(words[4..].iter().map(|s| (*s).to_owned()));
                } else if !commands.contains(cmd) {
                    commands.push(cmd.clone());
                }
            }
        }
        if !launches.is_empty() {
            let launch = format!(
                "{} {}",
                LAUNCH,
                launches.iter().cloned().collect::<Vec<_>>().join(" ")
            );
            if !self.package_checks.contains(&launch) && !commands.contains(&launch) {
                commands.push(launch);
            }
        }
        Ok(
            json!({"version": 2, "policy": self.binding(), "before": self.trust, "after": tree, "tree": tree, "changedPaths": paths, "uncoveredPaths": uncovered, "fallback": fallback, "cargo": cargo, "e2e": scenarios, "commands": commands, "packageAreas": matched.iter().map(|&i| &self.areas[i].paths[0]).collect::<Vec<_>>() }),
        )
    }

    pub fn select_package(&self, git: &Git, tree: &str) -> Result<Value> {
        if !self.package_selection {
            return self.select(git, tree);
        }
        let paths = self.diff_paths(git, tree)?;
        self.package_plan(tree, &paths.iter().map(String::as_str).collect::<Vec<_>>())
    }

    pub fn replay_package(&self, tree: &str, saved: &Value) -> Result<Vec<String>> {
        if !self.package_selection {
            return self.replay(tree, saved);
        }
        let paths = saved["changedPaths"]
            .as_array()
            .and_then(|a| a.iter().map(Value::as_str).collect::<Option<Vec<_>>>());
        let mut base = saved.clone();
        if let Some(object) = base.as_object_mut() {
            object.remove("affectedPackages");
            object.remove("affectedMode");
            object.remove("draftMode");
        }
        let valid = paths
            .and_then(|p| self.package_plan(tree, &p).ok())
            .is_some_and(|plan| plan == base);
        if !oid(tree) || !valid {
            return fail("The saved package plan does not match the pinned policy, candidate tree or selection.");
        }
        Ok(self.package_integration_commands(saved).0)
    }

    /// Replay the skip list for the version that produced the receipt. Earlier
    /// receipts recorded only affected-set exclusions from the frozen commands.
    pub fn skipped_integration_commands(&self, saved: &Value) -> Vec<Value> {
        let Some(affected) = saved.get("affectedPackages") else {
            return Vec::new();
        };
        if saved["affectedMode"] == Self::AFFECTED_MODE {
            return self.package_integration_commands(saved).1;
        }
        let commands = saved["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        Self::narrow_cargo_commands(&commands, affected).1
    }

    fn package_integration_commands(&self, saved: &Value) -> (Vec<String>, Vec<Value>) {
        let mut commands: Vec<String> = saved["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        if saved.get("affectedPackages").is_some() {
            // Drafts start with their frozen commands. The first affected receipt version
            // also expanded dependent areas in drafts, so retain that behavior on replay.
            if saved["affectedMode"] == "dependents-v1"
                || (saved["affectedMode"] == Self::AFFECTED_MODE
                    && saved["draftMode"] != "narrow-v1")
            {
                for area in &self.areas {
                    for command in &area.coverage.commands {
                        let words: Vec<_> = command.split_whitespace().collect();
                        if cargo_command(&words, "test")
                            && has_package_option(&words)
                            && !commands.contains(command)
                            && !self.package_checks.contains(command)
                        {
                            commands.push(command.clone());
                        }
                    }
                }
            }
            if saved["draftMode"] == "narrow-v1" {
                for area in &self.areas {
                    for command in &area.coverage.commands {
                        let words: Vec<_> = command.split_whitespace().collect();
                        if cargo_command(&words, "clippy")
                            && !commands.contains(command)
                            && (saved["affectedMode"] != Self::AFFECTED_MODE
                                || !self.package_checks.contains(command))
                        {
                            commands.push(command.clone());
                        }
                    }
                }
            }
            Self::round_package_commands(&commands, saved)
        } else {
            (commands, Vec::new())
        }
    }
}
