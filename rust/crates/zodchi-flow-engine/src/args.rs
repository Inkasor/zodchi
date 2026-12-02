//! The arguments of `zodchi flow code-package`: the supported subset of the JavaScript workflow's arguments, checked
//! before anything is claimed. An option this version does not support is refused, never ignored.

use crate::checks;
use crate::claims::{fold, norm};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub struct Args {
    pub label: String,
    pub brief: String,
    pub repo: String,
    /// The repository path normalized (forward slashes, no dot segments).
    pub repo_norm: String,
    /// The claimed files, relative to the repository, in the case given.
    pub files: Vec<String>,
    pub review_context: Vec<String>,
    pub agent: bool,
    analysis: bool,
    pub wave: bool,
    pub browser: Option<(String, String)>,
    pub isolated: bool,
    /// An explicit base commit for an isolated package (a wave dependent starts
    /// from its integration tip); otherwise the base is HEAD.
    pub base: Option<String>,
    budget: Option<crate::budget::Budget>,
    pub source_run: Option<String>,
    pub continuations: u32,
    pub rounds: u32,
    pub fixes: u32,
    pub setup: Vec<String>,
    pub checks: Vec<String>,
    pub verify: Vec<String>,
    pub verify_names: Vec<String>,
    pub protect: Vec<String>,
    pub allow_check_changes: Vec<String>,
    /// The allowed paths in their first supplied spelling, for display.
    pub allow_check_changes_display: Vec<String>,
    owner_check_changes: HashSet<String>,
    pub models: Map<String, Value>,
    pub extend_claim: bool,
    pub check_timeout_min: f64,
}

pub const BUILTIN_PROTECTED: &[&str] = &[
    "test/",
    "tests/",
    "e2e/",
    ".claude/skills/verify/",
    ".agents/skills/verify/",
    "skills/verify/",
    crate::verify::CONFIG,
    "REVIEW.md",
];

const SUPPORTED: &[&str] = &[
    "label",
    "brief",
    "repo",
    "files",
    "tmp",
    "mode",
    "rounds",
    "fixes",
    "setup",
    "checks",
    "verify",
    "verifyNames",
    "protect",
    "allowCheckChanges",
    "models",
    "commit",
    "extendClaim",
    "checkTimeoutMin",
    "continuations",
    "isolated",
    "budget",
    "sourceRun",
    "reviewContext",
    "reviewRepair",
    "browser",
    "wave",
    "kind",
    "base",
];

const UNSUPPORTED: [(&str, &str); 5] = [
    (
        "hard",
        "use args.kind \"analysis\" to select the hardWriter role",
    ),
    (
        "branch",
        "the run commits on the branch that is checked out; switch to it first",
    ),
    (
        "fixIgnore",
        "add \".agent-tmp/\" to .gitignore and commit it first",
    ),
    (
        "closeShouldFix",
        "nit findings stay in openFindings in this version",
    ),
    ("rerun", "use --resume <run-id> --rerun <step>"),
];

/// A path of the repository, relative to it, in the case given; refuses one outside it.
pub fn rel(repo_norm: &str, path: &str) -> Result<String, String> {
    let s = path.replace('\\', "/");
    let absolute = s.starts_with('/')
        || (s.len() >= 3 && s.as_bytes()[1] == b':' && s.as_bytes()[0].is_ascii_alphabetic());
    let full = norm(&if absolute {
        s.clone()
    } else {
        format!("{repo_norm}/{s}")
    })
    .map_err(|e| e.0)?;
    if fold(repo_norm, &full) == fold(repo_norm, repo_norm) {
        return Err(format!(
            "path {path} is the repository itself, not a file in it"
        ));
    }
    if !fold(repo_norm, &full).starts_with(&(fold(repo_norm, repo_norm) + "/")) {
        return Err(format!("path {path} is outside the repository"));
    }
    Ok(full[repo_norm.len() + 1..].to_string())
}

pub fn commands(value: Option<&Value>, name: &str) -> Result<Vec<String>, String> {
    let list = match value {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(Value::Array(a)) => a.clone(),
        Some(other) => vec![other.clone()],
    };
    let mut out = Vec::new();
    for item in list {
        match &item {
            Value::String(s) if !s.trim().is_empty() => out.push(s.clone()),
            Value::Object(o) => {
                let cmd = o.get("cmd").and_then(Value::as_str).unwrap_or("");
                let pass = o
                    .get("pass")
                    .and_then(Value::as_str)
                    .unwrap_or("exit code 0");
                if cmd.trim().is_empty() || o.keys().any(|k| k != "cmd" && k != "pass") {
                    return Err(format!(
                        "args.{name}: an entry is a command string or {{\"cmd\": ...}}"
                    ));
                }
                if pass != "exit code 0" {
                    return Err(format!("args.{name}: the engine judges a command by its exit code only; \"pass\": {pass:?} is not supported (make the command exit non-zero on failure)"));
                }
                out.push(cmd.to_string());
            }
            _ => {
                return Err(format!(
                    "args.{name}: an entry is a command string or {{\"cmd\": ...}}"
                ))
            }
        }
    }
    Ok(out)
}

fn strings(value: Option<&Value>, name: &str) -> Result<Vec<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or(format!("args.{name} is a list of strings"))
            })
            .collect(),
        Some(_) => Err(format!("args.{name} is a list of strings")),
    }
}

fn count(
    value: Option<&Value>,
    name: &str,
    default: u32,
    min: u32,
    max: u32,
) -> Result<u32, String> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(v) => match v.as_u64() {
            Some(n) if n >= min as u64 && n <= max as u64 => Ok(n as u32),
            _ => Err(format!("args.{name} is a whole number from {min} to {max}")),
        },
    }
}

fn parse_verify_names(value: Option<&Value>) -> Result<Vec<String>, String> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .ok_or("args.verifyNames: expected an array of check names")?;
    let mut seen = HashSet::new();
    entries
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let name = entry
                .as_str()
                .filter(|name| crate::verify::levels::valid_name(name))
                .ok_or_else(|| format!("args.verifyNames: invalid check name at index {i}"))?;
            if !seen.insert(name) {
                return Err(format!(
                    "args.verifyNames: duplicate check name at index {i}"
                ));
            }
            Ok(name.to_owned())
        })
        .collect()
}

