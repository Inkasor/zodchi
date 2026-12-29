use crate::{items, name, path_names, paths, Profile};
use std::{collections::HashSet, fmt};
use zodchi_json::{Fault, Node, Result};
use zodchi_patch::RelPath;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Build,
    Format,
    Analysis,
    Lint,
    Lsp,
    Test,
}

#[derive(Debug, Clone)]
pub struct Command {
    pub argv: Vec<String>,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone)]
pub struct Formatter {
    pub command: Command,
    pub stdin: bool,
}

#[derive(Clone)]
pub struct Check {
    pub name: String,
    pub command: Command,
    pub slot: Option<Slot>,
    /// Run this independent check before the edit too and compare observed defaults.
    pub compare_defaults: bool,
    /// Additional BSL diagnostics, never a replacement for the mandatory pair.
    pub codes: Vec<String>,
    pub needs: Vec<String>,
    pub inputs: Vec<RelPath>,
    pub artifacts: Vec<RelPath>,
    pub paths: Vec<RelPath>,
}

impl fmt::Debug for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Check")
            .field("name", &self.name)
            .field("command", &self.command)
            .field("slot", &self.slot)
            .field("compare_defaults", &self.compare_defaults)
            .field("needs", &self.needs)
            .field("inputs", &path_names(&self.inputs))
            .field("artifacts", &path_names(&self.artifacts))
            .field("paths", &path_names(&self.paths))
            .finish()
    }
}

fn slot(node: &Node<'_>, value: &str) -> Result<Slot> {
    match value {
        "build" => Ok(Slot::Build),
        "format" => Ok(Slot::Format),
        "analysis" => Ok(Slot::Analysis),
        "lint" => Ok(Slot::Lint),
        "lsp" => Ok(Slot::Lsp),
        "test" => Ok(Slot::Test),
        _ => Err(node.bad("a recognized tool slot")),
    }
}

