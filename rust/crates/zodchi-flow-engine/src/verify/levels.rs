//! Committed verification policy and a candidate-specific integration plan.
mod named;
mod package_selection;
pub mod pre_review;
pub(crate) use named::valid_name;
pub use named::NamedPhase;

use super::{parse_config, Args, Git, Plan, ProjectPaths, ProjectSettings, WriterSettings, CONFIG};
use crate::checks::TimedCheck;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use zodchi_core::util::{fail, GatewayError, Result};

impl Plan {
    pub fn writer_blocks_rust_build(&self) -> bool {
        ["cargo", "rustc"].iter().all(|tool| {
            self.writer
                .blocked_tools
                .iter()
                .any(|blocked| blocked == tool)
        })
    }
}

pub const MODE: &str = "tiered-v1";
const PACKAGE_SOURCE: &str = "project.levels.package";
pub const INTEGRATION_SOURCE: &str = "project.levels.integration.verify";
const FALLBACK_LIMIT: usize = 8;

#[derive(Debug)]
struct Coverage {
    cargo: Vec<String>,
    e2e: Vec<String>,
    commands: Vec<String>,
}

#[derive(Debug)]
struct Area {
    paths: Vec<String>,
    coverage: Coverage,
}

#[derive(Debug)]
pub struct Policy {
    package_selection: bool,
    package_checks: Vec<String>,
    package_sources: BTreeMap<String, Vec<String>>,
    trust: String,
    seed: String,
    blob: String,
    areas: Vec<Area>,
    fallback: Coverage,
    release: ReleasePolicy,
    pre_review: Option<pre_review::PreReview>,
    named: named::NamedPolicy,
    verify_names: Vec<String>,
}

fn reject_legacy_names(args: &Args) -> Result<()> {
    if !args.verify_names.is_empty() {
        return fail(format!("args.verifyNames requires {CONFIG}.levels."));
    }
    Ok(())
}

#[derive(Debug)]
pub(super) enum ReleasePolicy {
    Local { commands: Vec<String> },
    Ci(Option<GithubPolicy>),
}

#[derive(Debug)]
pub(super) struct GithubPolicy {
    pub repository: String,
    pub repository_id: u64,
    pub workflow_id: u64,
    pub workflow_path: String,
    pub branch: String,
    pub checks: Vec<CiCheck>,
}

#[derive(Debug)]
pub(super) struct CiCheck {
    pub name: String,
    pub os: String,
    pub runner_label: String,
    pub steps: Vec<String>,
}

impl ReleasePolicy {
    pub(super) fn to_json(&self) -> Value {
        match self {
            Self::Local { commands } => json!({ "run": "local", "commands": commands }),
            Self::Ci(None) => json!({ "run": "ci" }),
            Self::Ci(Some(ci)) => json!({ "run": "ci", "github": {
                "repository": ci.repository, "repositoryId": ci.repository_id,
                "workflowId": ci.workflow_id, "workflowPath": ci.workflow_path,
                "branch": ci.branch, "checks": ci.checks.iter().map(|check| json!({
                    "name": check.name, "os": check.os, "runnerLabel": check.runner_label,
                    "steps": check.steps,
                })).collect::<Vec<_>>(),
            } }),
        }
    }
}