#[doc(hidden)]
pub fn preparation_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end_matches(' ')
                .to_ascii_lowercase();
            !part.is_empty()
                && part.len() <= 255
                && part.encode_utf16().count() <= 255
                && part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|c| {
                    c.is_control() || matches!(c, ':' | '\\' | '<' | '>' | '"' | '|' | '?' | '*')
                })
                && !part.eq_ignore_ascii_case(".git")
                && !matches!(
                    stem.as_str(),
                    "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "clock$"
                )
                && !matches!(
                    stem.as_str(),
                    "com¹" | "com²" | "com³" | "lpt¹" | "lpt²" | "lpt³"
                )
                && !(stem.len() == 4
                    && (stem.starts_with("com") || stem.starts_with("lpt"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        })
}

#[doc(hidden)]
pub fn validate_preparation_claims(raw: &Value) -> zodchi_core::util::Result<()> {
    use zodchi_core::util::fail;
    const UNSAFE_PATH: &str = "tests-first: unsafe or duplicate path";
    let files = match raw.get("files") {
        Some(Value::String(path)) => vec![path.as_str()],
        Some(Value::Array(paths)) => paths
            .iter()
            .map(|path| path.as_str().unwrap_or(""))
            .collect(),
        _ => return fail(UNSAFE_PATH),
    };
    if files.iter().any(|path| !preparation_path(path)) {
        return fail(UNSAFE_PATH);
    }
    let mut prefixes = std::collections::BTreeMap::new();
    for path in &files {
        let mut prefix = String::new();
        for component in path
            .split('/')
            .take(path.split('/').count().saturating_sub(1))
        {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            if prefixes
                .insert(prefix.to_lowercase(), prefix.clone())
                .is_some_and(|old| old != prefix)
            {
                return fail(UNSAFE_PATH);
            }
        }
    }
    let mut folded: Vec<_> = files.iter().map(|path| path.to_lowercase()).collect();
    folded.sort();
    if folded.windows(2).any(|pair| pair[0] == pair[1]) {
        return fail(UNSAFE_PATH);
    }
    for path in &folded {
        let prefix = format!("{path}/");
        let index = folded.partition_point(|candidate| candidate < &prefix);
        if folded
            .get(index)
            .is_some_and(|candidate| candidate.starts_with(&prefix))
        {
            return fail(UNSAFE_PATH);
        }
    }
    Ok(())
}

#[doc(hidden)]
pub fn preparation_identifier(text: &str) -> bool {
    let mut bytes = text.bytes();
    !matches!(
        text,
        "_" | "as"
            | "async"
            | "await"
            | "break"
            | "const"
            | "continue"
            | "crate"
            | "dyn"
            | "else"
            | "enum"
            | "extern"
            | "false"
            | "fn"
            | "for"
            | "if"
            | "impl"
            | "in"
            | "let"
            | "loop"
            | "match"
            | "mod"
            | "move"
            | "mut"
            | "pub"
            | "ref"
            | "return"
            | "self"
            | "Self"
            | "static"
            | "struct"
            | "super"
            | "trait"
            | "true"
            | "type"
            | "unsafe"
            | "use"
            | "where"
            | "while"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "macro"
            | "override"
            | "priv"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
            | "try"
            | "gen"
    ) && bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[doc(hidden)]
pub fn preparation_declaration_surface(text: &str) -> bool {
    if text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|word| matches!(word, "true" | "false"))
    {
        return false;
    }
    let mut depth = 0usize;
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().copied().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => depth = depth.saturating_sub(1),
            b'-' if bytes.get(index + 1) != Some(&b'>') => return false,
            b'+' if depth > 0 => return false,
            b'0'..=b'9'
                if depth > 0
                    && index > 0
                    && !bytes[index - 1].is_ascii_alphanumeric()
                    && bytes[index - 1] != b'_' =>
            {
                return false;
            }
            _ => {}
        }
    }
    depth == 0
}

