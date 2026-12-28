use crate::{boolean, items, name, path, relative, Profile, MAX_TEXT};
use std::{collections::HashSet, fmt};
use zodchi_json::{Fault, Node, Result};
use zodchi_patch::RelPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Prototype,
    Working,
    Production,
    Enterprise,
}

#[derive(Clone)]
pub struct Required {
    pub check: String,
    pub kind: String,
    pub path: RelPath,
    pub exit: i32,
    pub marker: String,
    pub enabled: bool,
    pub json_wrapper: Option<String>,
}

impl fmt::Debug for Required {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Required")
            .field("check", &self.check)
            .field("kind", &self.kind)
            .field("path", &self.path.as_str())
            .field("exit", &self.exit)
            .field("marker", &self.marker)
            .field("enabled", &self.enabled)
            .field("json_wrapper", &self.json_wrapper)
            .finish()
    }
}

#[derive(Debug, Clone)]
struct Allowed {
    kind: String,
    prefix: String,
    suffix: String,
}

#[derive(Debug, Clone)]
pub struct Limits {
    level: Level,
    allowed: Vec<Allowed>,
}

fn level(node: &Node<'_>) -> Result<Level> {
    match node.text()? {
        "prototype" => Ok(Level::Prototype),
        "working" => Ok(Level::Working),
        "production" => Ok(Level::Production),
        "enterprise" => Ok(Level::Enterprise),
        _ => Err(node.bad("prototype, working, production or enterprise")),
    }
}

fn test_path(node: &Node<'_>) -> Result<RelPath> {
    let value = path(node)?;
    let mut parts = value.as_str().rsplit('/');
    let file = parts.next().ok_or_else(|| node.bad("a test file"))?;
    let mut folder = false;
    if file.starts_with('.') {
        return Err(node.bad("a visible test file"));
    }
    for part in parts {
        if part.starts_with('.') {
            return Err(node.bad("a test path without hidden directories"));
        }
        folder |= matches!(part, "tests" | "checks" | "cases");
    }
    if !folder {
        return Err(node.bad("a file under a tests, checks or cases directory"));
    }
    Ok(value)
}

fn requirement(
    node: &Node<'_>,
    checks: &mut HashSet<String>,
    paths: &mut HashSet<String>,
) -> Result<Required> {
    node.fields("check kind path exit marker enabled", "jsonWrapper")?;
    let check = name(&node.key("check"))?;
    if !checks.insert(check.clone()) {
        return Err(node.key("check").bad("a distinct required check"));
    }
    let kind = name(&node.key("kind"))?;
    let path = test_path(&node.key("path"))?;
    if !paths.insert(path.key().to_owned()) {
        return Err(node.key("path").bad("a distinct test path"));
    }
    let exit = i32::try_from(node.key("exit").number(1, 125)?)
        .map_err(|_| node.key("exit").bad("an exit code from 1 to 125"))?;
    let marker = node.key("marker").text()?;
    if !(5..=128).contains(&marker.len())
        || marker.trim() != marker
        || marker.chars().any(char::is_control)
    {
        return Err(node
            .key("marker")
            .bad("a trimmed marker of 5 to 128 bytes without controls"));
    }
    let enabled = boolean(&node.key("enabled"))?;
    let json_wrapper = if node.has("jsonWrapper") {
        let field = node.key("jsonWrapper");
        if !path.as_str().ends_with(".json") {
            return Err(field.bad("a wrapper only for a .json test file"));
        }
        Some(name(&field)?)
    } else {
        None
    };
    Ok(Required {
        check,
        kind,
        path,
        exit,
        marker: marker.to_owned(),
        enabled,
        json_wrapper,
    })
}