impl GithubPolicy {
    fn parse(value: &Value) -> Result<Self> {
        let field = "release.github";
        object(
            value,
            field,
            &[
                "repository",
                "repositoryId",
                "workflowId",
                "workflowPath",
                "branch",
                "checks",
            ],
        )?;
        let string = |key: &str, valid: fn(&str) -> bool| {
            value[key]
                .as_str()
                .filter(|text| valid(text))
                .map(str::to_owned)
                .ok_or_else(|| invalid(&format!("{field}.{key}"), "invalid or missing identity"))
        };
        let id = |key: &str| {
            value[key]
                .as_u64()
                .filter(|&id| id > 0)
                .ok_or_else(|| invalid(&format!("{field}.{key}"), "expected a positive GitHub ID"))
        };
        let repository = string("repository", |s| {
            s.split_once('/')
                .is_some_and(|(owner, repo)| identifier(owner) && github_component(repo))
        })?;
        let workflow_path = string("workflowPath", |s| {
            s.strip_prefix(".github/workflows/").is_some_and(|file| {
                github_component(file) && (file.ends_with(".yml") || file.ends_with(".yaml"))
            })
        })?;
        let branch = string("branch", |s| s.split('/').all(github_component))?;
        let mut names = BTreeSet::new();
        let checks = value["checks"]
            .as_array()
            .ok_or_else(|| invalid("release.github.checks", "expected an array"))?
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let field = format!("release.github.checks[{index}]");
                object(row, &field, &["name", "os", "runnerLabel", "steps"])?;
                let name = row["name"]
                    .as_str()
                    .filter(|s| ci_name(s) && names.insert(s.to_string()))
                    .ok_or_else(|| invalid(&field, "expected a unique job name"))?;
                let os = row["os"].as_str().unwrap_or_default();
                let prefix = match os {
                    "windows" => "windows-",
                    "linux" => "ubuntu-",
                    "macos" => "macos-",
                    _ => return Err(invalid(&field, "os must be windows, linux or macos")),
                };
                let label = row["runnerLabel"]
                    .as_str()
                    .filter(|s| github_component(s))
                    .ok_or_else(|| invalid(&field, "expected a runnerLabel"))?;
                let lower = label.to_ascii_lowercase();
                if lower != os
                    && !lower
                        .strip_prefix(prefix)
                        .is_some_and(|tail| !tail.is_empty())
                {
                    return Err(invalid(&field, "runnerLabel must identify the declared OS"));
                }
                let steps = list(&row["steps"], &format!("{field}.steps"), ci_name)?;
                if steps.is_empty() {
                    return Err(invalid(
                        &field,
                        "declare at least one required workflow step",
                    ));
                }
                Ok(CiCheck {
                    name: name.into(),
                    os: os.into(),
                    runner_label: label.into(),
                    steps,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if ["windows", "linux", "macos"]
            .iter()
            .any(|os| !checks.iter().any(|check| check.os == *os))
        {
            return Err(invalid(
                "release.github.checks",
                "declare jobs for Windows, Linux and macOS",
            ));
        }
        Ok(Self {
            repository,
            repository_id: id("repositoryId")?,
            workflow_id: id("workflowId")?,
            workflow_path,
            branch,
            checks,
        })
    }
}

fn github_component(s: &str) -> bool {
    !matches!(s, "" | "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn ci_name(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.chars().any(char::is_control)
}

fn invalid(field: &str, reason: &str) -> GatewayError {
    GatewayError(format!("{CONFIG}.levels.{field}: {reason}"))
}

fn object(value: &Value, field: &str, keys: &[&str]) -> Result<()> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid(field, "expected an object"))?;
    if let Some(key) = map.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(invalid(field, &format!("unexpected field {key:?}")));
    }
    Ok(())
}

fn list(value: &Value, field: &str, valid: impl Fn(&str) -> bool) -> Result<Vec<String>> {
    let entries = value
        .as_array()
        .ok_or_else(|| invalid(field, "expected an array of strings"))?;
    let mut seen = BTreeSet::new();
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let text = entry
                .as_str()
                .filter(|text| valid(text))
                .ok_or_else(|| invalid(field, &format!("invalid entry at index {index}")))?;
            if !seen.insert(text) {
                return Err(invalid(field, &format!("duplicate entry at index {index}")));
            }
            Ok(text.to_owned())
        })
        .collect()
}

fn commands(value: &Value, field: &str) -> Result<Vec<String>> {
    let commands = list(value, field, |s| !s.trim().is_empty() && !s.contains('\0'))?;
    if commands.is_empty() {
        return Err(invalid(field, "declare at least one command"));
    }
    Ok(commands)
}