#[doc(hidden)]
pub fn preparation_item_anchor(source: &str, offset: usize, anchor: &str, module: &str) -> bool {
    let bytes = source.as_bytes();
    let end = offset.saturating_add(anchor.len());
    if anchor.is_empty()
        || source.get(offset..end) != Some(anchor)
        || (offset != 0 && bytes[offset - 1] != b'\n')
        || anchor.strip_suffix('\n').unwrap_or(anchor).contains('\n')
        || (end != bytes.len() && !anchor.ends_with('\n'))
    {
        return false;
    }
    let trimmed = anchor.trim_start_matches([' ', '\t']);
    let comment_start = end - trimmed.len();
    let comment_end = offset + anchor.trim_end_matches([' ', '\t', '\r', '\n']).len();
    let mut comment_anchor = false;
    let mut mask = vec![b' '; bytes.len()];
    let body = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut index = source.len() - body.len();
    if let Some(directive) = body.strip_prefix("#!") {
        let next = directive.trim_start();
        if next.starts_with("//") || next.starts_with("/*") {
            return false;
        }
        if !next.starts_with('[') {
            index = source.find('\n').unwrap_or(source.len());
        }
    }
    let mut block = 0usize;
    let mut anchored_block = false;
    let mut quoted = false;
    while index < bytes.len() {
        if block > 0 {
            if bytes.get(index..index + 2) == Some(b"/*") {
                block += 1;
                index += 2;
            } else if bytes.get(index..index + 2) == Some(b"*/") {
                block -= 1;
                index += 2;
                if block == 0 && anchored_block && index == comment_end {
                    comment_anchor = true;
                }
            } else {
                index += 1;
            }
        } else if quoted {
            if bytes[index] == b'\\' {
                index += 2;
            } else {
                if bytes[index] == b'"' {
                    quoted = false;
                }
                index += 1;
            }
        } else if bytes.get(index..index + 2) == Some(b"//") {
            let tail = &bytes[index..];
            if tail.starts_with(b"//!") {
                mask[index] = b'~'; // Inner documentation belongs to the enclosing module.
            } else if tail.starts_with(b"///") && !tail.starts_with(b"////") {
                mask[index] = b'@'; // Outer documentation belongs to the next item.
            } else if index == comment_start {
                comment_anchor = true;
            }
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
        } else if bytes.get(index..index + 2) == Some(b"/*") {
            let tail = &bytes[index..];
            anchored_block = index == comment_start;
            if tail.starts_with(b"/*!") {
                mask[index] = b'~';
            } else if tail.starts_with(b"/**")
                && !tail.starts_with(b"/**/")
                && !tail.starts_with(b"/***")
            {
                mask[index] = b'@';
            }
            anchored_block &= mask[index] == b' ';
            block = 1;
            index += 2;
        } else if bytes[index] == b'r' {
            let mut end = index + 1;
            while bytes.get(end) == Some(&b'#') {
                end += 1;
            }
            if bytes.get(end) == Some(&b'"') {
                let hashes = end - index - 1;
                end += 1;
                let mut closed = false;
                while end < bytes.len() {
                    if bytes[end] == b'"'
                        && bytes
                            .get(end + 1..end + 1 + hashes)
                            .is_some_and(|tail| tail.iter().all(|byte| *byte == b'#'))
                    {
                        index = end + 1 + hashes;
                        closed = true;
                        break;
                    }
                    end += 1;
                }
                if !closed {
                    return false;
                }
            } else if end == index + 2
                && bytes
                    .get(end)
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
            {
                index += 2;
            } else {
                mask[index] = bytes[index];
                index += 1;
            }
        } else if bytes[index] == b'"' {
            quoted = true;
            index += 1;
        } else if bytes[index] == b'\'' {
            if bytes.get(index + 1) == Some(&b'\\') {
                let Some(tail) = bytes.get(index + 3..) else {
                    return false;
                };
                let Some(end) = tail.iter().position(|byte| *byte == b'\'') else {
                    return false;
                };
                if end > 16 || tail[..end].contains(&b'\n') {
                    return false;
                }
                index += end + 4;
            } else if bytes.get(index + 2) == Some(&b'\'') {
                index += 3;
            } else if bytes
                .get(index + 1)
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
            {
                mask[index] = bytes[index];
                index += 1;
            } else {
                let Some(end) = bytes[index + 1..].iter().position(|byte| *byte == b'\'') else {
                    return false;
                };
                if !std::str::from_utf8(&bytes[index + 1..index + 1 + end])
                    .is_ok_and(|value| value.chars().count() == 1)
                {
                    return false;
                }
                index += end + 2;
            }
        } else {
            mask[index] = bytes[index];
            index += 1;
        }
    }
    if block != 0 || quoted || (end != bytes.len() && !comment_anchor) {
        return false;
    }
    let text = String::from_utf8_lossy(&mask);
    let words: Vec<_> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect();
    if words.windows(2).any(|pair| pair == ["mod", module]) {
        return false;
    }
    for attribute in text.split('#').skip(1) {
        let attribute = attribute.trim_start();
        if let Some(attribute) = attribute.strip_prefix('[') {
            let Some((content, _)) = attribute.split_once(']') else {
                return false;
            };
            if content
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == "path")
            {
                return false;
            }
        }
    }
    let mut nesting = Vec::new();
    let mut inner_attribute = false;
    let mut boundary = true;
    for (index, byte) in mask[..end].iter().copied().enumerate() {
        if nesting.is_empty() && byte == b'[' {
            inner_attribute = mask[..index]
                .trim_ascii_end()
                .strip_suffix(b"!")
                .is_some_and(|prefix| prefix.trim_ascii_end().ends_with(b"#"));
        }
        match byte {
            b'{' => nesting.push(b'}'),
            b'(' => nesting.push(b')'),
            b'[' => nesting.push(b']'),
            b'}' | b')' | b']' if nesting.pop() != Some(byte) => return false,
            _ => {}
        }
        if nesting.is_empty() && !byte.is_ascii_whitespace() {
            boundary = matches!(byte, b';' | b'}' | b'~') || (byte == b']' && inner_attribute);
        }
    }
    if !nesting.is_empty() || !boundary {
        return false;
    }
    // A closing brace can also finish part of a declaration, such as a const initializer.
    let rest = text[end..].trim_start();
    let word = rest
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or("");
    rest.is_empty()
        || rest.starts_with('@')
        || rest
            .strip_prefix('#')
            .is_some_and(|tail| tail.trim_start().starts_with('['))
        || matches!(
            word,
            "pub"
                | "fn"
                | "mod"
                | "use"
                | "struct"
                | "enum"
                | "union"
                | "type"
                | "trait"
                | "impl"
                | "extern"
                | "const"
                | "static"
                | "unsafe"
                | "async"
                | "macro_rules"
        )
        || (!word.is_empty() && rest[word.len()..].trim_start().starts_with('!'))
}

#[doc(hidden)]
pub fn preparation_cargo_command(
    command: &str,
    manifest: &str,
    package: &str,
    allow_tests: bool,
) -> bool {
    let words: Vec<_> = command.split(' ').collect();
    if words.len() < 7 || words[0..2] != ["cargo", "test"] {
        return false;
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut tests = std::collections::BTreeSet::new();
    let mut index = 2;
    while index < words.len() {
        let option = words[index];
        if option == "--test" {
            let Some(name) = words.get(index + 1) else {
                return false;
            };
            if !allow_tests
                || name.is_empty()
                || name.len() > 128
                || !name
                    .as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                || !tests.insert(name.to_ascii_lowercase())
            {
                return false;
            }
            index += 2;
            continue;
        }
        if !seen.insert(option) {
            return false;
        }
        match option {
            "--locked"
            | "--lib"
            | "--tests"
            | "--all-targets"
            | "--all-features"
            | "--no-default-features" => index += 1,
            "--manifest-path" | "-p" | "--profile" | "--features" => {
                let Some(value) = words.get(index + 1) else {
                    return false;
                };
                if value.is_empty()
                    || value.starts_with('-')
                    || !value.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b',')
                    })
                    || (option == "--manifest-path" && *value != manifest)
                    || (option == "-p" && *value != package)
                {
                    return false;
                }
                index += 2;
            }
            _ => return false,
        }
    }
    ["--locked", "--manifest-path", "-p"]
        .iter()
        .all(|option| seen.contains(option))
}

#[doc(hidden)]
pub fn preparation_check_id(value: &Value) -> zodchi_core::util::Result<&str> {
    value
        .as_str()
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id.as_bytes()[0].is_ascii_alphanumeric()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
        .ok_or_else(|| zodchi_core::util::GatewayError("tests-first: invalid check ID".into()))
}

#[doc(hidden)]
pub fn preparation_ordinary_metadata(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
}

