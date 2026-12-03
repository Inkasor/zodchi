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

impl Policy {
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
        let valid = paths
            .and_then(|p| self.package_plan(tree, &p).ok())
            .is_some_and(|plan| plan == *saved);
        if !oid(tree) || !valid {
            return fail("The saved package plan does not match the pinned policy, candidate tree or selection.");
        }
        Ok(saved["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect())
    }
}