pub(super) fn policy(root: &Node<'_>) -> Result<(Option<Level>, bool, Vec<Required>)> {
    if !root.has("testPolicy") {
        return Ok((None, false, Vec::new()));
    }
    let node = root.key("testPolicy");
    node.fields("newTests requirements", "level")?;
    let level = node
        .has("level")
        .then(|| level(&node.key("level")))
        .transpose()?;
    let new_tests = boolean(&node.key("newTests"))?;
    let mut checks = HashSet::new();
    let mut paths = HashSet::new();
    let mut required = Vec::new();
    for item in items(&node.key("requirements"), 0, 16)? {
        required.push(requirement(&item, &mut checks, &mut paths)?);
    }
    if new_tests && !required.iter().any(|r| r.enabled) {
        return Err(Fault::new(
            &node.key("newTests").place,
            "New tests require an enabled requirement",
            "Enable at least one requirement or set newTests to false",
        ));
    }
    Ok((level, new_tests, required))
}

impl Profile {
    pub(super) fn validate_tests(&self) -> Result<()> {
        for (i, test) in self.required.iter().enumerate() {
            let place = format!("testPolicy.requirements[{i}]");
            if !self.checks.iter().any(|c| c.name == test.check) {
                return Err(Fault::new(
                    &format!("{place}.check"),
                    "The required check does not exist",
                    "Use a check name declared in checks",
                ));
            }
            if self
                .files
                .iter()
                .chain(&self.create)
                .chain(&self.leftovers)
                .any(|p| p.key() == test.path.key())
            {
                return Err(Fault::new(
                    &format!("{place}.path"),
                    "The package can change or remove its own required test",
                    "Keep the test outside files, create and leftovers",
                ));
            }
        }
        Ok(())
    }

    pub fn level(&self) -> Level {
        self.level.unwrap_or(Level::Working)
    }

    pub fn new_tests(&self) -> bool {
        self.new_tests
    }

    pub fn required(&self) -> &[Required] {
        &self.required
    }

    pub fn constrain(mut self, limits: &Limits) -> Result<Profile> {
        if self.level.is_some_and(|value| value != limits.level) {
            return Err(Fault::new(
                "testPolicy.level",
                "The profile level differs from the project level",
                "Use the project level or omit the profile level",
            ));
        }
        for (i, test) in self.required.iter().enumerate() {
            if test.enabled && !limits.allows(&test.kind, &test.path) {
                return Err(Fault::new(
                    &format!("testPolicy.requirements[{i}].path"),
                    "The project does not allow this test kind and path",
                    "Use a permitted kind, directory and extension",
                ));
            }
        }
        self.level = Some(limits.level);
        Ok(self)
    }
}

fn allowed(node: &Node<'_>) -> Result<Allowed> {
    node.fields("kind prefix suffix", "")?;
    let kind = name(&node.key("kind"))?;
    let field = node.key("prefix");
    let prefix = field.text()?;
    let directory = prefix
        .strip_suffix('/')
        .ok_or_else(|| field.bad("a relative directory prefix ending in /"))?;
    relative(&field, directory)?;
    let field = node.key("suffix");
    let suffix = field.text()?;
    if !suffix
        .strip_prefix('.')
        .is_some_and(|ext| !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return Err(field.bad("a dot followed by ASCII letters or digits"));
    }
    Ok(Allowed {
        kind,
        prefix: prefix.to_owned(),
        suffix: suffix.to_owned(),
    })
}

impl Limits {
    pub fn parse(text: &str) -> Result<Limits> {
        let value = zodchi_json::parse(text, MAX_TEXT)?;
        let root = Node::root(&value);
        root.fields("level allowed", "")?;
        let level = level(&root.key("level"))?;
        let allowed = items(&root.key("allowed"), 0, 32)?
            .iter()
            .map(allowed)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { level, allowed })
    }

    pub fn level(&self) -> Level {
        self.level
    }

    pub fn allows(&self, kind: &str, path: &RelPath) -> bool {
        self.allowed.iter().any(|rule| {
            rule.kind == kind
                && path.as_str().starts_with(&rule.prefix)
                && path.as_str().ends_with(&rule.suffix)
        })
    }
}