#[doc(hidden)]
pub fn validate_preparation_cache(
    target: &std::path::Path,
    forbidden: &[&std::path::Path],
) -> zodchi_core::util::Result<()> {
    use zodchi_core::util::fail;
    const INVALID: &str = "tests-first: invalid manifest";
    let fold = |path: &std::path::Path| {
        let text = path.to_string_lossy().replace('\\', "/").to_lowercase();
        #[cfg(windows)]
        {
            if let Some(rest) = text.strip_prefix("//?/unc/") {
                format!("//{rest}")
            } else {
                text.strip_prefix("//?/").unwrap_or(&text).to_string()
            }
        }
        #[cfg(not(windows))]
        {
            text
        }
    };
    let target_name = fold(target);
    if !target.is_absolute()
        || target
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        || target
            .to_string_lossy()
            .replace('\\', "/")
            .split('/')
            .any(|part| part == ".")
        || forbidden.iter().any(|root| {
            let root = fold(root).trim_end_matches('/').to_string();
            target_name == root || target_name.starts_with(&(root + "/"))
        })
    {
        return fail(INVALID);
    }
    let mut existing = false;
    for ancestor in target.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if preparation_ordinary_metadata(&meta) && meta.is_dir() => existing = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return fail(INVALID),
        }
    }
    if !existing {
        return fail(INVALID);
    }
    Ok(())
}

#[doc(hidden)]
pub fn read_preparation_artifact(
    root: &std::path::Path,
    path: &str,
) -> zodchi_core::util::Result<Vec<u8>> {
    use std::io::Read;
    use zodchi_core::util::{fail, GatewayError};
    const ARTIFACT: &str = "tests-first: artifact missing or changed";
    if !preparation_path(path) {
        return fail(ARTIFACT);
    }
    let root = std::path::absolute(root).map_err(|_| GatewayError(ARTIFACT.into()))?;
    for ancestor in root.ancestors() {
        let meta =
            std::fs::symlink_metadata(ancestor).map_err(|_| GatewayError(ARTIFACT.into()))?;
        if !meta.is_dir() || !preparation_ordinary_metadata(&meta) {
            return fail(ARTIFACT);
        }
    }
    let mut current = root;
    for part in path.split('/') {
        current.push(part);
        let meta =
            std::fs::symlink_metadata(&current).map_err(|_| GatewayError(ARTIFACT.into()))?;
        if !preparation_ordinary_metadata(&meta) {
            return fail(ARTIFACT);
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options
        .open(&current)
        .map_err(|_| GatewayError(ARTIFACT.into()))?;
    let meta = file.metadata().map_err(|_| GatewayError(ARTIFACT.into()))?;
    if !meta.is_file() || !preparation_ordinary_metadata(&meta) || meta.len() > 1_048_576 {
        return fail(ARTIFACT);
    }
    let mut bytes = Vec::new();
    file.take(1_048_577)
        .read_to_end(&mut bytes)
        .map_err(|_| GatewayError(ARTIFACT.into()))?;
    if bytes.len() > 1_048_576 {
        return fail(ARTIFACT);
    }
    Ok(bytes)
}

#[doc(hidden)]
pub fn validate_preparation_command(
    role: &str,
    command: &str,
    frozen: Option<&Value>,
    test: Option<&str>,
) -> zodchi_core::util::Result<()> {
    use zodchi_core::util::GatewayError;
    fn invalid() -> GatewayError {
        GatewayError("tests-first: invalid manifest".into())
    }
    fn string(value: &Value) -> zodchi_core::util::Result<&str> {
        value
            .as_str()
            .filter(|text| !text.is_empty())
            .ok_or_else(invalid)
    }
    fn target_name(text: &str) -> bool {
        !text.is_empty() && text.len() <= 128 && text.split("::").all(preparation_identifier)
    }
    let words: Vec<&str> = command.split(' ').collect();
    if words.iter().any(|word| word.is_empty()) {
        return Err(invalid());
    }
    if role == "static" {
        return if words == ["node", "scripts/check.mjs", "tests-first"] {
            Ok(())
        } else {
            Err(invalid())
        };
    }
    let frozen = frozen.ok_or_else(invalid)?;
    if role == "format" {
        return if words.len() == 4
            && words[0..2] == ["rustfmt", "--edition"]
            && matches!(words[2], "2015" | "2018" | "2021" | "2024")
            && !words[3].starts_with('-')
            && Some(words[3]) == frozen["path"].as_str()
        {
            Ok(())
        } else {
            Err(invalid())
        };
    }
    let target = &frozen["target"];
    let manifest = string(&target["manifest"])?;
    let package = string(&target["package"])?;
    let name = string(&target["name"])?;
    let verb = if role == "lint" { "clippy" } else { "test" };
    let mut expected = vec!["cargo", verb, "--locked", "--manifest-path", manifest];
    let index = expected.len();
    if words.get(index) == Some(&"--profile") {
        let profile = *words.get(index + 1).ok_or_else(invalid)?;
        if profile.len() > 64
            || !profile
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            || !profile
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(invalid());
        }
        expected.extend(["--profile", profile]);
    }
    expected.extend(["-p", package]);
    if target["kind"] == "integration" {
        expected.extend(["--test", name]);
    } else if role == "lint" {
        match words.get(expected.len()) {
            Some(&"--tests") => expected.push("--tests"),
            Some(&"--all-targets") => expected.push("--all-targets"),
            _ => return Err(invalid()),
        }
    } else {
        expected.push("--lib");
    }
    match role {
        "compile" => expected.push("--no-run"),
        "lint" => expected.extend(["--", "-D", "warnings"]),
        "fixture" | "expectedRed" => {
            let test = test.filter(|test| target_name(test)).ok_or_else(invalid)?;
            expected.extend([test, "--", "--exact"]);
        }
        _ => return Err(invalid()),
    }
    if words != expected {
        return Err(invalid());
    }
    Ok(())
}

#[doc(hidden)]
pub fn validate_preparation_prior(
    entries: &std::collections::BTreeMap<String, (String, String)>,
    path: &str,
    expected: &str,
) -> zodchi_core::util::Result<()> {
    use zodchi_core::util::fail;
    const PRIOR: &str = "tests-first: prior blob does not match";
    const UNSAFE_PATH: &str = "tests-first: unsafe or duplicate path";
    if !preparation_path(path) {
        return fail(UNSAFE_PATH);
    }
    for (name, (mode, _)) in entries {
        if name.to_lowercase() == path.to_lowercase() && name != path {
            return fail(UNSAFE_PATH);
        }
        let mut prefix = String::new();
        let parts: Vec<_> = path.split('/').collect();
        for part in parts.iter().take(parts.len() - 1) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if name.to_lowercase() == prefix.to_lowercase() && (name != &prefix || mode != "040000")
            {
                return fail(UNSAFE_PATH);
            }
        }
    }
    match entries.get(path) {
        Some((mode, id)) if (mode == "100644" || mode == "100755") && id == expected => Ok(()),
        None if expected == "absent" => Ok(()),
        _ => fail(PRIOR),
    }
}

