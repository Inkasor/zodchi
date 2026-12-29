//! Strict package profiles and project test restrictions.

mod checks;
mod tests;

pub use checks::{Check, Command, Formatter, Slot, CODES};
pub use tests::{Level, Limits, Required};

use std::{collections::HashSet, fmt};
use zodchi_json::{Fault, Node, Result};
use zodchi_patch::RelPath;

pub const MAX_TEXT: usize = 262_144;
pub const POLICY_FILE: &str = "config/zodchi-test-policy.json";

#[derive(Clone)]
pub struct Profile {
    name: String,
    purpose: Option<String>,
    files: Vec<RelPath>,
    create: Vec<RelPath>,
    leftovers: Vec<RelPath>,
    tools: Vec<(Slot, String)>,
    format: Option<Formatter>,
    checks: Vec<Check>,
    level: Option<Level>,
    new_tests: bool,
    required: Vec<Required>,
}

fn path_names(paths: &[RelPath]) -> Vec<&str> {
    paths.iter().map(RelPath::as_str).collect()
}

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("name", &self.name)
            .field("purpose", &self.purpose)
            .field("files", &path_names(&self.files))
            .field("create", &path_names(&self.create))
            .field("leftovers", &path_names(&self.leftovers))
            .field("tools", &self.tools)
            .field("format", &self.format)
            .field("checks", &self.checks)
            .field("level", &self.level)
            .field("new_tests", &self.new_tests)
            .field("required", &self.required)
            .finish()
    }
}

fn name(node: &Node<'_>) -> Result<String> {
    let value = node.text()?;
    if value.len() > 64 || value.starts_with('-') || !zodchi_json::slug(value) {
        return Err(node.bad("a lowercase ASCII name of 1 to 64 bytes without a leading hyphen"));
    }
    Ok(value.to_owned())
}

fn items<'a>(node: &Node<'a>, min: usize, max: usize) -> Result<Vec<Node<'a>>> {
    let values = node.items()?;
    if !(min..=max).contains(&values.len()) {
        return Err(node.bad(&format!("an array with {min} to {max} items")));
    }
    Ok(values)
}

fn boolean(node: &Node<'_>) -> Result<bool> {
    node.value.as_bool().ok_or_else(|| node.bad("a boolean"))
}

fn relative(node: &Node<'_>, value: &str) -> Result<RelPath> {
    RelPath::parse(value).map_err(|e| Fault::new(&node.place, e.reason, e.next))
}

fn path(node: &Node<'_>) -> Result<RelPath> {
    relative(node, node.text()?)
}

fn paths(parent: &Node<'_>, key: &str) -> Result<Vec<RelPath>> {
    if !parent.has(key) {
        return Ok(Vec::new());
    }
    let mut seen = HashSet::new();
    items(&parent.key(key), 1, 64)?
        .into_iter()
        .map(|item| {
            let value = path(&item)?;
            if !seen.insert(value.key().to_owned()) {
                return Err(item.bad("a distinct path"));
            }
            Ok(value)
        })
        .collect()
}

fn purpose(root: &Node<'_>) -> Result<Option<String>> {
    let value = root.optional("purpose")?;
    if let Some(text) = &value {
        if text.trim() != text
            || text.chars().any(char::is_control)
            || text.contains(['\u{2028}', '\u{2029}'])
        {
            return Err(root.key("purpose").bad("a trimmed single-line purpose"));
        }
    }
    Ok(value)
}

impl Profile {
    pub fn parse(text: &str) -> Result<Profile> {
        let value = zodchi_json::parse(text, MAX_TEXT)?;
        let root = Node::root(&value);
        root.fields(
            "version name files checks",
            "create leftovers purpose tools format testPolicy",
        )?;
        root.key("version").number(1, 1)?;
        let name = name(&root.key("name"))?;
        let purpose = purpose(&root)?;
        let files = paths(&root, "files")?;
        let create = paths(&root, "create")?;
        let leftovers = paths(&root, "leftovers")?;
        let tools = checks::tools(&root, text)?;
        let format = root
            .has("format")
            .then(|| checks::formatter(&root.key("format")))
            .transpose()?;
        let checks = checks::parse(&root.key("checks"))?;
        let (level, new_tests, required) = tests::policy(&root)?;
        let profile = Self {
            name,
            purpose,
            files,
            create,
            leftovers,
            tools,
            format,
            checks,
            level,
            new_tests,
            required,
        };
        profile.validate_paths()?;
        profile.validate_slots()?;
        profile.validate_tests()?;
        Ok(profile)
    }

    fn validate_paths(&self) -> Result<()> {
        let policy = RelPath::parse(POLICY_FILE).map_err(|e| Fault::new("", e.reason, e.next))?;
        let mut seen = HashSet::new();
        for (key, list) in [
            ("files", &self.files),
            ("create", &self.create),
            ("leftovers", &self.leftovers),
        ] {
            for (i, entry) in list.iter().enumerate() {
                let place = format!("{key}[{i}]");
                if entry.key() == policy.key() {
                    return Err(Fault::new(
                        &place,
                        "The project test policy is protected",
                        "Remove the policy path from the package",
                    ));
                }
                if !seen.insert(entry.key()) {
                    return Err(Fault::new(
                        &place,
                        "The path occurs in more than one package list",
                        "Keep the path only once",
                    ));
                }
                if key == "leftovers" {
                    let prefix = format!("{}/", entry.key());
                    if self
                        .files
                        .iter()
                        .chain(&self.create)
                        .any(|file| file.key().starts_with(&prefix))
                    {
                        return Err(Fault::new(
                            &place,
                            "A leftover directory contains a package file",
                            "List only removable output paths",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn purpose(&self) -> Option<&str> {
        self.purpose.as_deref()
    }

    pub fn files(&self) -> &[RelPath] {
        &self.files
    }

    pub fn create(&self) -> &[RelPath] {
        &self.create
    }

    pub fn leftovers(&self) -> &[RelPath] {
        &self.leftovers
    }

    pub fn tools(&self) -> &[(Slot, String)] {
        &self.tools
    }

    pub fn format(&self) -> Option<&Formatter> {
        self.format.as_ref()
    }

    pub fn checks(&self) -> &[Check] {
        &self.checks
    }
}
