//! Follow literal script references in the packages used by checks. This is
//! not a shell: never expand variables, substitute commands or run a tool.

use crate::ask::Refusal;
use crate::definitions::{local, sensitive, Denials};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use zodchi_disk::{Kind, Root};
use zodchi_patch::Digest;

/// Track the contents of common helpers as well as guarding all literal
/// paths. A command can also contain plain words, directories and options.
const HELPERS: &[&str] = &[
    "js", "cjs", "mjs", "ts", "cts", "mts", "py", "sh", "ps1", "bsl", "os", "json", "toml",
];

#[derive(Default)]
pub(crate) struct Packages {
    // Package directory to possible script names, grouped before any reads.
    wanted: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Default)]
pub(crate) struct Scripts {
    pub(crate) named: Denials,
    /// Keep consent and edit permissions tied to the same manifest bytes.
    pub(crate) sources: BTreeMap<PathBuf, String>,
}

impl Packages {
    pub(crate) fn add(&mut self, root: &Root, argv: &[String]) -> Result<(), Refusal> {
        let Some((tool, args)) = argv.split_first() else {
            return Ok(());
        };
        let lower = tool.to_ascii_lowercase();
        let tool = lower.strip_suffix(".exe").unwrap_or(&lower);
        if !matches!(tool, "npm" | "npx" | "yarn" | "pnpm" | "bun") {
            return Ok(());
        }
        let mut folder = String::new();
        let mut words = args.iter();
        while let Some(arg) = words.next() {
            if arg == "--" {
                break;
            }
            let (flag, value) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
            if matches!(flag, "--prefix" | "--cwd" | "--dir" | "-C") {
                let invalid = || {
                    Refusal::new(
                        "checks",
                        "the package folder is not a project path",
                        "use a project-relative package folder",
                    )
                };
                let raw = value
                    .or_else(|| words.next().map(String::as_str))
                    .ok_or_else(invalid)?;
                folder = match raw {
                    "." | "./" => String::new(),
                    _ => local(root, "", raw)
                        .ok_or_else(invalid)?
                        .as_str()
                        .to_owned(),
                };
            }
        }
        let names = self.wanted.entry(folder).or_default();
        names.extend(args.iter().cloned());
        if tool == "npm" && (names.contains("t") || names.contains("tst")) {
            names.insert("test".to_owned());
        }
        Ok(())
    }

    pub(crate) fn read(self, root: &Root) -> Result<Scripts, Refusal> {
        let mut result = Scripts::default();
        for (folder, wanted) in self.wanted {
            let path = Path::new(&folder).join("package.json");
            let Some(bytes) = result.source(root, &path)? else {
                continue;
            };
            let broken = |reason: &str| {
                Refusal::new(
                    &path.to_string_lossy(),
                    reason,
                    "review the package manifest before running checks",
                )
            };
            let text =
                std::str::from_utf8(&bytes).map_err(|_| broken("the manifest is not UTF-8"))?;
            let value = zodchi_json::parse(text.trim_start_matches('\u{feff}'), 1_048_576)
                .map_err(|fault| broken(&fault.to_string()))?;
            if let Some(scripts) = value.get("scripts").and_then(Value::as_object) {
                result.follow(root, &folder, scripts, wanted)?;
            }
        }
        Ok(result)
    }
}

impl Scripts {
    fn source(&mut self, root: &Root, path: &Path) -> Result<Option<Vec<u8>>, Refusal> {
        let mut bytes = Vec::new();
        match root.read(path, 1_048_576, &mut bytes) {
            Ok(_) => {
                self.sources
                    .insert(path.to_owned(), Digest::of(&bytes).to_string());
                Ok(Some(bytes))
            }
            Err(fault) if fault.kind == Kind::Missing => Ok(None),
            Err(fault) => Err(Refusal::new(&fault.place, &fault.reason, &fault.next)),
        }
    }

    fn follow(
        &mut self,
        root: &Root,
        folder: &str,
        scripts: &serde_json::Map<String, Value>,
        mut pending: BTreeSet<String>,
    ) -> Result<(), Refusal> {
        let mut seen = BTreeSet::new();
        let mut probed = BTreeSet::new();
        while let Some(name) = pending.pop_first() {
            if !seen.insert(name.clone()) {
                continue;
            }
            // npm automatically runs the pre- and post-hooks of nested scripts too.
            for key in [format!("pre{name}"), format!("post{name}"), name] {
                let Some(text) = scripts.get(&key).and_then(Value::as_str) else {
                    continue;
                };
                let output = generated(text);
                for word in words(text) {
                    if scripts.contains_key(&word) {
                        pending.insert(word.clone());
                    }
                    let Some(path) = local(root, folder, &word) else {
                        continue;
                    };
                    self.named.insert(&path);
                    // Protect the destination too, but do not fingerprint
                    // generated bytes as a helper. Another reference (for
                    // example a post-hook) still binds the exact contents.
                    if output == Some(word.as_str()) {
                        continue;
                    }
                    let helper = path
                        .key()
                        .rsplit_once('.')
                        .is_some_and(|(_, ext)| HELPERS.contains(&ext));
                    if helper
                        && !sensitive(path.as_str())
                        && probed.insert(path.as_str().to_owned())
                    {
                        self.source(root, Path::new(path.as_str()))?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Only recognize an explicit destination of a single, simple build or
/// test command in an output directory already excluded from discovery.
/// Compound scripts, wrappers and ambiguous arguments stay conservative.
fn generated(text: &str) -> Option<&str> {
    if !text
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " ./_-=:\t".contains(c))
    {
        return None;
    }
    let mut args = text.split_ascii_whitespace();
    let flag = match args.next()? {
        "esbuild" => "--outfile=",
        "vitest" if args.next()? == "run" => "--outputFile=",
        _ => return None,
    };
    let mut result = None;
    for arg in args {
        if arg == "--" {
            return None;
        }
        if let Some(path) = arg.strip_prefix(flag) {
            let path = path.strip_prefix("./").unwrap_or(path);
            let (folder, _) = path.split_once('/')?;
            if result.is_some() || !matches!(folder, "dist" | "out" | "build" | "coverage") {
                return None;
            }
            zodchi_patch::RelPath::parse(path).ok()?;
            result = Some(arg);
        }
    }
    result
}

/// Keep quoted paths together, including `--config="a b.json"`. Leave
/// backslashes intact for Windows paths.
pub(crate) fn words(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in text.chars() {
        if quote == Some(c) {
            quote = None;
        } else if quote.is_some() {
            word.push(c);
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
        } else if c.is_whitespace() || "&|;()<>".contains(c) {
            if !word.is_empty() {
                result.push(std::mem::take(&mut word));
            }
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        result.push(word);
    }
    result
}