#[doc(hidden)]
pub fn preparation_git_bytes(
    git: &crate::git::Git,
    command: &[&str],
) -> zodchi_core::util::Result<Vec<u8>> {
    let environment = [
        ("GIT_NO_LAZY_FETCH", "1".into()),
        ("GIT_OPTIONAL_LOCKS", "0".into()),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES", "".into()),
    ];
    let output = git.output(command, &environment, None)?;
    if !output.status.success() {
        return Err(preparation_invalid());
    }
    Ok(output.stdout)
}

#[doc(hidden)]
pub fn preparation_git_text(
    git: &crate::git::Git,
    command: &[&str],
) -> zodchi_core::util::Result<String> {
    let bytes = preparation_git_bytes(git, command)?;
    let text = String::from_utf8(bytes).map_err(|_| preparation_invalid())?;
    Ok(text.trim_end_matches(['\r', '\n']).to_string())
}

fn preparation_invalid() -> zodchi_core::util::GatewayError {
    zodchi_core::util::GatewayError("tests-first: invalid manifest".into())
}

#[doc(hidden)]
pub fn preparation_object<'a>(
    value: &'a Value,
    keys: &[&str],
) -> zodchi_core::util::Result<&'a serde_json::Map<String, Value>> {
    value
        .as_object()
        .filter(|object| object.keys().all(|key| keys.contains(&key.as_str())))
        .ok_or_else(preparation_invalid)
}

#[doc(hidden)]
pub fn preparation_array(value: &Value) -> zodchi_core::util::Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .filter(|items| items.len() <= 16)
        .ok_or_else(preparation_invalid)
}

#[doc(hidden)]
pub fn preparation_string(value: &Value) -> zodchi_core::util::Result<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .ok_or_else(preparation_invalid)
}

// Match the first TOML key component. A dotted key or an inline table can define
// the library just as a bracketed table header can.
fn preparation_lib_key(input: &str) -> bool {
    let first = input.split(['.', ']', '=']).next().unwrap_or("").trim();
    if matches!(first, "lib" | "'lib'" | "\"lib\"") {
        return true;
    }
    if !first.starts_with('"') || !first.contains('\\') {
        return false;
    }
    // Only ASCII escapes can spell "lib". Normalize their TOML widths for JSON decoding.
    let basic = first.replace("\\U0000", "\\u").replace("\\x", "\\u00");
    serde_json::from_str::<String>(&basic).is_ok_and(|name| name == "lib")
}