fn identifier(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn path_rule(s: &str) -> bool {
    let path = s.strip_suffix('/').unwrap_or(s);
    !s.chars()
        .any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '[' | ']'))
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

impl Coverage {
    fn parse(value: &Value, field: &str) -> Result<Self> {
        let cargo = list(&value["cargo"], &format!("{field}.cargo"), identifier)?;
        let e2e = list(&value["e2e"], &format!("{field}.e2e"), identifier)?;
        if cargo.is_empty() && e2e.is_empty() {
            return Err(invalid(
                field,
                "declare at least one Cargo package or E2E ID",
            ));
        }
        let commands = commands(&value["commands"], &format!("{field}.commands"))?;
        Ok(Self {
            cargo,
            e2e,
            commands,
        })
    }
}

impl Area {
    fn matches(&self, path: &str) -> bool {
        self.paths.iter().any(|rule| {
            if rule.ends_with('/') {
                path.starts_with(rule)
            } else {
                path == rule
            }
        })
    }
}

pub(super) fn oid(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn policy_blob(git: &Git, commit: &str) -> Result<Option<String>> {
    if !oid(commit) {
        return fail(format!(
            "Expected a full pinned commit ID when reading {CONFIG}, got {commit:?}."
        ));
    }
    let entry = git.run(&[
        "--no-replace-objects",
        "ls-tree",
        "-z",
        commit,
        "--",
        CONFIG,
    ])?;
    if entry.is_empty() {
        return Ok(None);
    }
    let (metadata, path) = entry.split_once('\t').unwrap_or_default();
    let parts: Vec<_> = metadata.split(' ').collect();
    match parts.as_slice() {
        ["100644" | "100755", "blob", id] if oid(id) && path.strip_suffix('\0') == Some(CONFIG) => {
            Ok(Some((*id).to_owned()))
        }
        _ => fail(format!(
            "{CONFIG} in commit {commit} must be a regular file."
        )),
    }
}

#[doc(hidden)]
pub fn read_config(git: &Git, blob: &str) -> Result<Value> {
    let output = git.output(
        &["--no-replace-objects", "cat-file", "blob", blob],
        &[],
        None,
    )?;
    if !output.status.success() {
        return fail(format!(
            "Cannot read committed {CONFIG} blob {blob}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let config = parse_config(&output.stdout)
        .map_err(|error| GatewayError(format!("{} (committed blob {blob})", error.0)))?;
    if config.get("levels").is_some() {
        reject_duplicate_fields(&output.stdout)?;
    }
    Ok(config)
}

fn reject_duplicate_fields(bytes: &[u8]) -> Result<()> {
    // The JSON was already validated. Consume complete string tokens, and
    // track object fields by scope so escaped spellings count as the same key.
    static TOKENS: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
        regex::bytes::Regex::new(
            r#"(?-u:("(?:[^"\\]|\\.)*")[ \r\n\t]*:|"(?:[^"\\]|\\.)*"|[{}\[\]])"#,
        )
        .expect("JSON token pattern")
    });
    let mut objects = Vec::<BTreeSet<String>>::new();
    let mut scopes = Vec::<bool>::new();
    let mut pending = false;
    for token in TOKENS.captures_iter(bytes) {
        if let Some(key) = token.get(1) {
            let key: String = serde_json::from_slice(key.as_bytes()).expect("validated JSON key");
            if !objects
                .last_mut()
                .expect("JSON object key scope")
                .insert(key.clone())
            {
                let section = if scopes.last().copied().unwrap_or(false) {
                    " preReview"
                } else {
                    ""
                };
                return fail(format!(
                    "{CONFIG}: duplicate field {key:?} in the committed{section} policy."
                ));
            }
            pending = key == "preReview";
        } else {
            match token.get(0).unwrap().as_bytes() {
                b"{" => {
                    objects.push(BTreeSet::new());
                    scopes.push(pending || scopes.last().copied().unwrap_or(false));
                    pending = false;
                }
                b"}" => {
                    objects.pop();
                    scopes.pop();
                }
                b"[" => {
                    scopes.push(pending || scopes.last().copied().unwrap_or(false));
                    pending = false;
                }
                b"]" => {
                    scopes.pop();
                }
                _ => {
                    pending = false;
                }
            }
        }
    }
    Ok(())
}

impl Policy {
    pub fn gap_check_ids(&self) -> impl Iterator<Item = &str> + '_ {
        self.named.gap_check_ids()
    }

    pub fn blob_id(&self) -> &str {
        &self.blob
    }

    pub(super) fn for_release(git: &Git, trust: &str) -> Result<(String, ReleasePolicy, Value)> {
        let blob = policy_blob(git, trust)?
            .ok_or_else(|| GatewayError(format!("The trusted commit {trust} has no {CONFIG}.")))?;
        let config = read_config(git, &blob)?;
        let (policy, _) = Self::parse(trust, trust, blob, &config["levels"])?;
        Ok((policy.blob, policy.release, config))
    }

    /// The trusted base admits the mode. A retained seed can carry code forward,
    /// but must carry the same policy blob. Errors never admit the legacy mode.
    pub fn admit(
        git: &Git,
        trust: &str,
        seed: &str,
        args: &Args,
        paths: &ProjectPaths,
    ) -> Result<Option<(Self, Plan)>> {
        let Some(blob) = policy_blob(git, trust)? else {
            reject_legacy_names(args)?;
            return Ok(None);
        };
        let config = read_config(git, &blob)?;
        if config.get("levels").is_none() {
            reject_legacy_names(args)?;
            return Ok(None);
        }
        Self::load(git, trust, seed, blob, &config, args, paths).map(Some)
    }

    /// Replay only the mode and blob admitted in run.json. Revalidate the
    /// committed inputs and require the saved package plan to agree exactly.
    pub fn from_run(
        git: &Git,
        trust: &str,
        seed: &str,
        run: &Value,
        args: &Args,
        paths: &ProjectPaths,
    ) -> Result<Option<(Self, Plan)>> {
        match run.get("verificationMode").and_then(Value::as_str) {
            None if run.get("verificationMode").is_none()
                && run.get("verificationPolicy").is_none() =>
            {
                reject_legacy_names(args)?;
                return Ok(None);
            }
            Some("legacy") if run.get("verificationPolicy").is_none() => {
                reject_legacy_names(args)?;
                return Ok(None);
            }
            Some(MODE) => {}
            _ => return fail("The run has an invalid pinned verification mode."),
        }
        let blob = policy_blob(git, trust)?.ok_or_else(|| {
            GatewayError(format!(
                "The pinned {MODE} policy is missing {CONFIG} in {trust}."
            ))
        })?;
        let mut config = read_config(git, &blob)?;
        if run["verificationPlan"].get("candidateFormatter").is_none() {
            if let Some(object) = config.as_object_mut() {
                object.remove("candidateFormatter");
            }
        }
        let (policy, mut plan) = Self::load(git, trust, seed, blob, &config, args, paths)?;
        if run["verificationPlan"].get("checkEnvTemplate").is_none() {
            plan.check_env_template = None;
        }
        if run["verificationPolicy"] != policy.pin() || run["verificationPlan"] != plan.to_json() {
            return fail(format!("The pinned {MODE} verification policy or package plan is missing or differs from {CONFIG} at {trust}."));
        }
        Ok(Some((policy, plan)))
    }

    fn load(
        git: &Git,
        trust: &str,
        seed: &str,
        blob: String,
        config: &Value,
        args: &Args,
        paths: &ProjectPaths,
    ) -> Result<(Self, Plan)> {
        if trust != seed && policy_blob(git, seed)?.as_deref() != Some(blob.as_str()) {
            return fail(format!("The seed {seed} must carry {CONFIG} blob {blob} from the trusted base {trust}. Start with a seed that carries the admitted policy."));
        }
        let (mut policy, checks) = Self::parse(trust, seed, blob, &config["levels"])?;
        if policy.package_selection {
            policy.bind_committed_package_manifest(git)?;
        }
        for (field, commands) in [
            ("setup", &args.setup),
            ("checks", &args.checks),
            ("verify", &args.verify),
        ] {
            if !commands.is_empty() {
                return fail(format!("args.{field} cannot contain commands under {CONFIG}.levels. Commit verification commands to the trusted policy."));
            }
        }
        policy.named.validate_loop(&args.verify_names)?;
        policy.verify_names.clone_from(&args.verify_names);
        let mut plan = Plan::from_commands(vec![], checks, vec![]);
        plan.candidate_formatter =
            super::parse_candidate_formatter(config.get("candidateFormatter"))?;
        plan.check_source = PACKAGE_SOURCE;
        let mut template = BTreeMap::new();
        plan.project =
            ProjectSettings::configured_retaining(config, &paths.cache, Some(&mut template))?;
        plan.check_env_template = Some(template);
        let browser = args.browser.as_ref().map(|(name, _)| name.as_str());
        let writer = WriterSettings::configured(config, &paths.cache, browser)?;
        if args.agent {
            plan.writer = writer;
        } else {
            plan.writer.blocked_tools = writer.blocked_tools;
        }
        Ok((policy, plan))
    }

    #[doc(hidden)]
    pub fn parse(
        trust: &str,
        seed: &str,
        blob: String,
        value: &Value,
    ) -> Result<(Self, Vec<String>)> {
        object(
            value,
            "policy",
            &[
                "version",
                "package",
                "integration",
                "release",
                "preReview",
                "namedChecks",
                "pathChecks",
                "packageSelection",
            ],
        )?;
        if value["version"].as_u64() != Some(1) {
            return Err(invalid("version", "expected version 1"));
        }
        if value.get("packageSelection").is_some_and(|v| v != true) {
            return Err(invalid("packageSelection", "expected true"));
        }
        let checks = commands(&value["package"], "package")?;
        let integration = &value["integration"];
        object(integration, "integration", &["areas", "fallback"])?;
        let areas = integration["areas"]
            .as_array()
            .ok_or_else(|| invalid("integration.areas", "expected an array"))?;
        let areas = areas
            .iter()
            .enumerate()
            .map(|(i, area)| {
                let field = format!("integration.areas[{i}]");
                object(area, &field, &["paths", "cargo", "e2e", "commands"])?;
                let paths = list(&area["paths"], &format!("{field}.paths"), path_rule)?;
                if paths.is_empty() {
                    return Err(invalid(
                        &field,
                        "declare at least one exact path or directory prefix",
                    ));
                }
                Ok(Area {
                    paths,
                    coverage: Coverage::parse(area, &field)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let pre_review = value
            .get("preReview")
            .map(|v| pre_review::PreReview::parse(v, &areas))
            .transpose()?;
        let field = "integration.fallback";
        object(
            &integration["fallback"],
            field,
            &["cargo", "e2e", "commands"],
        )?;
        let fallback = Coverage::parse(&integration["fallback"], field)?;
        if [
            fallback.cargo.len(),
            fallback.e2e.len(),
            fallback.commands.len(),
        ]
        .into_iter()
        .any(|len| len > FALLBACK_LIMIT)
        {
            return Err(invalid(field, "at most eight entries are allowed per list"));
        }
        let release = &value["release"];
        object(release, "release", &["run", "commands", "github"])?;
        let release = match release["run"].as_str() {
            Some("local") if release.get("github").is_none() => ReleasePolicy::Local {
                commands: commands(&release["commands"], "release.commands")?,
            },
            Some("ci") if release.get("commands").is_none() => {
                ReleasePolicy::Ci(release.get("github").map(GithubPolicy::parse).transpose()?)
            }
            _ => {
                return Err(invalid(
                    "release",
                    "declare run local with commands, or run ci with a GitHub policy",
                ))
            }
        };
        let named = named::NamedPolicy::parse(value)?;
        Ok((
            Self {
                package_selection: value.get("packageSelection") == Some(&Value::Bool(true)),
                package_checks: checks.clone(),
                package_sources: BTreeMap::new(),
                pre_review,
                named,
                verify_names: Vec::new(),
                trust: trust.into(),
                seed: seed.into(),
                blob,
                areas,
                fallback,
                release,
            },
            checks,
        ))
    }

    fn binding(&self) -> Value {
        json!({ "trust": self.trust, "seed": self.seed, "blob": self.blob })
    }

    pub fn pin(&self) -> Value {
        let mut pin = self.binding();
        pin["release"] = self.release.to_json();
        if !self.verify_names.is_empty() {
            pin["verifyNames"] = json!(self.verify_names);
        }
        pin
    }

    pub fn resolve_named(
        &self,
        phase: NamedPhase<'_>,
        changed_paths: &[&str],
    ) -> Result<Vec<TimedCheck>> {
        self.named.resolve(phase, changed_paths, &self.verify_names)
    }

    pub fn landing_timed_checks(
        &self,
        changed_paths: &[&str],
    ) -> Result<(Vec<TimedCheck>, Vec<TimedCheck>)> {
        let pre_review = pre_review::select_pre_review(changed_paths, self)
            .map(|selection| selection.checks)
            .unwrap_or_default();
        let land = self.resolve_named(NamedPhase::Land, changed_paths)?;
        Ok((pre_review, land))
    }

    pub fn select(&self, git: &Git, tree: &str) -> Result<Value> {
        Ok(self.plan(
            tree,
            self.diff_paths(git, tree)?
                .iter()
                .map(String::as_str)
                .collect(),
        ))
    }

    fn diff_paths(&self, git: &Git, tree: &str) -> Result<Vec<String>> {
        // Disable rename collapsing so a move contributes both its old and new paths.
        let output = git.output(
            &[
                "--no-replace-objects",
                "diff-tree",
                "-r",
                "-z",
                "--name-only",
                "--no-renames",
                "--ignore-submodules=none",
                &self.trust,
                tree,
                "--",
            ],
            &[],
            None,
        )?;
        if !output.status.success() {
            return fail(format!(
                "Cannot select integration coverage for {}..{tree}: {}",
                self.trust,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let diff = std::str::from_utf8(&output.stdout).map_err(|_| {
            GatewayError(
                "Cannot select integration coverage for a Git path that is not UTF-8.".into(),
            )
        })?;
        Ok(diff.split_terminator('\0').map(str::to_owned).collect())
    }

    pub fn replay(&self, tree: &str, saved: &Value) -> Result<Vec<String>> {
        let paths = saved["changedPaths"].as_array().and_then(|entries| {
            entries
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
        });
        let Some(paths) = paths else {
            return fail("The saved integration plan has no valid changed paths.");
        };
        if !oid(tree) || self.plan(tree, paths) != *saved {
            return fail("The saved integration plan does not match the pinned policy, candidate tree or selection.");
        }
        Ok(saved["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|command| command.as_str().unwrap().to_owned())
            .collect())
    }

    fn plan(&self, tree: &str, mut paths: Vec<&str>) -> Value {
        paths.sort_unstable();
        paths.dedup();
        let uncovered: Vec<_> = paths
            .iter()
            .copied()
            .filter(|path| !self.areas.iter().any(|area| area.matches(path)))
            .collect();
        let fallback = paths.is_empty() || !uncovered.is_empty();
        let coverage: Vec<_> = self
            .areas
            .iter()
            .filter(|area| paths.iter().any(|path| area.matches(path)))
            .map(|area| &area.coverage)
            .chain(fallback.then_some(&self.fallback))
            .collect();
        let union = |field: fn(&Coverage) -> &Vec<String>| {
            let mut seen = BTreeSet::new();
            coverage
                .iter()
                .flat_map(|area| field(area))
                .filter(|&item| seen.insert(item.as_str()))
                .cloned()
                .collect::<Vec<_>>()
        };
        json!({
            "version": 1, "policy": self.binding(), "before": self.trust, "after": tree, "tree": tree,
            "changedPaths": paths, "uncoveredPaths": uncovered, "fallback": fallback,
            "cargo": union(|c| &c.cargo), "e2e": union(|c| &c.e2e), "commands": union(|c| &c.commands),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn policy() -> Value {
        let coverage = |paths, cargo, e2e, commands| json!({ "paths": paths, "cargo": cargo, "e2e": e2e, "commands": commands });
        json!({
            "version": 1, "package": ["lint"],
            "integration": {
                "areas": [coverage(["left/"], ["one"], ["common"], ["one", "common"]),
                          coverage(["right/file"], ["two"], ["common"], ["two", "common"])],
                "fallback": { "cargo": [], "e2e": ["smoke"], "commands": ["smoke"] }
            },
            "release": { "run": "ci" }
        })
    }

    #[test]
    fn rejects_invalid_levels() {
        for (path, replacement) in [
            ("/version", json!(2)),
            ("/package", json!("lint")),
            ("/package", json!([])),
            ("/integration/areas/0/paths", json!(["../left", "**"])),
            ("/integration/areas/0/cargo", json!(["one", "one"])),
            ("/integration/fallback/e2e", json!([])),
            (
                "/integration/fallback/commands",
                json!(["1", "2", "3", "4", "5", "6", "7", "8", "9"]),
            ),
            ("/release", json!({ "run": "local" })),
            ("/release", json!({ "run": "ci", "commands": [] })),
            ("/release", json!({ "run": "ci", "other": true })),
        ] {
            let mut value = policy();
            *value.pointer_mut(path).unwrap() = replacement;
            assert!(
                Policy::parse("base", "seed", "blob".into(), &value).is_err(),
                "accepted invalid {path}"
            );
        }
        assert!(
            reject_duplicate_fields(br#"{"levels":{"package":[],"\u0070ackage":[]}}"#).is_err()
        );
        assert!(
            reject_duplicate_fields(br#"{"levels":[{"package":"key: {}"},{"package":"ok"}]}"#)
                .is_ok()
        );
    }

    #[test]
    fn unions_areas_and_fallback_and_rejects_inconsistent_replay() {
        let (policy, package) = Policy::parse("base", "seed", "blob".into(), &policy()).unwrap();
        assert_eq!(package, ["lint"]);
        let selection = policy.plan(
            TREE,
            vec!["right/file", "left/file", "left/file", "leftover/file"],
        );
        assert_eq!(
            selection["policy"],
            json!({ "trust": "base", "seed": "seed", "blob": "blob" })
        );
        assert_eq!(
            selection["changedPaths"],
            json!(["left/file", "leftover/file", "right/file"])
        );
        assert_eq!(selection["uncoveredPaths"], json!(["leftover/file"]));
        assert_eq!(selection["cargo"], json!(["one", "two"]));
        assert_eq!(selection["e2e"], json!(["common", "smoke"]));
        assert_eq!(
            policy.replay(TREE, &selection).unwrap(),
            ["one", "common", "two", "smoke"]
        );
        assert!(policy
            .replay("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", &selection)
            .is_err());
        let mut corrupt = selection;
        corrupt["commands"] = json!([]);
        assert!(policy.replay(TREE, &corrupt).is_err());
        assert_eq!(policy.plan(TREE, vec![])["commands"], json!(["smoke"]));
        assert_eq!(policy.plan(TREE, vec!["left/file"])["fallback"], false);
    }
}