// A JSON map may sort its keys. Recover source order from the validated text.
fn tool_keys(text: &str, node: &Node<'_>) -> Result<Vec<String>> {
    let mut keys = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    let mut escaped = false;
    let mut in_tools = false;
    for (offset, ch) in text.char_indices() {
        if let Some(begin) = start {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                start = None;
                let end = offset.saturating_add(1);
                let tail = text.get(end..).ok_or_else(|| node.bad("a JSON key"))?;
                if !tail.trim_start().starts_with(':') {
                    continue;
                }
                let raw = text.get(begin..end).ok_or_else(|| node.bad("a JSON key"))?;
                let key: String = serde_json::from_str(raw).map_err(|_| node.bad("a JSON key"))?;
                if depth == 1 {
                    in_tools = key == "tools";
                } else if depth == 2 && in_tools {
                    keys.push(key);
                }
            }
        } else {
            match ch {
                '"' => start = Some(offset),
                '{' | '[' => depth = depth.saturating_add(1),
                '}' | ']' => {
                    depth = depth.saturating_sub(1);
                    if in_tools && depth == 1 {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    if keys.len() != node.map()?.len() {
        return Err(node.bad("all tool keys in source order"));
    }
    Ok(keys)
}

pub(super) fn tools(root: &Node<'_>, text: &str) -> Result<Vec<(Slot, String)>> {
    if !root.has("tools") {
        return Ok(Vec::new());
    }
    let node = root.key("tools");
    node.fields("", "build format analysis lint lsp test")?;
    tool_keys(text, &node)?
        .into_iter()
        .map(|key| {
            let item = node.key(&key);
            Ok((slot(&item, &key)?, item.text()?.to_owned()))
        })
        .collect()
}

fn program(value: &str) -> bool {
    let stem = match value.split_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("exe") => stem,
        Some(_) => return false,
        None => value,
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn command(node: &Node<'_>) -> Result<Command> {
    let mut argv = Vec::new();
    for item in items(&node.key("argv"), 1, 64)? {
        let arg = item.text()?;
        if arg.contains('\0') || arg.encode_utf16().count() > 1000 {
            return Err(item.bad("an argument without NUL of at most 1000 UTF-16 units"));
        }
        if argv.is_empty() && !program(arg) {
            return Err(item.bad("a bare program name with an optional .exe extension"));
        }
        if arg == "{changed}" && !node.has("paths") {
            return Err(item.bad("an argument without {changed} unless paths are declared"));
        }
        argv.push(arg.to_owned());
    }
    let timeout_ms = node.key("timeoutMs").number(1000, 1_800_000)?;
    Ok(Command { argv, timeout_ms })
}

pub(super) fn formatter(node: &Node<'_>) -> Result<Formatter> {
    node.fields("argv timeoutMs", "stdin")?;
    let command = command(node)?;
    let stdin = node.has("stdin");
    if stdin && node.key("stdin").value.as_bool() != Some(true) {
        return Err(node.key("stdin").bad("true"));
    }
    Ok(Formatter { command, stdin })
}

fn dependencies(node: &Node<'_>, earlier: &HashSet<String>) -> Result<Vec<String>> {
    if !node.has("needs") {
        return Ok(Vec::new());
    }
    let mut needs = Vec::new();
    for item in items(&node.key("needs"), 1, 16)? {
        let dependency = name(&item)?;
        if !earlier.contains(&dependency) || needs.contains(&dependency) {
            return Err(item.bad("a distinct earlier check name"));
        }
        needs.push(dependency);
    }
    Ok(needs)
}

pub(super) fn parse(node: &Node<'_>) -> Result<Vec<Check>> {
    let mut checks = Vec::new();
    let mut earlier = HashSet::new();
    for item in items(node, 1, 16)? {
        item.fields(
            "name argv timeoutMs",
            "slot needs inputs artifacts paths compare codes",
        )?;
        let name = name(&item.key("name"))?;
        if earlier.contains(&name) {
            return Err(item.key("name").bad("a distinct check name"));
        }
        let command = command(&item)?;
        let mut codes = Vec::new();
        if item.has("codes") {
            let field = item.key("codes");
            let Some((tool, args)) = command.argv.split_first() else {
                return Err(field.bad("a BSL analyzer command"));
            };
            let analyzer = std::path::Path::new(tool)
                .file_stem()
                .and_then(std::ffi::OsStr::to_str);
            if !analyzer.is_some_and(|name| name.eq_ignore_ascii_case("bsl-analyzer"))
                || !args.iter().any(|arg| arg == "analyze")
                || !args.iter().any(|arg| arg == "jsonl")
                || item.has("compare")
            {
                return Err(
                    field.bad("additional codes only for bsl-analyzer analyze with JSONL output")
                );
            }
            for entry in items(&field, 1, 64)? {
                let code = entry.text()?;
                if !code.starts_with(|c: char| c.is_ascii_alphabetic())
                    || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    || codes.iter().any(|other| other == code)
                {
                    return Err(entry.bad("a distinct BSL diagnostic identifier"));
                }
                codes.push(code.to_owned());
            }
        }
        let slot = if item.has("slot") {
            let field = item.key("slot");
            Some(slot(&field, field.text()?)?)
        } else {
            None
        };
        let needs = dependencies(&item, &earlier)?;
        let compare_defaults = item.has("compare");
        if compare_defaults && (item.key("compare").text()? != "defaults" || !needs.is_empty()) {
            return Err(item
                .key("compare")
                .bad("defaults on an independent check without needs"));
        }
        let inputs = paths(&item, "inputs")?;
        let artifacts = paths(&item, "artifacts")?;
        let paths = paths(&item, "paths")?;
        earlier.insert(name.clone());
        checks.push(Check {
            name,
            command,
            slot,
            compare_defaults,
            codes,
            needs,
            inputs,
            artifacts,
            paths,
        });
    }
    Ok(checks)
}

impl Profile {
    pub(super) fn validate_slots(&self) -> Result<()> {
        for (i, check) in self.checks.iter().enumerate() {
            if let Some(slot) = check.slot {
                if slot == Slot::Lsp || !self.tools.iter().any(|(key, _)| *key == slot) {
                    return Err(Fault::new(
                        &format!("checks[{i}].slot"),
                        "The check slot is unavailable",
                        "Declare a non-LSP slot in tools and use it here",
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn with_needs(&self, check: &str) -> Vec<&Check> {
        let mut wanted = HashSet::from([check]);
        let mut selected = Vec::new();
        // Every dependency lies earlier, so one reverse pass closes the set.
        for item in self.checks.iter().rev() {
            if wanted.contains(item.name.as_str()) {
                wanted.extend(item.needs.iter().map(String::as_str));
                selected.push(item);
            }
        }
        selected.reverse();
        selected
    }
}