fn preparation_has_lib_table(text: &str) -> bool {
    let mut root = true;
    let mut depth = 0usize;
    for raw in text.lines() {
        let line = raw.trim_start();
        if depth == 0 {
            if line.starts_with('[') {
                if preparation_lib_key(line.trim_start_matches('[')) {
                    return true;
                }
                root = false;
                continue;
            }
            if root && preparation_lib_key(line) {
                return true;
            }
        }
        // Brackets in a multiline value do not start a table. Multiline strings
        // have already been refused, so quotes only span the current line.
        let mut quote = None;
        let mut bytes = line.bytes();
        while let Some(byte) = bytes.next() {
            match (quote, byte) {
                (Some(b'"'), b'\\') => {
                    bytes.next();
                }
                (Some(delimiter), b) if b == delimiter => quote = None,
                (None, b'\'' | b'"') => quote = Some(byte),
                (None, b'#') => break,
                (None, b'[' | b'{') => depth += 1,
                (None, b']' | b'}') => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    false
}

#[doc(hidden)]
pub fn validate_preparation_cargo_manifest(
    text: &str,
    package: &str,
    test: &str,
    integration: bool,
) -> zodchi_core::util::Result<()> {
    use zodchi_core::util::{fail, GatewayError};
    const INVALID: &str = "tests-first: invalid manifest";
    fn invalid() -> GatewayError {
        GatewayError(INVALID.into())
    }
    if text.contains("\"\"\"") || text.contains("'''") {
        return fail(INVALID);
    }
    if !integration && preparation_has_lib_table(text.trim_start_matches('\u{feff}')) {
        return fail(INVALID);
    }
    let mut section = String::new();
    let mut package_name = None;
    let mut auto = None;
    let mut test_name: Option<String> = None;
    let mut test_path: Option<String> = None;
    let mut in_test = false;
    let mut array_open = false;
    let finish_test =
        |name: &Option<String>, path: &Option<String>| -> zodchi_core::util::Result<()> {
            if path.as_deref().is_some_and(|path| !preparation_path(path))
                || integration
                    && (name
                        .as_deref()
                        .is_none_or(|name| name.eq_ignore_ascii_case(test))
                        || path.as_deref().is_some_and(|path| {
                            path.to_lowercase() == format!("tests/{test}.rs").to_lowercase()
                        }))
            {
                return fail(INVALID);
            }
            Ok(())
        };
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if array_open {
            if line == "]" {
                array_open = false;
            } else if line.contains(']') || line.starts_with('[') {
                return fail(INVALID);
            }
            continue;
        }
        if line.starts_with('[') {
            if in_test {
                finish_test(&test_name, &test_path)?;
                test_name = None;
                test_path = None;
            }
            let normalized: String = line.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            if normalized.contains(['"', '\''])
                && (normalized.contains("test") || normalized.contains("package"))
            {
                return fail(INVALID);
            }
            in_test = normalized == "[[test]]";
            section = normalized;
            continue;
        }
        let Some((field_name, value)) = line.split_once('=') else {
            if section == "[package]" || in_test {
                return fail(INVALID);
            }
            continue;
        };
        let field_name = field_name.trim();
        let value = value.trim();
        let plain = field_name.trim_matches(['"', '\'']);
        if section.is_empty() && (plain == "test" || plain.starts_with("test.")) {
            return fail(INVALID);
        }
        if (section == "[package]" || in_test)
            && (field_name.contains(['"', '\''])
                || (field_name.contains('.')
                    && ["name", "autotests", "path"].iter().any(|sensitive| {
                        plain == *sensitive || plain.starts_with(&format!("{sensitive}."))
                    })))
        {
            return fail(INVALID);
        }
        let literal = || {
            value
                .strip_prefix('"')
                .and_then(|text| text.strip_suffix('"'))
                .filter(|text| !text.contains(['"', '\\']))
        };
        if (section == "[package]" || in_test)
            && !matches!(field_name, "name" | "autotests" | "path")
            && value.starts_with('[')
            && !value.ends_with(']')
        {
            if value.contains(']') {
                return fail(INVALID);
            }
            array_open = true;
            continue;
        }
        if section == "[package]" && field_name == "name" {
            if package_name
                .replace(literal().ok_or_else(invalid)?)
                .is_some()
            {
                return fail(INVALID);
            }
        } else if section == "[package]" && field_name == "autotests" {
            if auto.replace(value).is_some()
                || (integration && value != "true")
                || (!integration && !matches!(value, "true" | "false"))
            {
                return fail(INVALID);
            }
        } else if in_test && matches!(field_name, "name" | "path") {
            let value = literal().ok_or_else(invalid)?.to_string();
            let slot = if field_name == "name" {
                &mut test_name
            } else {
                &mut test_path
            };
            if slot.replace(value).is_some() {
                return fail(INVALID);
            }
        }
    }
    if array_open {
        return fail(INVALID);
    }
    if in_test {
        finish_test(&test_name, &test_path)?;
    }
    if package_name != Some(package) {
        return fail(INVALID);
    }
    Ok(())
}

pub fn parse_for_preparation(raw: &Value) -> Result<(Args, &Value), String> {
    let manifest = raw
        .get("testsFirst")
        .filter(|value| value.is_object())
        .ok_or("tests-first: invalid manifest")?;
    let mut stripped = raw.clone();
    stripped.as_object_mut().unwrap().remove("testsFirst");
    Ok((parse(&stripped)?, manifest))
}

pub fn parse(a: &Value) -> Result<Args, String> {
    let Some(o) = a.as_object() else {
        return Err("the args are a JSON object".into());
    };
    if o.contains_key("testsFirst") {
        return Err("args.testsFirst: use the tests-first preparation entry point".into());
    }
    for (k, why) in UNSUPPORTED {
        if o.get(k).is_some_and(|v| !v.is_null() && v != &json!(false)) {
            return Err(format!(
                "args.{k} is not supported by zodchi flow code-package v1: {why}"
            ));
        }
    }
    for k in o.keys() {
        if !SUPPORTED.contains(&k.as_str()) && !UNSUPPORTED.iter().any(|(u, _)| u == k) {
            return Err(format!(
                "args.{k} is not an option of zodchi flow code-package v1"
            ));
        }
    }
    match o.get("reviewRepair") {
        None | Some(Value::Null | Value::Bool(false)) => {}
        Some(Value::Bool(true)) => {
            return Err(
                "args.reviewRepair is not available in this build; omit it or set it to false"
                    .into(),
            );
        }
        Some(_) => return Err("args.reviewRepair is true or false".into()),
    }
    let text = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    for k in ["label", "brief", "repo"] {
        if text(k).trim().is_empty() {
            return Err(format!("code-package needs args.{k}"));
        }
    }
    let label = text("label");
    if label.len() > 40
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(
            "args.label may hold letters, digits, \".\", \"_\" and \"-\" only, at most 40".into(),
        );
    }
    let agent = match o.get("mode").filter(|v| !v.is_null()) {
        None => false,
        Some(mode) if mode == "expert" => false,
        Some(mode) if mode == "agent" => true,
        Some(_) => return Err("args.mode is \"expert\" or \"agent\"".into()),
    };
    let analysis = match o.get("kind") {
        None => false,
        Some(kind) if kind == "code" => false,
        Some(kind) if kind == "analysis" => true,
        Some(_) => return Err("args.kind is \"analysis\" or \"code\"".into()),
    };
    let browser = match o.get("browser") {
        None | Some(Value::Null) => None,
        Some(Value::Object(b))
            if agent && b.keys().all(|k| k == "variable" || k == "executable") =>
        {
            let variable = b
                .get("variable")
                .map_or(Some(checks::DEFAULT_BROWSER_VARIABLE), Value::as_str)
                .unwrap_or("");
            let path = b.get("executable").and_then(Value::as_str).unwrap_or("");
            if !checks::valid_browser_variable(variable) {
                return Err(
                    "args.browser.variable must be a distinct uppercase environment variable name"
                        .into(),
                );
            }
            if !std::path::Path::new(path).is_absolute() {
                return Err("args.browser.executable must be an absolute path".into());
            }
            Some((variable.to_string(), path.to_string()))
        }
        _ => {
            return Err(
                "args.browser is an agent-mode object with executable and optional variable".into(),
            )
        }
    };
    if !agent
        && o.get("continuations")
            .is_some_and(|v| !v.is_null() && v != &json!(false))
    {
        return Err("args.continuations applies to agent mode".into());
    }
    let setup = commands(o.get("setup"), "setup")?;
    if !agent && !setup.is_empty() {
        return Err("args.setup applies to agent mode".into());
    }
    if o.get("commit").is_some_and(|v| v != &json!(true)) {
        return Err("args.commit: only true is supported; the engine commits each checked round (it never pushes)".into());
    }
    let repo = text("repo");
    let repo_abs = std::path::absolute(&repo).map_err(|e| format!("args.repo: {e}"))?;
    let repo_norm = norm(&repo_abs.display().to_string()).map_err(|e| e.0)?;
    let mut files: Vec<String> = Vec::new();
    for f in strings(o.get("files"), "files")? {
        let r = rel(&repo_norm, &f)?;
        if !files.iter().any(|x| x.to_lowercase() == r.to_lowercase()) {
            files.push(r);
        }
    }
    if files.is_empty() {
        return Err("code-package needs args.files: the files the package may change".into());
    }
    let mut review_context = strings(o.get("reviewContext"), "reviewContext")?;
    if review_context
        .iter()
        .any(|path| !crate::review_source::source_path(path))
    {
        return Err(
            "args.reviewContext needs relative paths to regular, non-credential Git source files."
                .into(),
        );
    }
    review_context.sort();
    review_context.dedup();
    let protect = strings(o.get("protect"), "protect")?
        .iter()
        .map(|p| rel(&repo_norm, p).map(|r| r.to_lowercase()))
        .collect::<Result<Vec<_>, _>>()?;
    let allow_raw = match o.get("allowCheckChanges") {
        Some(Value::Object(m)) => m.keys().cloned().collect(),
        Some(Value::Bool(_)) => {
            return Err(
                "args.allowCheckChanges needs exact paths, for example [\"tests/math.mjs\"]."
                    .into(),
            )
        }
        other => strings(other, "allowCheckChanges")?,
    };
    let allowed_paths = allow_raw
        .iter()
        .map(|p| rel(&repo_norm, p))
        .collect::<Result<Vec<_>, _>>()?;
    let allow_check_changes: Vec<String> = allowed_paths.iter().map(|p| p.to_lowercase()).collect();
    let mut seen = HashSet::new();
    let allow_check_changes_display = allowed_paths
        .into_iter()
        .filter(|p| seen.insert(p.to_lowercase()))
        .collect();
    let models = match o.get("models") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err("args.models is an object of roles".into()),
    };
    if o.get("extendClaim").is_some_and(|v| !v.is_boolean()) {
        return Err("args.extendClaim is true or false".into());
    }
    if o.get("isolated").is_some_and(|v| !v.is_boolean()) {
        return Err("args.isolated is true or false".into());
    }
    if o.get("wave").is_some_and(|v| !v.is_boolean()) {
        return Err("args.wave is true or false".into());
    }
    let isolated = o.get("isolated") == Some(&json!(true));
    let source_run = o
        .get("sourceRun")
        .map(|v| {
            v.as_str()
                .filter(|id| crate::journal::is_run_id(id))
                .map(String::from)
                .ok_or("args.sourceRun is a code-package run ID")
        })
        .transpose()?;
    if source_run.is_some() && !isolated {
        return Err("args.sourceRun needs isolated mode for the retained candidate".into());
    }
    let base = o
        .get("base")
        .map(|v| {
            v.as_str()
                .filter(|id| {
                    matches!(id.len(), 40 | 64)
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .map(String::from)
                .ok_or("args.base is a full commit id")
        })
        .transpose()?;
    if base.is_some() && !isolated {
        return Err("args.base needs isolated mode: the target branch stays where it is".into());
    }
    let check_timeout_min = match o.get("checkTimeoutMin") {
        None | Some(Value::Null) => 60.0,
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && n > 0.0 && n <= 600.0 => n,
            _ => return Err("args.checkTimeoutMin is a number of minutes up to 600".into()),
        },
    };
    Ok(Args {
        label,
        brief: text("brief"),
        repo: repo_abs.display().to_string(),
        repo_norm,
        files,
        review_context,
        agent,
        analysis,
        wave: o.get("wave") == Some(&json!(true)),
        browser,
        isolated,
        base,
        budget: o
            .get("budget")
            .map(crate::budget::Budget::parse)
            .transpose()?,
        source_run,
        continuations: if agent {
            count(o.get("continuations"), "continuations", 2, 0, 32)?
        } else {
            0
        },
        rounds: count(o.get("rounds"), "rounds", 3, 1, 10)?,
        fixes: count(o.get("fixes"), "fixes", 1, 0, 5)?,
        setup,
        checks: commands(o.get("checks"), "checks")?,
        verify: commands(o.get("verify"), "verify")?,
        verify_names: parse_verify_names(o.get("verifyNames"))?,
        protect,
        allow_check_changes,
        allow_check_changes_display,
        owner_check_changes: HashSet::new(),
        models,
        extend_claim: o.get("extendClaim") == Some(&json!(true)),
        check_timeout_min,
    })
}

impl Args {
    #[doc(hidden)]
    pub fn budget(&self) -> Option<crate::budget::Budget> {
        self.budget
    }

    pub fn writer_role(&self) -> &'static str {
        if self.analysis {
            "hardWriter"
        } else if self.agent {
            "writer"
        } else {
            crate::models::WRITER_ROLE
        }
    }

    pub fn mode(&self) -> &'static str {
        if self.agent {
            "agent"
        } else {
            "expert"
        }
    }

    #[doc(hidden)]
    pub fn protected_paths(&self) -> Vec<&str> {
        let mut paths: Vec<&str> = BUILTIN_PROTECTED.to_vec();
        paths.push(crate::catalog::PROJECT);
        paths.extend(self.protect.iter().map(String::as_str));
        paths
    }

    #[doc(hidden)]
    pub fn allow_owner_check_changes(&mut self, events: &[Value]) {
        let repo = &self.repo_norm;
        self.owner_check_changes.extend(
            crate::journal::scope_approvals(events)
                .flat_map(|approval| {
                    approval
                        .get("allowCheckChanges")
                        .unwrap_or(&approval["files"])
                        .as_array()
                        .into_iter()
                        .flatten()
                })
                .filter_map(Value::as_str)
                .map(|path| fold(repo, path)),
        );
    }
}

/// Protected checks: an existing file under test/, tests/, e2e/ or .claude/skills/verify/, REVIEW.md, or under a
/// path of args.protect, excluding the exact paths approved by the owner during this run.
pub fn is_protected(args: &Args, rel_path: &str) -> bool {
    if args
        .owner_check_changes
        .contains(&fold(&args.repo_norm, rel_path))
    {
        return false;
    }
    let l = rel_path.to_lowercase();
    let dirs: Vec<&str> = l.split('/').collect();
    dirs[..dirs.len() - 1]
        .iter()
        .any(|d| ["test", "tests", "e2e"].contains(d))
        || l == "review.md"
        || is_project_configuration(&l)
        || l.starts_with(".agents/skills/verify/")
        || l.starts_with("skills/verify/")
        || l.starts_with(".claude/skills/verify/")
        || args
            .protect
            .iter()
            .any(|p| l == *p || l.starts_with(&format!("{p}/")))
}

pub fn is_project_configuration(path: &str) -> bool {
    [crate::verify::CONFIG, crate::catalog::PROJECT]
        .iter()
        .any(|file| path.eq_ignore_ascii_case(file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn inline_anchor_marks_a_module_item_boundary() {
        let anchor = "// register here\n";
        for (source, accepted) in [
            ("// register here\npub struct Next;\n", true),
            ("fn helper() {}\n// register here\nfn next() {}\n", true),
            ("fn helper() {\n// register here\n}\n", false),
            ("/*\n// register here\n*/\n", false),
            ("const TEXT: &str = r#\"\n// register here\n\"#;\n", false),
            ("#[cfg(any())]\n// register here\nmod other;\n", false),
            ("pub\n// register here\nfn helper() {}\n", false),
            ("const N: usize = { 1 }\n// register here\n;\n", false),
        ] {
            let offset = source.find(anchor).unwrap();
            assert_eq!(
                preparation_item_anchor(source, offset, anchor, "companion"),
                accepted,
                "{source:?}"
            );
        }
        let unfinished = "pub fn helper() { let _ = 1;\n";
        let block = " /* register here */ \n";
        assert!(preparation_item_anchor(
            &format!("{block}pub struct Next;\n"),
            0,
            block,
            "companion"
        ));
        assert!(!preparation_item_anchor(
            &format!("{unfinished}}}\n"),
            0,
            unfinished,
            "companion"
        ));
        assert!(!preparation_item_anchor(
            unfinished,
            0,
            unfinished,
            "companion"
        ));
        for last in ["}\n", "}"] {
            let prefix = "fn helper() {\n";
            assert!(preparation_item_anchor(
                &format!("{prefix}{last}"),
                prefix.len(),
                last,
                "companion"
            ));
        }
    }

    #[test]
    fn only_inline_targets_refuse_library_tables() {
        let package = "[package]\nname = \"fixture\"\n";
        for declaration in [
            "[lib]\npath = 'src/other.rs'",
            "[ 'lib' ]\ntest = false",
            "[ \"lib\" ] # explicit library",
            r#"["\u006ci\U00000062"]"#,
            "lib . path = 'src/other.rs'",
            "'lib' = { test = false }",
            "other = [\n['entry'],\n]\n'lib'.path = 'src/other.rs'",
            "\u{feff}[\"lib\"]",
        ] {
            let manifest = format!("{declaration}\n{package}");
            assert!(
                validate_preparation_cargo_manifest(&manifest, "fixture", "sample", false).is_err()
            );
        }
        for table in ["[lib]", "['lib']", "[\"lib\"]"] {
            let manifest = format!("{package}{table}\npath = 'src/other.rs'\n");
            assert!(
                validate_preparation_cargo_manifest(&manifest, "fixture", "sample", true).is_ok()
            );
        }
        let manifest = format!("{package}[dependencies.lib]\nversion = '1'\n");
        assert!(validate_preparation_cargo_manifest(&manifest, "fixture", "sample", false).is_ok());
    }

    #[test]
    fn inline_lint_checks_the_companion() {
        use std::{fs, path::PathBuf, process::Command};

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let path =
            std::env::temp_dir().join(format!("zodchi-inline-{:032x}", rand::random::<u128>()));
        fs::create_dir(&path).unwrap();
        let root = Fixture(path);
        fs::create_dir(root.0.join("src")).unwrap();
        fs::write(
            root.0.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[workspace]\n",
        )
        .unwrap();
        fs::write(
            root.0.join("Cargo.lock"),
            "version = 4\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(root.0.join("src/lib.rs"), "#[cfg(test)]\nmod companion;\n").unwrap();
        fs::write(
            root.0.join("src/companion.rs"),
            "#[test]\nfn companion() { let _ = 1_i32 as i32; }\n",
        )
        .unwrap();

        let frozen = json!({"target": {"kind": "inline", "manifest": "Cargo.toml", "package": "fixture", "name": "companion"}});
        let run = |role, command: &str| {
            validate_preparation_command(role, command, Some(&frozen), None).unwrap();
            let mut words = command.split(' ');
            Command::new(words.next().unwrap())
                .args(words)
                .current_dir(&root.0)
                .env("CARGO_TARGET_DIR", root.0.join("target"))
                .output()
                .unwrap()
        };
        let compile = run(
            "compile",
            "cargo test --locked --manifest-path Cargo.toml -p fixture --lib --no-run",
        );
        assert!(
            compile.status.success(),
            "{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let lint = "cargo clippy --locked --manifest-path Cargo.toml -p fixture";
        let ordinary = format!("{lint} --lib -- -D warnings");
        assert!(validate_preparation_command("lint", &ordinary, Some(&frozen), None).is_err());
        for selector in ["--tests", "--all-targets"] {
            let output = run("lint", &format!("{lint} {selector} -- -D warnings"));
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            assert!(
                diagnostic.contains("unnecessary_cast") && diagnostic.contains("companion.rs"),
                "{diagnostic}"
            );
        }
    }

    #[test]
    fn allowed_check_paths_preserve_first_spelling_for_display() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let raw = json!({
            "label": "paths", "brief": "brief.md", "repo": repo, "files": ["Cargo.toml"],
            "allowCheckChanges": ["test\\MixedCase.test.mjs", "TEST/mixedcase.test.mjs", "tests/Other.rs"]
        });
        let args = parse(&raw).unwrap();
        assert_eq!(
            args.allow_check_changes,
            [
                "test/mixedcase.test.mjs",
                "test/mixedcase.test.mjs",
                "tests/other.rs"
            ]
        );
        assert_eq!(
            args.allow_check_changes_display,
            ["test/MixedCase.test.mjs", "tests/Other.rs"]
        );
    }

    #[test]
    fn allowed_check_paths_display_lowercase_when_only_that_spelling_is_available() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let raw = json!({
            "label": "paths", "brief": "brief.md", "repo": repo, "files": ["Cargo.toml"],
            "allowCheckChanges": ["test/mixedcase.test.mjs"]
        });
        let args = parse(&raw).unwrap();
        assert_eq!(args.allow_check_changes_display, args.allow_check_changes);
    }

    #[test]
    fn parses_browser_variable_names() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut raw = json!({
            "label": "browser", "brief": "brief.md", "repo": repo, "files": ["Cargo.toml"],
            "mode": "agent", "browser": { "executable": repo.join("Cargo.toml") }
        });
        assert_eq!(
            parse(&raw).unwrap().browser.unwrap().0,
            "ZODCHI_ACCEPTANCE_CHROMIUM"
        );

        for (variable, accepted) in checks::browser_variable_cases() {
            raw["browser"]["variable"] = json!(variable);
            let result = parse(&raw);
            assert_eq!(result.is_ok(), accepted, "{variable:?}: {result:?}");
            if let Ok(args) = result {
                assert_eq!(args.browser.unwrap().0, variable);
            }
        }
    }
}
