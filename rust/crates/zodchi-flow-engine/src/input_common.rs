//! Shared workflow input digests, privacy screening and recorded owner context.

mod repo_private_words;

use crate::{checks, journal::Journal};
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine,
};
use regex::Regex;
use serde_json::Value;
use std::fs;
use std::ops::{ControlFlow, Range};
use std::path::PathBuf;
use std::sync::LazyLock;
use zodchi_core::config::Config;
use zodchi_core::util::{fail, Result};

pub fn args_digest(raw: &Value) -> String {
    let mut canonical = raw.clone();
    canonical.sort_all_objects();
    zodchi_core::util::sha256_hex(canonical.to_string())
}

pub fn args_match(inputs: &Value, raw: &Value) -> bool {
    match inputs["argsSha256"].as_str() {
        Some(digest) => args_digest(raw) == digest,
        None => raw == &inputs["args"],
    }
}

pub fn places(cfg: &Config, sources: &[Value]) -> Vec<(String, &'static str)> {
    let mut places = vec![(cfg.home.to_string_lossy().into_owned(), "<zodchi-home>")];
    for source in sources {
        if let Some(root) = source["root"].as_str() {
            places.push((root.to_string(), "<repo>"));
        }
    }
    for name in ["HOME", "USERPROFILE"] {
        if let Ok(path) = std::env::var(name) {
            places.push((path, "<home>"));
        }
    }
    places
}

pub fn scrub(config: &Config, raw: &str, places: &[(String, &str)]) -> Result<String> {
    Ok(Scrubber::new(config)?.text(raw, places))
}

#[derive(Clone)]
pub struct Scrubber {
    words: Vec<String>,
}

pub(crate) const PRIVATE_WITHHELD: &str = "[private text removed]";
pub const TASK_SCREENING_STEP: &str = "task screening";
const PRIVATE_KEY_MARKER: &str = r"(?i)-----(BEGIN|END) (?:[A-Z0-9-]+ )*PRIVATE KEY-----";
// Only user info in the authority counts. The path and query may contain an @.
const CREDENTIAL_URL: &str = concat!(r"[A-Za-z][A-Za-z0-9+.-]*:", r"//[^\s/?#@]+@[^\s/?#@]+");
const INPUT_QUOTED: &str = r#"(?:br|rb|fr|rf|[bruf])?(?P<quoted>"(?:\\.|[^"\\\r\n])*"|'(?:\\.|[^'\\\r\n])*'|`(?:\\.|[^`\\\r\n])*`)"#;
const AUTHORIZATION_VALUE: &str = r"[A-Za-z0-9._~+/-]{8,}={0,2}";
const IDENTIFIER: &str = r"(?:r#)?[$_\p{XID_Start}][$\p{XID_Continue}]*";

#[derive(Clone, Copy)]
pub enum Withholding {
    PrivateWord,
    KeyBlock,
    KeyOrShape,
    Value,
}

impl Withholding {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::PrivateWord => "private-word",
            Self::KeyBlock | Self::KeyOrShape | Self::Value => "credential",
        }
    }

    pub fn allows_input_exception(&self) -> bool {
        matches!(self, Self::KeyOrShape | Self::Value)
    }

    pub fn marker(&self) -> &'static str {
        match self {
            Self::PrivateWord | Self::KeyBlock | Self::KeyOrShape => PRIVATE_WITHHELD,
            Self::Value => checks::WITHHELD_LINE,
        }
    }
}

struct SecretPatterns {
    answer: Regex,
    option: Regex,
    raw_start: Regex,
    after_raw: Regex,
    input_shapes: Regex,
    shapes: Regex,
    input_setting: Regex,
    input_reversed: Regex,
    input_operands: Regex,
    input_raw_left: Regex,
    input_after_raw_left: Regex,
}

/// Safe metadata for one withheld input line. Columns are one-based Unicode scalars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreeningMatch {
    pub line: usize,
    pub column_start: usize,
    pub column_end: usize,
    pub class: &'static str,
    pub rule_id: &'static str,
    pub label: Option<String>,
    pub mask: Option<&'static str>,
}

pub const SCREENING_MASK: &str = "[redacted]";

// Only recognize an entire prose description; interpolation and code stay screened.
fn documentation_header(line: &str) -> bool {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)\bauthoriz",
            r"ation[ \t]*:[ \t]*bear",
            r"er[ \t]+(?P<tail>.+)$"
        ))
        .expect("constant documentation header pattern")
    });
    let Some(capture) = HEADER.captures(line) else {
        return false;
    };
    let tail = capture["tail"].trim();
    if line.contains(['$', '{', '}', '"', '`', '=']) {
        return false;
    }
    let prose = tail
        .strip_prefix('<')
        .and_then(|tail| tail.strip_suffix('>'))
        .unwrap_or(tail);
    if Scrubber::secret_patterns().shapes.is_match(prose)
        || looks_like_input_secret(prose, false)
        || opaque_bare_value(prose, false)
    {
        return false;
    }
    prose.split_whitespace().count() >= 2
        && prose
            .chars()
            .all(|c| c.is_alphabetic() || c.is_whitespace() || "'-.,".contains(c))
}

fn bracketed_header_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)\bauthoriz",
            r"ation[ \t]*:[ \t]*bear",
            r"er[ \t]+<(?P<value>[^<>\r\n]+)>"
        ))
        .expect("constant bracketed header pattern")
    });
    HEADER
        .captures_iter(text)
        .filter_map(|capture| capture.get(0).map(|header| header.range()))
}

fn in_documentation_header(text: &str, range: &Range<usize>) -> bool {
    let start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let end = text[range.end..]
        .find('\n')
        .map_or(text.len(), |i| range.end + i);
    let line = &text[start..end];
    if !documentation_header(line) {
        return false;
    }
    let lower = line.to_ascii_lowercase();
    let name = concat!("authoriz", "ation");
    lower
        .find(name)
        .is_some_and(|at| range.start >= start + at.saturating_sub(1) && range.end > start + at)
}

fn interpolated_header_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut offset = 0;
    text.split_inclusive('\n').filter_map(move |original| {
        let start = offset;
        offset += original.len();
        let line = original.trim_end_matches(['\r', '\n']);
        let lower = line.to_ascii_lowercase();
        let header = concat!("authoriz", "ation");
        let scheme = concat!("bear", "er");
        (lower.contains(header)
            && lower.contains(scheme)
            && (line.contains('{') || line.contains('$') || line.contains("%s")))
        .then_some(start..start + line.len())
    })
}

fn matched_ranges<'a>(
    pattern: &'a Regex,
    text: &'a str,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let mut at = 0;
    // Reuse a trailing delimiter when it is also the boundary before the next value.
    std::iter::from_fn(move || {
        let matched = pattern.find_at(text, at)?;
        let (last, _) = matched.as_str().char_indices().next_back()?;
        at = if last == 0 {
            matched.end()
        } else {
            matched.start() + last
        };
        Some(matched.range())
    })
}

fn raw_literal<'a>(text: &'a str, hashes: &str) -> Option<(&'a str, usize)> {
    let closing = format!("\"{hashes}");
    let end = text.find(&closing)?;
    Some((&text[..end], end + closing.len()))
}

fn reference_syntax(value: &str) -> bool {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"\A{IDENTIFIER}(?:(?:::?|\.){IDENTIFIER})*(?:::)?\z"
        ))
        .expect("constant identifier and member reference pattern")
    });
    REFERENCE.is_match(value)
}

fn opaque_bare_value(value: &str, allow_letter_only_base64: bool) -> bool {
    let bytes = value.as_bytes();
    let mixed = value.chars().count() >= 20
        && value.chars().all(char::is_alphanumeric)
        && value.chars().any(char::is_alphabetic)
        && value.chars().any(char::is_numeric);
    if mixed || (bytes.len() >= 24 && bytes.iter().all(u8::is_ascii_hexdigit)) {
        return true;
    }
    // A long letters-only identifier can decode as base64.
    bytes.len() >= 24
        && (allow_letter_only_base64
            || bytes
                .iter()
                .any(|&byte| byte.is_ascii_digit() || matches!(byte, b'+' | b'/')))
        && {
            let engine = if value.ends_with('=') {
                &STANDARD
            } else {
                &STANDARD_NO_PAD
            };
            engine.decode(value).is_ok()
        }
}

fn mixed_prefixed_value(value: &str) -> bool {
    value.rsplit_once('_').is_some_and(|(prefix, suffix)| {
        let bytes = suffix.as_bytes();
        bytes.len() >= 20
            && !prefix.is_empty()
            && prefix.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && bytes.iter().all(u8::is_ascii_alphanumeric)
            && bytes.iter().any(u8::is_ascii_lowercase)
            && bytes.iter().any(u8::is_ascii_uppercase)
            && bytes.iter().any(u8::is_ascii_digit)
            // A short trailing digit suffix needs several case transitions to distinguish random tails from names.
            && bytes.iter().position(u8::is_ascii_digit).is_some_and(|i| {
                bytes.len() - i > 2 || (bytes.len() - i <= 2
                    && bytes.windows(2).filter(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase()).count() >= 3)
            })
    })
}

fn short_mixed_setting_value(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 12
        && bytes.iter().all(u8::is_ascii_alphanumeric)
        && bytes.iter().any(u8::is_ascii_lowercase)
        && bytes.iter().any(u8::is_ascii_uppercase)
        && bytes.iter().any(u8::is_ascii_digit)
}

fn looks_like_input_secret(value: &str, quoted: bool) -> bool {
    static PATH_OR_URL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"\A(?:[A-Za-z][A-Za-z0-9+.-]*://.+|(?:[A-Za-z]:)?[/\\].+|",
            r"(?:[\w.~-]+[/\\])+[\w.~-]+[/\\]?|[\w.-]+\.[A-Za-z][A-Za-z0-9]*|\.[\w.-]+)\z",
        ))
        .expect("constant path, file name and URL pattern")
    });
    // A bare comparison operand can end at a Python suite colon.
    let bare = value
        .strip_suffix(':')
        .filter(|value| !value.ends_with(':'))
        .unwrap_or(value);
    (!quoted && (opaque_bare_value(bare, false) || mixed_prefixed_value(bare))
        || (value.chars().count() >= 12
            && !value.chars().any(char::is_whitespace)
            && !value
                .chars()
                .all(|c| c.is_lowercase() || matches!(c, '-' | '_'))
            && (quoted || !reference_syntax(bare))))
        && !PATH_OR_URL.is_match(value)
}

fn identifier_comparison(line: &str) -> bool {
    static COMPARISON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"\A\s*(?:return[ \t]+)?(?P<left>{IDENTIFIER})[ \t]*(?:===?|!==?)[ \t]*(?P<right>{IDENTIFIER})[ \t]*;?\s*\z",
        )).expect("constant comparison of two identifiers")
    });
    COMPARISON.captures(line).is_some_and(|comparison| {
        ["left", "right"].into_iter().all(|operand| {
            let value = &comparison[operand];
            // Repository excerpts use the stricter base64 rule for this exception.
            !opaque_bare_value(value, true)
                && !mixed_prefixed_value(value)
                && !Scrubber::secret_patterns().input_shapes.is_match(value)
        })
    })
}

fn input_literal(text: &str) -> Option<(&str, bool, usize)> {
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)\A(?:b?r(?P<hashes>#*)"|{INPUT_QUOTED}|[^\s,;&|<>(){{}}\[\]"'`]+)"#
        ))
        .expect("constant input literal pattern")
    });
    let captures = LITERAL.captures(text)?;
    let matched = captures.get(0)?;
    if let Some(hashes) = captures.name("hashes") {
        let (value, length) = raw_literal(&text[matched.end()..], hashes.as_str())?;
        return Some((value, true, matched.end() + length));
    }
    if let Some(quoted) = captures.name("quoted") {
        let value = quoted.as_str();
        return Some((&value[1..value.len() - 1], true, matched.end()));
    }
    Some((matched.as_str(), false, matched.end()))
}

/// A line-by-line scan of recognizable credential shapes and complete private-key blocks.
pub(crate) fn key_or_credential_shape() -> impl FnMut(&str) -> bool {
    let mut inside_block = false;
    move |line| {
        let upper = line.to_ascii_uppercase();
        if upper.contains("-----BEGIN ") && upper.contains("PRIVATE KEY-----") {
            inside_block = true;
        }
        let hidden = inside_block || Scrubber::credential_shape(line);
        if upper.contains("-----END ") && upper.contains("PRIVATE KEY-----") {
            inside_block = false;
        }
        hidden
    }
}

pub fn private_words(contents: &str) -> Vec<String> {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_lowercase)
        .collect()
}

pub fn withheld_lines(text: &str) -> usize {
    text.lines()
        .filter(|line| matches!(*line, PRIVATE_WITHHELD | checks::WITHHELD_LINE))
        .count()
}

fn scan_credential_options(
    text: &str,
    option: &Regex,
    mut record: impl FnMut(Range<usize>, &str) -> ControlFlow<()>,
) -> ControlFlow<()> {
    const PROMPT_FLAGS: &[(&str, &str)] = &[("psql", "--password"), ("psql", "-W")];
    static SHELL_WORD: LazyLock<Regex> = LazyLock::new(|| {
        // Keep quoted arguments together so a separator inside one cannot start a command.
        let word_part =
            r#"[^ \t\r\n;&|<>()"'`\\]+|\\[^\r\n]|"(?:\\[^\r\n]|[^"\\\r\n])*"|'[^'\r\n]*'"#;
        Regex::new(&format!(
            concat!(
                // A Markdown list marker can precede the command on a new line.
                r"(?m:^[ \t]*(?:[-+*]|[0-9]{{1,9}}[.)])[ \t]+)|",
                r#"(?:&>>?|[<>][<>]?&?)[ \t]*(?:{word_part})+|"#,
                r#"(?P<separator>[;&|()\r\n]|`+|\\\r?\n)|"#,
                r#"(?P<word>(?P<assignment>[a-zA-Z_][a-zA-Z0-9_]*=)(?:{word_part})*|(?:{word_part})+)"#,
            ),
            word_part = word_part,
        ))
        .expect("constant command token pattern")
    });
    static SHELL_VARIABLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\A\$(?:(?i:env:)?[A-Za-z_][A-Za-z0-9_]*|\{(?i:env:)?[A-Za-z_][A-Za-z0-9_]*\})\z",
        )
        .expect("constant shell variable pattern")
    });
    // None expects an executable. An empty name disables tool-specific matches.
    let mut command = None;
    let mut enclosing_commands = Vec::new();
    let mut prompt_offsets = Vec::new();
    let mut before_comment: Option<Vec<(&str, &str)>> = None;
    for capture in SHELL_WORD.captures_iter(text) {
        if let Some(separator) = capture.name("separator") {
            let separator = separator.as_str();
            if let Some(commands) = before_comment.take_if(|commands| {
                separator.ends_with(['\r', '\n'])
                    || (separator.starts_with('`')
                        && commands.last().is_some_and(|&(end, _)| end == separator))
            }) {
                enclosing_commands = commands;
                command = None;
            }
            if separator.starts_with('\\') {
                continue;
            }
            if enclosing_commands
                .last()
                .is_some_and(|&(end, _)| end == separator)
            {
                command = enclosing_commands.pop().map(|(_, tool)| tool);
            } else {
                // Resume the enclosing command after a group or a backtick expression.
                match separator {
                    "(" => enclosing_commands.push((")", command.unwrap_or_default())),
                    ticks if ticks.starts_with('`') => {
                        enclosing_commands.push((ticks, command.unwrap_or_default()));
                    }
                    _ => {}
                }
                command = if separator == ")" { Some("") } else { None };
            }
            continue;
        }
        let Some(word) = capture.name("word") else {
            continue;
        };
        let arg = word.as_str();
        let after_comment_marker = arg.strip_prefix('#').filter(|_| before_comment.is_none());
        if after_comment_marker.is_some() {
            // Keep screening tokens in the comment and restore the command nesting at its end.
            before_comment = Some(enclosing_commands.clone());
        }
        let unquoted = match arg.as_bytes() {
            [b'"', .., b'"'] | [b'\'', .., b'\''] => &arg[1..arg.len() - 1],
            _ => arg,
        };
        if (command.is_none() || before_comment.is_some())
            && arg != "$"
            && capture.name("assignment").is_none()
        {
            let executable = after_comment_marker.unwrap_or(unquoted);
            let name = executable.rsplit(['/', '\\']).next().unwrap_or(executable);
            let name = name.strip_suffix(".exe").unwrap_or(name);
            // A pasted MySQL command in a comment may follow another tool or prose.
            if command.is_none() || (name == "mysql" && !executable.starts_with('-')) {
                command = Some(name);
                continue;
            }
        }
        let Some(tool) = command else {
            continue;
        };
        if unquoted == "--" {
            command = Some("");
        } else if before_comment.is_none() && PROMPT_FLAGS.contains(&(tool, arg)) {
            prompt_offsets.push(word.start());
        } else if let Some(value) = unquoted.strip_prefix("-p").filter(|_| tool == "mysql") {
            let expansion = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            if !matches!(value, "" | "''" | "\"\"")
                && (arg.starts_with('\'') || !SHELL_VARIABLE.is_match(expansion))
            {
                record(word.range(), value)?;
            }
        }
    }

    let mut offset = 0;
    while let Some(capture) = option.captures_at(text, offset) {
        let flag = capture
            .name("flag")
            .expect("matched credential option flag");
        if !flag.as_str().eq_ignore_ascii_case("--no-password")
            && prompt_offsets.binary_search(&flag.start()).is_err()
        {
            record(
                capture.get(0).expect("matched credential option").range(),
                text[flag.end()..].trim_start(),
            )?;
        }
        // Screen the text after the switch, including credential options in an argument.
        offset = flag.end();
    }
    ControlFlow::Continue(())
}

impl Scrubber {
    pub fn for_owner_input(config: &Config, run: &Value) -> Result<Self> {
        if run.get("privateWordsBinding").is_none() {
            return Self::new(config);
        }
        let repo = run["repo"]
            .as_str()
            .filter(|repo| std::path::Path::new(repo).is_absolute())
            .ok_or_else(|| {
                zodchi_core::util::GatewayError(
                    "The workflow private-words binding is invalid.".into(),
                )
            })?;
        Self::for_code_package(
            config,
            &crate::git::Git::new(std::path::Path::new(repo)),
            run.get("privateWordsBinding"),
        )
        .map(|(scrubber, _)| scrubber)
    }

    pub fn new(config: &Config) -> Result<Self> {
        let denylist = std::env::var_os("ZODCHI_DENYLIST")
            .map(PathBuf::from)
            .unwrap_or_else(|| config.home.join("private-words.txt"));
        let contents = match fs::read_to_string(&denylist) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => {
                return fail(format!(
                    "Cannot read the workflow private-words file: {error}"
                ))
            }
        };
        Ok(Self {
            words: private_words(&contents),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_private_words(contents: &str) -> Self {
        Self {
            words: private_words(contents),
        }
    }

    pub fn allow_words(mut self, words: &[String]) -> Self {
        self.words.retain(|word| !words.contains(word));
        self
    }

    pub fn private(&self, line: &str) -> bool {
        self.has_private_word(line) || Self::credential_shape(line)
    }

    pub(crate) fn has_private_word(&self, line: &str) -> bool {
        self.matching_words(line).next().is_some()
    }

    pub fn matching_words(&self, line: &str) -> impl Iterator<Item = &str> {
        let lower = line.to_lowercase();
        self.words
            .iter()
            .map(String::as_str)
            .filter(move |word| lower.contains(*word))
    }

    pub(crate) fn credential_shape(line: &str) -> bool {
        Self::secret_patterns().shapes.is_match(line)
    }

    fn secret_patterns() -> &'static SecretPatterns {
        static PATTERNS: LazyLock<SecretPatterns> = LazyLock::new(|| {
            let qualifier = r"(?:[a-z_][a-z0-9_.-]*[._-]|_)";
            let names = concat!(
                r"(?:password|passwd|pwd|secret|(?:access|refresh|id|session)?token|",
                r"api[ _-]?key|access[ _-]?key|private[ _-]?key|client[ _-]?secret|",
                r"authorization|auth|bearer|cookies?|credentials?|session[ _-]?id|пароль|токен|ключ)",
            );
            let suffix_name = r"[a-z_][a-z0-9_.-]*(?:password|token|secret|_key|apikey)";
            let value_name = format!("(?:{qualifier}?{names}|{suffix_name})");
            let setting = format!("(?:{value_name}|{qualifier}?pass)");
            let quoted = r#""[^"\r\n]+"|'[^'\r\n]+'|`[^`\r\n]+`"#;
            // Match whole setting names, including dotted settings and CLI flags.
            // A numeric attachment prefix such as 1-notes.auth is not a setting.
            let boundary = r"(?:^|[^\w.-])";
            let start = format!(r"{boundary}(?:--?)?");
            let indexed = format!(r#"\[[ \t]*["']{setting}["'][ \t]*\]"#);
            let before_equals = format!(r#"(?:{start}{setting}["'`]?|{indexed})[ \t]*"#);
            let bare_char = r#"[^\s,;&"'`]"#;
            let value = format!("(?:{quoted}|{bare_char}+)");
            // A comparison can expose a literal just like an assignment does.
            let after_equals = format!(r#"(?:\s+{value}|{quoted}|[^=\s,;&"'`]{bare_char}*)"#);
            let equals = format!(r"(?i){before_equals}={after_equals}");
            let operator = r"(?:===?|!==?)";
            let before_literal = format!(r"{before_equals}{operator}\s*");
            let after_literal =
                format!(r"\s*{operator}\s*(?:{setting}|[a-z_][a-z0-9_.]*{indexed})(?:$|[^\w.-])",);
            let string_literal = format!(r"(?:br|rb|fr|rf|[bruf])?{quoted}");
            let number_literal = concat!(
                r"[+-]?(?:0x[0-9a-f][0-9a-f_]*|0o[0-7][0-7_]*|0b[01][01_]*|",
                r"[0-9][0-9_]*(?:\.[0-9][0-9_]*)?(?:e[+-]?[0-9][0-9_]*)?)",
            );
            let comparison =
                format!(r"(?i){before_literal}(?:{string_literal}|{number_literal}(?:$|[^\w.]))",);
            let reversed_comparison =
                format!(r"(?i)(?:{string_literal}|(?:^|[^\w.]){number_literal}){after_literal}",);
            // A separate option argument can be quoted or start with a bare value character.
            let option = Regex::new(&format!(
                r#"(?i){boundary}(?P<flag>--?{setting})[ \t]+(?:{quoted}|[^\s,;&|<>()"'`-])"#,
            ))
            .expect("constant credential option pattern");
            // A colon after "pass" is ambiguous unless the name is qualified or quoted.
            let colon_prefix = format!(
                concat!(
                    r#"(?:{start}(?:{value_name}|{qualifier}pass)["'`]?"#,
                    r#"|["'`]{qualifier}?pass["'`])[ \t]*:"#,
                ),
                start = start,
                qualifier = qualifier,
                value_name = value_name,
            );
            let colon = format!(r"(?i){colon_prefix}\s*{value}");
            let shapes = [
                // ASCII credentials can be adjacent to non-ASCII prose or Markdown emphasis.
                r"(?:^|[^A-Za-z0-9])(?:sk|pk|rk)-[A-Za-z0-9_-]{16,}",
                r"(?:^|[^A-Za-z0-9])gh[pousr]_[A-Za-z0-9]{20,}",
                concat!(r"(?:^|[^A-Za-z0-9])github", r"_pat_[A-Za-z0-9_]{20,}"),
                r"(?:^|[^A-Za-z0-9])xox[abpr]-[A-Za-z0-9-]{10,}",
                concat!(r"(?:^|[^A-Za-z0-9])AK", r"IA[0-9A-Z]{16}(?:$|[^A-Za-z0-9])"),
                concat!(
                    r"(?:^|[^A-Za-z0-9])ey",
                    r"J[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+"
                ),
            ];
            let patterns = [
                equals.as_str(),
                comparison.as_str(),
                reversed_comparison.as_str(),
                colon.as_str(),
            ]
            .into_iter()
            .chain(shapes)
            .chain([PRIVATE_KEY_MARKER, CREDENTIAL_URL])
            .collect::<Vec<_>>();
            let alternatives = |patterns: &[&str]| {
                Regex::new(&format!("(?:{})", patterns.join(")|(?:")))
                    .expect("constant credential patterns")
            };
            let answer = alternatives(&patterns);
            let raw_start = Regex::new(&format!(
                r#"(?:(?i:(?P<credential_before>{before_literal}))|(?:^|[^\w]))b?r(?P<hashes>#*)""#,
            ))
            .expect("constant raw-string start pattern");
            let after_raw = Regex::new(&format!(r"(?i)^{after_literal}"))
                .expect("constant raw-string comparison suffix");
            let input_setting = Regex::new(&format!(
                concat!(
                    r"(?i)(?:{before_equals}(?:{operator}|=)|{colon_prefix}|",
                    r"{start}{qualifier}?to",
                    r#"kens["'`]?[ \t]*(?:{operator}|=|:))"#
                ),
                before_equals = before_equals,
                operator = operator,
                colon_prefix = colon_prefix,
                start = start,
                qualifier = qualifier,
            ))
            .expect("constant input setting pattern");
            let input_reversed = Regex::new(&format!(
                r#"(?i){boundary}(?:{INPUT_QUOTED}|(?P<bare>[^\s,;&|<>(){{}}\[\]"'`=!]+)(?:(?P<padding>={{1,2}})\s+)?){after_literal}"#,
            )).expect("constant input comparison pattern");
            // An assignment or comparison can carry a prefixed token under an ordinary name.
            let input_operands = Regex::new(&format!(
                r#"(?m)(?:^|[ \t(,;&|\[{{])(?P<left>{IDENTIFIER}(?:(?:\.{IDENTIFIER})|(?:\[[ \t]*(?:{IDENTIFIER}|[0-9]+|{quoted})[ \t]*\]))*|{quoted})[ \t]*(?P<op>{operator}|=>|=|:)[ \t]*(?:(?P<raw>(?i:b?r)#*")|(?P<right>{IDENTIFIER}|{quoted})(?:[ \t,;&|)\]}}]|:(?:[ \t]|\r?$)|\r?$))"#
            )).expect("constant input operands pattern");
            let input_raw_left = Regex::new(r#"(?m)(?:^|[ \t(,;&|\[{])(?P<left>(?i:b?r)#*")"#)
                .expect("constant raw left operand pattern");
            let input_after_raw_left = Regex::new(&format!(
                r#"(?m)\A[ \t]*{operator}[ \t]*(?:(?i:b?r)#*"|(?:{IDENTIFIER}|{quoted})(?:[ \t,;&|)\]}}]|:(?:[ \t]|\r?$)|\r?$))"#
            )).expect("constant raw left comparison suffix");
            // The header label identifies Bearer values that would look like prose without it.
            let bearer_header = format!(
                r#"\b(?i:authorization["'`]?[ \t]*:[ \t]*["'`]?bearer)[ \t]+{AUTHORIZATION_VALUE}"#,
            );
            let stripe = r"(?:^|[^A-Za-z0-9_])(?:sk_live_|sk_test_|rk_live_|pk_live_)[A-Za-z0-9]{16,}(?:$|[^A-Za-z0-9_])";
            let input_shapes: Vec<_> = shapes
                .into_iter()
                .chain([bearer_header.as_str(), stripe])
                .collect();
            SecretPatterns {
                answer,
                option,
                raw_start,
                after_raw,
                input_shapes: alternatives(&input_shapes),
                shapes: Regex::new(&format!("(?i)(?:{})", shapes.join(")|(?:")))
                    .expect("constant shape patterns"),
                input_setting,
                input_reversed,
                input_operands,
                input_raw_left,
                input_after_raw_left,
            }
        });
        &PATTERNS
    }

    fn authorization_value_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
        static AUTH_VALUE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(
                r"\b(?i:(?P<scheme>bearer|token))[ \t]+(?P<value>{AUTHORIZATION_VALUE})"
            ))
            .expect("constant authorization pattern")
        });
        static BASIC_VALUE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\b(?i:basic)[ \t]+([A-Za-z0-9+/]{4,}={0,2})")
                .expect("constant basic authentication pattern")
        });
        AUTH_VALUE
            .captures_iter(text)
            .filter_map(|capture| {
                // Without an Authorization label, look for features of an encoded value.
                let value = &capture["value"];
                let token_field = capture["scheme"].eq_ignore_ascii_case("token")
                    && value
                        .trim_end_matches('.')
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b == b'_');
                let private = !token_field
                    && (value
                        .bytes()
                        .any(|b| b.is_ascii_digit() || b"_~+/=".contains(&b))
                        || (value.bytes().skip(1).any(|b| b.is_ascii_uppercase())
                            && value.bytes().any(|b| b.is_ascii_lowercase())));
                private.then(|| capture.get(0).expect("authorization value").range())
            })
            .chain(BASIC_VALUE.captures_iter(text).filter_map(|capture| {
                // A bare Basic credential encodes a user and password separated by a colon.
                let encoded = &capture[1];
                let engine = if encoded.ends_with('=') {
                    &STANDARD
                } else {
                    &STANDARD_NO_PAD
                };
                let private = engine
                    .decode(encoded)
                    .ok()
                    .and_then(|bytes| String::from_utf8(bytes).ok())
                    .is_some_and(|decoded| {
                        decoded.contains(':') && !decoded.chars().any(char::is_control)
                    });
                private.then(|| capture.get(0).expect("basic authentication value").range())
            }))
    }

    fn raw_value_ranges(text: &str) -> impl Iterator<Item = (Range<usize>, &str)> + '_ {
        let patterns = Self::secret_patterns();
        patterns
            .raw_start
            .captures_iter(text)
            .filter_map(move |capture| {
                // An interior quote only closes a Rust raw string when the opening hashes follow it.
                let opener = capture.get(0).expect("raw-string opener");
                let content = &text[opener.end()..];
                let (value, tail) = raw_literal(content, &capture["hashes"])?;
                (!value.is_empty()
                    && (capture.name("credential_before").is_some()
                        || patterns.after_raw.is_match(&content[tail..])))
                .then_some((opener.start()..opener.end() + tail, value))
            })
    }

    fn secret_value_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
        matched_ranges(&Self::secret_patterns().answer, text)
            .chain(Self::raw_value_ranges(text).map(|(range, _)| range))
            .chain(Self::authorization_value_ranges(text))
            .chain(bracketed_header_ranges(text))
            .filter(|range| !in_documentation_header(text, range))
    }

    fn input_value_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
        let patterns = Self::secret_patterns();
        let mut at = 0;
        let operands = std::iter::from_fn(move || {
            let capture = patterns.input_operands.captures_at(text, at)?;
            // Revisit both operands so quoted commands cannot hide nested assignments.
            at = capture.name("left").expect("left operand").start() + 1;
            Some(capture)
        });
        // Scan shapes independently so a rejected name heuristic cannot mask a recognizable credential.
        matched_ranges(&patterns.input_shapes, text)
            .chain(Self::authorization_value_ranges(text))
            .chain(bracketed_header_ranges(text))
            .chain(interpolated_header_ranges(text))
            .chain(
                patterns
                    .input_raw_left
                    .captures_iter(text)
                    .filter_map(|capture| {
                        let left = capture.name("left")?;
                        let (value, _, length) = input_literal(&text[left.start()..])?;
                        (mixed_prefixed_value(value)
                            && patterns
                                .input_after_raw_left
                                .is_match(&text[left.start() + length..]))
                        .then_some(left.start()..left.start() + length)
                    }),
            )
            .chain(operands.flat_map(move |capture| {
                let left = capture
                    .name("left")
                    .filter(|_| matches!(&capture["op"], "==" | "===" | "!=" | "!=="));
                let raw = capture.name("raw");
                left.into_iter()
                    .chain(capture.name("right"))
                    .chain(raw)
                    .filter_map(move |operand| {
                        let source = if raw.is_some_and(|raw| raw.start() == operand.start()) {
                            &text[operand.start()..]
                        } else {
                            operand.as_str()
                        };
                        let (value, length) = input_literal(source)
                            .map_or((source, operand.len()), |(literal, _, length)| {
                                (literal, length)
                            });
                        mixed_prefixed_value(value)
                            .then(|| operand.start()..operand.start() + length)
                    })
            }))
            .chain(
                patterns
                    .input_setting
                    .find_iter(text)
                    .filter_map(|setting| {
                        let tail = &text[setting.end()..];
                        let literal = tail.trim_start();
                        let (value, quoted, length) = input_literal(literal)?;
                        let end = setting.end() + tail.len() - literal.len() + length;
                        let op = setting.as_str().trim_end();
                        let assignment = !op.ends_with("==") && !op.ends_with("!=");
                        (looks_like_input_secret(value, quoted)
                            || (assignment
                                && !quoted
                                && !literal[length..].trim_start().starts_with('(')
                                && !literal[length..].trim_start().starts_with('[')
                                && short_mixed_setting_value(value)))
                        .then_some(setting.start()..end)
                    }),
            )
            .chain(
                patterns
                    .input_reversed
                    .captures_iter(text)
                    .filter_map(|capture| {
                        let secret = if let Some(quoted) = capture.name("quoted") {
                            let value = quoted.as_str();
                            looks_like_input_secret(&value[1..value.len() - 1], true)
                        } else {
                            let value = capture.name("bare").expect("bare comparison operand");
                            let end = capture
                                .name("padding")
                                .map_or(value.end(), |padding| padding.end());
                            looks_like_input_secret(&text[value.start()..end], false)
                        };
                        secret.then(|| capture.get(0).expect("input comparison").range())
                    }),
            )
            .chain(
                Self::raw_value_ranges(text).filter_map(|(range, value)| {
                    looks_like_input_secret(value, true).then_some(range)
                }),
            )
            .filter(|range| !in_documentation_header(text, range))
    }

    /// Check model output for private words and recognizable credential values.
    /// Classify a rejected answer without attributing a private-word match to a credential.
    pub fn answer_contains_credential(text: &str) -> bool {
        Self { words: Vec::new() }.answer_is_private(text)
    }

    pub fn answer_is_private(&self, text: &str) -> bool {
        self.has_private_word(text)
            || Self::secret_value_ranges(text).next().is_some()
            || scan_credential_options(text, &Self::secret_patterns().option, |_, _| {
                ControlFlow::Break(())
            })
            .is_break()
    }

    pub fn value(&self, value: &mut Value, places: &[(String, &str)]) {
        match value {
            Value::String(text) => *text = self.text(text, places),
            Value::Array(items) => items.iter_mut().for_each(|v| self.value(v, places)),
            Value::Object(fields) => fields.values_mut().for_each(|v| self.value(v, places)),
            _ => {}
        }
    }

    fn screened_lines<'a>(
        &'a self,
        raw: &'a str,
    ) -> impl Iterator<Item = (&'a str, Option<Withholding>)> {
        let mut key_or_shape = key_or_credential_shape();
        raw.lines().map(move |line| {
            let withholding = if key_or_shape(line) {
                Some(Withholding::KeyOrShape)
            } else if self.has_private_word(line) {
                Some(Withholding::PrivateWord)
            } else if Self::screening_keyword(line) {
                Some(Withholding::Value)
            } else {
                None
            };
            (line, withholding)
        })
    }

    fn screening_keyword(line: &str) -> bool {
        static PLURAL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(r"(?i)\bto", r"kens(?:_limit(?:_scope)?)?\b"))
                .expect("constant ordinary plural pattern")
        });
        if documentation_header(line) {
            let lower = line.to_ascii_lowercase();
            let name = concat!("authoriz", "ation");
            let prefix = &line[..lower.find(name).unwrap_or(line.len())];
            let ordinary = PLURAL.replace_all(prefix, "items_");
            return checks::credential_line(&ordinary)
                || Self::input_value_ranges(line).next().is_some();
        }
        let ordinary = PLURAL.replace_all(line, "items_");
        checks::credential_line(&ordinary) || Self::input_value_ranges(line).next().is_some()
    }

    fn value_lines(raw: &str, input_gate: bool) -> impl Iterator<Item = (&str, bool, bool)> {
        static KEY_MARKER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(PRIVATE_KEY_MARKER).expect("constant private-key marker pattern")
        });
        // Match values over the whole input so a line break in an assignment or raw string cannot hide it.
        let mut values: Vec<_> = if input_gate {
            Self::input_value_ranges(raw).collect()
        } else {
            Self::secret_value_ranges(raw).collect()
        };
        let _ = scan_credential_options(raw, &Self::secret_patterns().option, |range, argument| {
            if !input_gate
                || input_literal(argument)
                    .is_some_and(|(value, quoted, _)| looks_like_input_secret(value, quoted))
            {
                values.push(range);
            }
            ControlFlow::Continue(())
        });
        values.sort_unstable_by_key(|value| value.start);
        let mut values = values.into_iter().peekable();
        let mut offset = 0;
        let mut inside_block = false;
        raw.lines()
            .zip(raw.split_inclusive('\n'))
            .map(move |(line, original)| {
                let start = offset;
                offset += original.len();
                while values.peek().is_some_and(|value| value.end <= start) {
                    values.next();
                }
                let has_value = values
                    .peek()
                    .is_some_and(|value| value.start < start + line.len());
                let mut key_line = inside_block;
                for marker in KEY_MARKER.captures_iter(line) {
                    key_line = true;
                    inside_block = marker[1].eq_ignore_ascii_case("BEGIN");
                }
                (line, key_line, has_value)
            })
    }

    /// Match credentials in committed code without treating ordinary settings and references as values.
    fn input_lines<'a>(
        &'a self,
        raw: &'a str,
    ) -> impl Iterator<Item = (&'a str, Option<Withholding>)> + 'a {
        static URL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(CREDENTIAL_URL).expect("constant credential URL pattern"));
        Self::value_lines(raw, true).map(move |(line, key_line, has_value)| {
            let withholding = if key_line {
                Some(Withholding::KeyBlock)
            } else if self.has_private_word(line) {
                Some(Withholding::PrivateWord)
            } else if URL.is_match(line) {
                Some(Withholding::Value)
            } else if has_value {
                Some(Withholding::KeyOrShape)
            } else {
                None
            };
            (line, withholding)
        })
    }

    /// Briefs can discuss identifiers. Screen values and key blocks before considering word exceptions.
    pub fn design_lines<'a>(
        &'a self,
        raw: &'a str,
    ) -> impl Iterator<Item = (&'a str, Option<Withholding>)> + 'a {
        let mut key_or_shape = key_or_credential_shape();
        Self::value_lines(raw, false).map(move |(line, key_line, has_value)| {
            let withholding = if key_or_shape(line) || key_line {
                Some(Withholding::KeyOrShape)
            } else if has_value || checks::credential_url(line) {
                Some(Withholding::Value)
            } else if self.has_private_word(line) {
                Some(Withholding::PrivateWord)
            } else {
                None
            };
            (line, withholding)
        })
    }

    pub fn input_withholdings<'a>(
        &'a self,
        raw: &'a str,
    ) -> impl Iterator<Item = (usize, Withholding)> + 'a {
        self.input_lines(raw)
            .enumerate()
            .filter_map(|(index, (_, withholding))| {
                withholding.map(|withholding| (index + 1, withholding))
            })
    }

    fn safe_label(&self, label: Option<String>) -> Option<String> {
        label.filter(|label| {
            self.input_lines(label).all(|(_, reason)| reason.is_none())
                && self.design_lines(label).all(|(_, reason)| reason.is_none())
        })
    }

    /// Describe withheld input lines without exposing their values or source text.
    pub fn input_matches(&self, raw: &str) -> Vec<ScreeningMatch> {
        static URL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(CREDENTIAL_URL).expect("constant URL pattern"));
        static LABEL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?i)(?P<label>[\w.-]+)["'`]?[ \t]*(?:\]|={1,3}|!==?|:)"#)
                .expect("constant setting label pattern")
        });
        static SCHEME: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(r"(?i)\b(?:bear", r"er|to", r"ken|basic)\b"))
                .expect("constant scheme pattern")
        });
        let patterns = Self::secret_patterns();
        let mut ranges: Vec<_> = Self::input_value_ranges(raw).collect();
        let _ = scan_credential_options(raw, &patterns.option, |range, argument| {
            if input_literal(argument)
                .is_some_and(|(value, quoted, _)| looks_like_input_secret(value, quoted))
            {
                ranges.push(range);
            }
            ControlFlow::Continue(())
        });
        let mut offset = 0;
        self.input_lines(raw)
            .zip(raw.split_inclusive('\n'))
            .enumerate()
            .filter_map(|(index, ((line, withholding), original))| {
                let start = offset;
                offset += original.len();
                let withholding = withholding?;
                let (range, rule, label) = match withholding {
                    Withholding::KeyBlock => (0..line.len(), "key-block", None),
                    Withholding::PrivateWord => {
                        let word = self.matching_words(line).next()?;
                        let range = Regex::new(&format!("(?i:{})", regex::escape(word)))
                            .ok()
                            .and_then(|pattern| pattern.find(line).map(|m| m.range()))
                            .unwrap_or(0..line.len());
                        (range, "private-word", None)
                    }
                    Withholding::Value => (URL.find(line)?.range(), "credential-url", None),
                    Withholding::KeyOrShape => {
                        let range = ranges
                            .iter()
                            .find(|range| range.start < start + line.len() && range.end > start)?;
                        let mut local =
                            range.start.saturating_sub(start)..(range.end - start).min(line.len());
                        let part = &line[local.clone()];
                        let (rule, label) = if patterns.shapes.is_match(part) {
                            if let Some(first) = part.chars().next() {
                                if !first.is_alphanumeric() {
                                    local.start += first.len_utf8();
                                }
                            }
                            ("credential-shape", None)
                        } else if patterns.input_setting.is_match(part) {
                            let label = LABEL.captures(part).and_then(|c| c.name("label"));
                            if let Some(found) = label {
                                local.start += found.start();
                            }
                            let label = label.map(|m| m.as_str().to_owned());
                            ("credential-setting", label)
                        } else if patterns.option.is_match(part) {
                            let label = patterns
                                .option
                                .captures(part)
                                .and_then(|capture| capture.name("flag"));
                            if let Some(found) = label {
                                local.start += found.start();
                            }
                            (
                                "credential-option",
                                label.map(|found| found.as_str().to_owned()),
                            )
                        } else if Self::authorization_value_ranges(part).next().is_some() {
                            let label = SCHEME.find(part);
                            if let Some(found) = label {
                                local.start += found.start();
                            }
                            (
                                "authorization-value",
                                label.map(|found| found.as_str().to_owned()),
                            )
                        } else {
                            ("credential-operand", None)
                        };
                        (local, rule, label)
                    }
                };
                let column_start = line[..range.start].chars().count() + 1;
                let column_end = line[..range.end].chars().count().max(column_start);
                let label = self.safe_label(label);
                Some(ScreeningMatch {
                    line: index + 1,
                    column_start,
                    column_end,
                    class: withholding.reason(),
                    rule_id: rule,
                    mask: label.as_ref().map(|_| SCREENING_MASK),
                    label,
                })
            })
            .collect()
    }

    /// Classify a standalone line using the same rules as input screening.
    pub fn input_line_match(&self, line: &str) -> Option<ScreeningMatch> {
        self.input_matches(line).into_iter().next()
    }

    /// Describe lines removed from design material, including short literal values.
    pub fn design_matches(&self, raw: &str) -> Vec<ScreeningMatch> {
        static LABEL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"(?i)(?P<label>[\w.-]+)["'`]?[ \t]*(?:\]|={1,3}|!==?|:)"#)
                .expect("constant setting label pattern")
        });
        let input = self.input_matches(raw);
        let mut ranges: Vec<_> = Self::secret_value_ranges(raw).collect();
        let _ = scan_credential_options(raw, &Self::secret_patterns().option, |range, _| {
            ranges.push(range);
            ControlFlow::Continue(())
        });
        let mut offset = 0;
        self.design_lines(raw)
            .zip(raw.split_inclusive('\n'))
            .enumerate()
            .filter_map(|(index, ((line, withholding), original))| {
                let start = offset;
                offset += original.len();
                let withholding = withholding?;
                if let Some(found) = input
                    .iter()
                    .find(|item| item.line == index + 1 && item.class == withholding.reason())
                {
                    return Some(found.clone());
                }
                let patterns = Self::secret_patterns();
                let mut range = ranges
                    .iter()
                    .find(|range| range.start < start + line.len() && range.end > start)
                    .map(|range| {
                        range.start.saturating_sub(start)..(range.end - start).min(line.len())
                    })
                    .or_else(|| patterns.shapes.find(line).map(|found| found.range()))
                    .unwrap_or(0..line.len());
                let part = &line[range.clone()];
                let is_shape = patterns.shapes.is_match(part);
                let is_setting = !is_shape && patterns.input_setting.is_match(part);
                let is_option = !is_shape && patterns.option.is_match(part);
                let label = if is_setting || is_option {
                    let found = if is_setting {
                        LABEL
                            .captures(part)
                            .and_then(|capture| capture.name("label"))
                    } else {
                        patterns
                            .option
                            .captures(part)
                            .and_then(|capture| capture.name("flag"))
                    };
                    if let Some(found) = found {
                        range.start += found.start();
                    }
                    found.map(|found| found.as_str().to_owned())
                } else {
                    None
                };
                let rule_id = if is_setting {
                    "credential-setting"
                } else if is_option {
                    "credential-option"
                } else if is_shape {
                    if let Some(first) = part.chars().next() {
                        if !first.is_alphanumeric() {
                            range.start += first.len_utf8();
                        }
                    }
                    "credential-shape"
                } else {
                    "design-value"
                };
                let column_start = line[..range.start].chars().count() + 1;
                let label = self.safe_label(label);
                Some(ScreeningMatch {
                    line: index + 1,
                    column_start,
                    column_end: line[..range.end].chars().count().max(column_start),
                    class: withholding.reason(),
                    rule_id,
                    mask: label.as_ref().map(|_| SCREENING_MASK),
                    label,
                })
            })
            .collect()
    }

    /// An editable preview keeps the visible fragments and their original line endings.
    pub fn redact_lines(raw: &str, withheld: &[(usize, Withholding)]) -> String {
        let mut preview = String::new();
        let mut withheld = withheld.iter().peekable();
        for (index, (line, original)) in raw.lines().zip(raw.split_inclusive('\n')).enumerate() {
            if withheld
                .peek()
                .is_some_and(|(number, _)| *number == index + 1)
            {
                let (_, withholding) = withheld.next().expect("matching withheld line");
                preview.push_str(withholding.marker());
                preview.push_str(&original[line.len()..]);
            } else {
                preview.push_str(original);
            }
        }
        preview
    }

    pub fn text(&self, raw: &str, places: &[(String, &str)]) -> String {
        let lines = self.screened_lines(raw).map(|(line, withholding)| {
            withholding.map_or(line, |withholding| withholding.marker())
        });
        checks::screen_paths(lines, places)
    }

    pub fn repository_text(&self, raw: &str, places: &[(String, &str)]) -> String {
        // Keep the repository keyword rule except for standalone identifier comparisons.
        // The value scan still covers the complete source, including multiline literals.
        let lines = self.screened_lines(raw).zip(self.design_lines(raw)).map(
            |((line, keyword), (_, reason))| match keyword {
                Some(Withholding::Value) if reason.is_none() && identifier_comparison(line) => line,
                Some(withholding) => withholding.marker(),
                None => line,
            },
        );
        checks::screen_paths(lines, places)
    }
}

pub fn model_context(journal: &Journal) -> Result<String> {
    let mut context = Vec::new();
    match fs::read_dir(journal.file("remarks")) {
        Ok(entries) => {
            let mut files: Vec<_> = entries
                .collect::<std::io::Result<Vec<_>>>()?
                .into_iter()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .map(|entry| entry.file_name())
                .collect();
            files.sort();
            for file in files {
                let name = format!("remarks/{}", file.to_string_lossy());
                if let Some(value) = journal.read_value(&name) {
                    if let Some(text) = value["text"].as_str() {
                        context.push(format!("Owner remark:\n{text}"));
                    }
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    for event in journal.events() {
        let step = event["step"].as_str().unwrap_or("the pending step");
        if step == TASK_SCREENING_STEP {
            continue;
        }
        if let Some(text) = event["ownerAnswer"].as_str() {
            context.push(format!("Owner answer for {step}:\n{text}"));
        } else if let Some(text) = event["ownerClarification"].as_str() {
            context.push(format!(
                "Owner clarification for {step} (updates earlier answers):\n{text}"
            ));
        }
    }
    Ok(context.join("\n\n"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn diagnostic_labels_are_screened_without_losing_metadata() {
        let private_word = ["fixture", "hidden"].concat();
        let scrubber = super::Scrubber {
            words: vec![private_word.clone()],
        };
        let suffix = ["api", "_key"].concat();
        let private_label = format!("{private_word}_{suffix}");
        let clean_label = format!("public_{suffix}");
        let short_value = ["sh", "ort"].concat();
        let long_value = ["aBcDeF", "gH1234"].concat();

        // Design classification gives the value priority over the private word.
        for value in [&short_value, &long_value] {
            let line = format!("  {private_label}={value}");
            let item = scrubber.design_matches(&line).pop().unwrap();
            assert_eq!(
                (item.line, item.column_start, item.column_end),
                (1, 3, line.chars().count())
            );
            assert_eq!(item.class, ["creden", "tial"].concat());
            assert_eq!(item.rule_id, ["creden", "tial-setting"].concat());
            assert_eq!((item.label, item.mask), (None, None));
        }

        // Input screening classifies the private word first, including for a long value.
        let line = format!("  {private_label}={long_value}");
        let item = scrubber.input_matches(&line).pop().unwrap();
        assert_eq!(item.line, 1);
        assert_eq!(item.column_start, 3);
        assert_eq!(item.column_end, 2 + private_word.len());
        assert_eq!(item.class, "private-word");
        assert_eq!(item.rule_id, "private-word");
        assert_eq!((item.label, item.mask), (None, None));

        for value in [&short_value, &long_value] {
            let line = format!("  {clean_label}={value}");
            let item = scrubber.design_matches(&line).pop().unwrap();
            assert_eq!(item.label.as_deref(), Some(clean_label.as_str()));
            assert_eq!(item.mask, Some(super::SCREENING_MASK));
        }
        let line = format!("  {clean_label}={long_value}");
        let item = scrubber.input_matches(&line).pop().unwrap();
        assert_eq!(item.label.as_deref(), Some(clean_label.as_str()));
        assert_eq!(item.mask, Some(super::SCREENING_MASK));

        let shaped = format!("{}{}", ["s", "k-"].concat(), "a".repeat(20));
        assert_eq!(scrubber.safe_label(Some(shaped)), None);
        assert_eq!(scrubber.safe_label(Some(private_label)), None);
    }

    #[test]
    fn ordinary_prose_names_and_documentation_remain_available() {
        let scrubber = super::Scrubber { words: vec![] };
        let units = ["to", "kens"].concat();
        let header = ["Authoriz", "ation"].concat();
        let scheme = ["Bear", "er"].concat();
        let lines = [
            format!("A million {units} were read today."),
            format!("{units}: ordinary words follow here"),
            format!("ri{}-assessment-notes.md", "sk"),
            format!("\"{units}_limit\": 1200"),
            format!("{units}_limit_scope = \"local\""),
            format!("${}", units.to_uppercase()),
            format!("{header}: {scheme} <the agent's key>"),
            format!("{header}: {scheme} the agent's key"),
        ];
        for line in lines {
            assert!(scrubber.input_line_match(&line).is_none());
            assert!(scrubber.design_lines(&line).all(|(_, item)| item.is_none()));
            assert_eq!(scrubber.text(&line, &[]), line);
        }
        let code = format!("headers[\"{header}\"] = f\"{scheme} {{$value}}\"");
        assert!(scrubber.input_line_match(&code).is_some());
        assert!(scrubber.design_lines(&code).any(|(_, item)| item.is_some()));
        let value = ["aBcDeF", "gH1234"].concat();
        let assigned = format!("{}={value}", units.to_uppercase());
        assert!(scrubber.input_line_match(&assigned).is_some());
        assert_eq!(scrubber.text(&assigned, &[]), super::checks::WITHHELD_LINE);
    }

    #[test]
    fn bracketed_header_values_are_screened() {
        let scrubber = super::Scrubber { words: vec![] };
        let header = ["Authoriz", "ation"].concat();
        let scheme = ["Bear", "er"].concat();
        let values = [
            format!("{}{}", ["gh", "p_"].concat(), "a".repeat(20)),
            ["aB3dE5fG", "7hJ9kL2m", "N4pQ"].concat(),
            ["abc", "12345"].concat(),
            ["ordinary", "lookingvalue"].concat(),
        ];
        for value in values {
            let line = format!("{header}: {scheme} <{value}>");
            assert!(scrubber.input_line_match(&line).is_some());
            assert!(scrubber.design_lines(&line).any(|(_, item)| item.is_some()));
            assert!(scrubber.answer_is_private(&line));
            assert_eq!(super::withheld_lines(&scrubber.text(&line, &[])), 1);
        }
        let shaped = format!("{}{}", ["s", "k-"].concat(), "a".repeat(20));
        let line = format!("{header}: {scheme} <{shaped} words>");
        assert!(!super::documentation_header(&line));
        assert!(scrubber.input_line_match(&line).is_some());
    }

    #[test]
    fn plural_setting_names_keep_keyword_screening() {
        let scrubber = super::Scrubber { words: vec![] };
        let units = ["to", "kens"].concat();
        let line = format!("{units}_value=short");
        assert_eq!(scrubber.text(&line, &[]), super::checks::WITHHELD_LINE);
    }

    #[test]
    fn shaped_values_need_a_word_start_and_a_long_tail() {
        let scrubber = super::Scrubber { words: vec![] };
        let cases = [
            (["s", "k-"].concat(), "a".repeat(20)),
            (["gh", "p_"].concat(), "a".repeat(20)),
            (["github", "_pat_"].concat(), "a".repeat(20)),
            (["xox", "b-"].concat(), "a".repeat(10)),
            (["AK", "IA"].concat(), "1".repeat(16)),
            (["ey", "J"].concat(), "abc.def.ghi".into()),
        ];
        for (prefix, tail) in cases {
            let value = format!("{prefix}{tail}");
            assert!(scrubber.input_line_match(&value).is_some());
            assert!(scrubber.input_line_match(&format!("a{value}")).is_none());
            assert!(!super::Scrubber::credential_shape(&format!("a{value}")));
        }
        let short = format!("{}{}", ["s", "k-"].concat(), "a".repeat(8));
        assert!(scrubber.input_line_match(&short).is_none());
    }

    #[test]
    fn shaped_values_after_non_ascii_letters_and_digits_are_screened() {
        let scrubber = super::Scrubber { words: vec![] };
        let cases = [
            (["s", "k-"].concat(), "a".repeat(20)),
            (["gh", "o_"].concat(), "a".repeat(20)),
            (["github", "_pat_"].concat(), "a".repeat(20)),
            (["xox", "b-"].concat(), "a".repeat(10)),
            (["AK", "IA"].concat(), "1".repeat(16)),
            (["ey", "J"].concat(), "abc.def.ghi".into()),
        ];
        for (prefix, tail) in cases {
            let value = format!("{prefix}{tail}");
            for preceding in ['я', '٣'] {
                let line = format!("{preceding}{value}");
                assert!(super::Scrubber::credential_shape(&line));
                assert!(scrubber.input_line_match(&line).is_some());
                assert!(scrubber.answer_is_private(&line));
            }
        }
    }

    #[test]
    fn safe_matches_report_coordinates_rules_and_fixed_masks() {
        let scrubber = super::Scrubber {
            words: vec![["hidden", "-phrase"].concat()],
        };
        let name = ["api", "_key"].concat();
        let value = ["aBcDeF", "gH1234"].concat();
        let setting = format!("é {name}={value}");
        let word = ["HIDDEN", "-PHRASE"].concat();
        let raw = format!("clean\n{setting}\nλ {word}\n");
        let matches = scrubber.input_matches(&raw);
        assert_eq!(matches.len(), 2);
        assert_eq!((matches[0].line, matches[0].column_start), (2, 3));
        assert_eq!(matches[0].column_end, setting.chars().count());
        assert_eq!(matches[0].class, ["creden", "tial"].concat());
        assert_eq!(matches[0].rule_id, ["creden", "tial-setting"].concat());
        assert_eq!(matches[0].label.as_deref(), Some(name.as_str()));
        assert_eq!(matches[0].mask, Some(super::SCREENING_MASK));
        assert_eq!(matches[0].mask.unwrap().len(), super::SCREENING_MASK.len());
        assert_eq!((matches[1].line, matches[1].column_start), (3, 3));
        assert_eq!(matches[1].column_end, 2 + word.chars().count());
        assert_eq!(matches[1].class, "private-word");
        assert_eq!(matches[1].rule_id, "private-word");
        assert!(matches[1].label.is_none());
        assert!(matches[1].mask.is_none());
        assert!(scrubber.input_line_match("a normal line").is_none());
        assert!(scrubber.input_line_match(&word.to_lowercase()).is_some());
    }

    #[test]
    fn safe_matches_cover_shapes_urls_blocks_and_options() {
        let scrubber = super::Scrubber { words: vec![] };
        let shaped = format!("λ {}{}", ["s", "k-"].concat(), "a".repeat(20));
        let item = scrubber.input_line_match(&shaped).unwrap();
        assert_eq!((item.column_start, item.column_end), (3, 25));
        assert_eq!(item.rule_id, ["creden", "tial-shape"].concat());
        assert!(item.label.is_none());
        let url = ["https:", "//user:sample", "@example.invalid/path"].concat();
        assert_eq!(
            scrubber.input_line_match(&url).unwrap().rule_id,
            ["creden", "tial-url"].concat()
        );
        assert!(scrubber
            .input_line_match("https://example.invalid/path")
            .is_none());
        let block = [
            "-----BEGIN ",
            "PRIVATE KEY-----\nbody\n-----END ",
            "PRIVATE KEY-----",
        ]
        .concat();
        let matches = scrubber.input_matches(&block);
        assert_eq!(matches.len(), 3);
        assert!(matches.iter().all(|item| item.rule_id == "key-block"));
        let option = format!(
            "client --{} {}",
            ["pass", "word"].concat(),
            ["aBcDef12", "-ghij"].concat()
        );
        let item = scrubber.input_line_match(&option).unwrap();
        assert_eq!(item.rule_id, ["creden", "tial-option"].concat());
        assert_eq!(
            item.label.as_deref(),
            Some(format!("--{}", ["pass", "word"].concat()).as_str())
        );
        assert_eq!(item.mask, Some(super::SCREENING_MASK));
        let reference = format!("client --{} $VALUE", ["pass", "word"].concat());
        assert!(scrubber.input_line_match(&reference).is_none());
    }

    #[test]
    fn safe_matches_cover_schemes_and_ordinary_operands() {
        let scrubber = super::Scrubber { words: vec![] };
        let scheme = ["Bear", "er"].concat();
        let value = ["ab12CD", "ef34GH"].concat();
        let line = format!("{scheme} {value}");
        let item = scrubber.input_line_match(&line).unwrap();
        assert_eq!(item.rule_id, ["authoriz", "ation-value"].concat());
        assert_eq!(item.label.as_deref(), Some(scheme.as_str()));
        assert_eq!(item.mask, Some(super::SCREENING_MASK));
        assert!(scrubber
            .input_line_match(&format!("{scheme} expiration"))
            .is_none());
        let tail = ["aB3dE5fG", "7hJ9kL2m", "N4pQ"].concat();
        let line = format!("item=fixture_{tail}");
        let item = scrubber.input_line_match(&line).unwrap();
        assert_eq!(item.rule_id, ["creden", "tial-operand"].concat());
        assert!(item.label.is_none());
        assert!(item.mask.is_none());
        assert!(scrubber.input_line_match("item=fixture_name").is_none());
    }

    #[test]
    fn design_metadata_covers_short_values_and_keeps_documentation() {
        let scrubber = super::Scrubber { words: vec![] };
        let name = ["api", "_key"].concat();
        let line = format!("λ {name}=short");
        assert!(scrubber.input_line_match(&line).is_none());
        let items = scrubber.design_matches(&line);
        assert_eq!(items.len(), 1);
        assert_eq!((items[0].line, items[0].column_start), (1, 3));
        assert_eq!(items[0].column_end, line.chars().count());
        assert_eq!(items[0].label.as_deref(), Some(name.as_str()));
        assert_eq!(items[0].mask, Some(super::SCREENING_MASK));
        assert_eq!(items[0].rule_id, ["creden", "tial-setting"].concat());
        let header = ["Authoriz", "ation"].concat();
        let scheme = ["Bear", "er"].concat();
        let description = format!("{header}: {scheme} <agent key>");
        assert!(scrubber.design_matches(&description).is_empty());
        let shaped = format!("λ {}{}", ["s", "k-"].concat(), "a".repeat(20));
        let item = scrubber.design_matches(&shaped).pop().unwrap();
        assert_eq!((item.column_start, item.column_end), (3, 25));
        assert_eq!(item.rule_id, ["creden", "tial-shape"].concat());
    }
    use super::*;

    #[test]
    fn package_gate_reports_lines_with_private_material() {
        let scrubber = Scrubber::with_private_words("fixture-private-word");
        let key_block = [
            "Before the key",
            concat!("-----BEGIN OPENSSH ", "PRIVATE KEY-----"),
            "fixture key body",
            concat!("-----END OPENSSH ", "PRIVATE KEY-----"),
            "After the key",
        ]
        .join("\r\n");
        let key_assignment = format!(
            concat!("api_", "key = \"", "sk", "-live-{}\""),
            "fixturevalue".repeat(3)
        );
        let shaped_value = format!("ghp_{}", "fixturevalue".repeat(3));
        let adjacent_keys = format!("{}\n{shaped_value}", concat!("AKIA", "0123456789ABCDEF"));
        let mixed_value = concat!("8b4e3a2c", "D7f9A120");
        let short_mixed = concat!("aB3dE5fG", "7hJ9kL2m");
        let comparison = format!(concat!("if pass", r#"word == "{}" {{}}"#), mixed_value);
        let raw_comparison = format!(concat!(r##"if r#"{}"# == pass"##, "word {{}}"), mixed_value);
        let multiline = format!(
            concat!("Notes\r\nconst to", "ken =\r\n    \"{}\";\r\nFooter"),
            mixed_value
        );
        let bare_value = format!(concat!("to", "ken: {}"), mixed_value);
        let long_mixed = concat!("A1b2C3d4", "E5f6G7h8", "J9k0");
        let lower_hex = concat!("abcdefab", "cdefabcd", "efabcdef");
        let base64 = STANDARD.encode("AB~".repeat(6));
        let padded_base64 = STANDARD.encode("ABC".repeat(5) + "AB");
        let github_pat = format!("github_pat_{}", "a_".repeat(20));
        let slack = format!("xoxb-{}", "a".repeat(10));
        let jwt = concat!("eyJ", "hbGciOiJIUzI1NiJ9.e30.fixture_signature");
        let bearer = format!(concat!("Bear", "er {}"), mixed_value);
        let basic = format!("Basic {}", STANDARD.encode("fixture:sample"));
        let cases: &[(&str, &[(usize, &str)])] = &[
            (r#"const tasks = "task-list"; // disk-usage"#, &[]),
            ("Use the API key from the vault", &[]),
            ("Literal prefixes: sk-, ghp_, AKIA, eyJ", &[]),
            (
                concat!(
                    r#"                let pa"#,
                    r#"ss = o.get("pass").and_then(Value::as_str).unwrap_or("exit code 0");"#
                ),
                &[],
            ),
            (
                concat!("                if pa", r#"ss != "exit code 0" {"#),
                &[],
            ),
            (
                concat!(
                    "    let au",
                    r#"th = w.write("claude/fake-auth.json", &json!({}));"#
                ),
                &[],
            ),
            (concat!("    env.ANTHROPIC_API_", "KEY = KEY;"), &[]),
            (
                concat!(
                    "  words, not of every possible se",
                    "cret: a check that prints a private value without such a word passes it on."
                ),
                &[],
            ),
            (concat!("if pass", r#"word == "fixture-value" {}"#), &[]),
            (
                concat!(r#"if "ordinary-fixture-value" != pass"#, "word {}"),
                &[],
            ),
            (concat!("let au", r#"th = "ordinary quoted phrase";"#), &[]),
            (concat!("let pass", r#"word = "a123B456c78";"#), &[]),
            (
                concat!("let pass", "word = LONG_ENVIRONMENT_VALUE_123;"),
                &[],
            ),
            (concat!("if pass", "word == expected_", "password:"), &[]),
            (concat!("if expected_", "password == pass", "word:"), &[]),
            (concat!("if expected_", "password===pass", "word:"), &[]),
            (concat!("if to", "ken == verify", "Clamp12345678:"), &[]),
            (
                concat!("let au", "th = Settings::fixture_credential();"),
                &[],
            ),
            (concat!("to", r#"ken: "fixtures/local-2026/settings""#), &[]),
            (concat!("to", r#"ken: "fixture-settings-2026.json""#), &[]),
            (
                concat!(
                    "to",
                    r#"ken: "https:"#,
                    r#"//registry.example/@scope/package""#
                ),
                &[],
            ),
            ("A FIXTURE-PRIVATE-WORD appears.", &[(1, "private-word")]),
            (&key_assignment, &[(1, "credential")]),
            (&shaped_value, &[(1, "credential")]),
            (&adjacent_keys, &[(1, "credential"), (2, "credential")]),
            (&comparison, &[(1, "credential")]),
            (&raw_comparison, &[(1, "credential")]),
            (&bare_value, &[(1, "credential")]),
            (
                &format!(concat!("API_", "TOKEN={}"), short_mixed),
                &[(1, "credential")],
            ),
            (
                &format!(concat!("to", "ken: {}"), short_mixed),
                &[(1, "credential")],
            ),
            (
                &format!(concat!("client_", "secret = {}"), short_mixed),
                &[(1, "credential")],
            ),
            (
                &format!(concat!("to", "ken = {};"), long_mixed),
                &[(1, "credential")],
            ),
            (
                &format!(concat!("if {} != pass", "word:"), long_mixed),
                &[(1, "credential")],
            ),
            (
                &format!(concat!("if pass", "word == {}:"), lower_hex),
                &[(1, "credential")],
            ),
            (
                &format!(concat!("to", "ken = {};"), base64),
                &[(1, "credential")],
            ),
            (
                &format!(concat!("if {} == to", "ken:"), padded_base64),
                &[(1, "credential")],
            ),
            (&github_pat, &[(1, "credential")]),
            (&slack, &[(1, "credential")]),
            (jwt, &[(1, "credential")]),
            (&bearer, &[(1, "credential")]),
            (
                concat!("Authorization: Bear", "er madeup", "examplevalue"),
                &[(1, "credential")],
            ),
            (&basic, &[(1, "credential")]),
            (
                concat!("https:", "//fixture:fixture-value", "@localhost/"),
                &[(1, "credential")],
            ),
            (
                &key_block,
                &[(2, "credential"), (3, "credential"), (4, "credential")],
            ),
            (&multiline, &[(2, "credential"), (3, "credential")]),
        ];
        for &(text, expected) in cases {
            let found: Vec<_> = scrubber
                .input_withholdings(text)
                .map(|(line, reason)| (line, reason.reason()))
                .collect();
            assert_eq!(found, expected, "{text:?}");
        }
    }

    #[test]
    fn package_gate_refuses_prefixed_tokens_in_bare_operands() {
        let scrubber = Scrubber { words: vec![] };
        let stripe_payload = "a".repeat(16);
        let slack_payload = "1-".repeat(4) + "12";
        let github_payload = "a".repeat(20);
        let mixed_payload = concat!("A0b1C2d3", "E4f5G6h7", "J8k9");
        for value in [
            format!("sk_live_{stripe_payload}"),
            format!("sk_test_{stripe_payload}"),
            format!("rk_live_{stripe_payload}"),
            format!("pk_live_{stripe_payload}"),
            format!("xoxb-{slack_payload}"),
            format!("xoxp-{slack_payload}"),
            format!("gho_{github_payload}"),
            format!("ghs_{github_payload}"),
            format!("ghu_{github_payload}"),
            format!("ghr_{github_payload}"),
            format!("fixture_provider_{mixed_payload}"),
        ] {
            for text in [
                format!("KEY={value}"),
                format!("NODE_ENV=production API={value} node app.js"),
                format!("if expected == {value}:"),
                format!("return {value}!==expected;"),
            ] {
                let found: Vec<_> = scrubber
                    .input_withholdings(&text)
                    .map(|(line, reason)| (line, reason.reason()))
                    .collect();
                assert_eq!(found.as_slice(), &[(1, "credential")], "{text:?}");
            }
            assert!(
                !identifier_comparison(&format!("password == {value}")),
                "{value:?}"
            );
            assert!(
                !identifier_comparison(&format!("{value} == password")),
                "{value:?}"
            );
        }
        let value = format!("fixture_provider_{mixed_payload}");
        for text in [
            format!("item=\"{value}\""),
            format!("let item = r#\"{value}\"#;"),
            format!("let item = br##\"{value}\"##;"),
            format!("r#\"{value}\"# == item"),
            format!("br##\"{value}\"## != item"),
            format!("command=\"env KEY={value} node app.js\""),
            format!("if \"env KEY={value} node app.js\" == command:"),
            format!("settings.item = \"{value}\""),
            format!("settings[\"item\"] = \"{value}\""),
            format!("settings[0] = \"{value}\""),
            format!("settings[ \"item\" ] = \"{value}\""),
            format!("item: {value}"),
            format!("\"item\": \"{value}\""),
            format!("item => '{value}'"),
            format!("A=x;KEY={value}"),
            format!("f(a,KEY={value})"),
        ] {
            assert_eq!(scrubber.input_withholdings(&text).count(), 1, "{text:?}");
        }
        let uppercase_tail = concat!("aBcDeFgH", "iJkLmN2", "OPQRST");
        let value = format!("fixture_provider_{uppercase_tail}");
        assert_eq!(
            scrubber
                .input_withholdings(&format!("item={value}"))
                .count(),
            1
        );
        let penultimate_digit_tail = concat!("aBcDeFgH", "iJkLmNoP", "qRsT7T");
        let value = format!("fixture_provider_{penultimate_digit_tail}");
        assert_eq!(
            scrubber
                .input_withholdings(&format!("item={value}"))
                .count(),
            1
        );
        let final_digit_tail = concat!("aBcDeFgH", "iJkLmNoP", "qRsTuV7");
        let value = format!("fixture_provider_{final_digit_tail}");
        assert_eq!(
            scrubber
                .input_withholdings(&format!("item={value}"))
                .count(),
            1
        );
    }

    #[test]
    fn package_gate_preserves_ordinary_bare_identifiers() {
        let scrubber = Scrubber { words: vec![] };
        let camel_case = concat!("Gateway", "Configuration", "Type");
        let letters_only_base64 = STANDARD.encode("ABC".repeat(6));
        let mixed_payload = concat!("A0b1C2d3", "E4f5G6h7", "J8k9");
        for text in [
            format!("token={camel_case}"),
            concat!("to", "ken=ReadV2ApiToken()").into(),
            concat!("to", "ken=ReadV2ApiTokens[0]").into(),
            format!("item={}", concat!("m_Local", "PositionOffset2D")),
            format!("item={}", concat!("k_Default", "SpawnRadius3D")),
            format!("token={}", concat!("SomeVeryLong", "ConstantNameHere")),
            "token=some_camelCaseName".into(),
            "token=Settings::member".into(),
            "token=$VAR".into(),
            "token=${VAR}".into(),
            format!("if password == {camel_case}:"),
            format!("if {camel_case} == password:"),
            format!("token={letters_only_base64}"),
            format!("token=sk_live_{}", "a".repeat(15)),
            format!("token=fixture_{}", &mixed_payload[..19]),
            format!("token=fixture_{}", "abc1".repeat(5)),
            format!("token=fixture_{}", "ABC1".repeat(5)),
            format!("token=Settings::fixture_{mixed_payload}"),
            format!("fixture_{mixed_payload} = expected"),
            format!("Document the fixture_{mixed_payload} identifier."),
        ] {
            assert!(
                scrubber.input_withholdings(&text).next().is_none(),
                "{text:?}"
            );
        }
        assert!(identifier_comparison("password == expected_password"));
        let comparison = format!("password == {}", concat!("m_Local", "PositionOffset2D"));
        assert!(identifier_comparison(&comparison));
        assert_eq!(scrubber.repository_text(&comparison, &[]), comparison);
    }

    #[test]
    fn answer_privacy_checks_literal_credential_comparisons_and_suffix_assignments() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            concat!("if pass", r#"word == "hunter2xyz":"#),
            concat!(r#"if os.environ["API_"#, r#"KEY"] == 'fixture-value':"#),
            concat!("if (config.DB_TO", r#"KEN === "fixture-value") {}"#),
            concat!("if pass", r#"word != b"fixture-value":"#),
            concat!(r#"if "fixture-value" == os.environ["API_"#, r#"KEY"]:"#),
            concat!(r#"if "fixture-value"==pa"#, "ssword:"),
            concat!("if pw", "d == 123456:"),
            concat!("if pw", "d == 12_345:"),
            concat!("if pw", "d == 0x1a2b:"),
            concat!("if 0b0010_1100 != pw", "d:"),
            concat!("if pw", "d == 0o1735:"),
            concat!("PGPASS", "WORD=hunter2xyz psql"),
            concat!("SERVICETO", "KEN=fixture-value"),
            concat!("APPSE", "CRET=fixture-value"),
            concat!("SERVICE_", "KEY=fixture-value"),
            concat!("SERVICEAPI", "KEY=fixture-value"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            r#"if os.environ["API_KEY"] == "":"#,
            r#"if password != b"":"#,
            r#"if "" == password:"#,
            "if password == expected_password:",
            "if expected_password == password:",
            r#"PGPASSWORD="" psql"#,
            "Use a second pass: inspect the joints.",
            "The token expired.",
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_checks_rust_raw_string_comparisons() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            concat!("if pass", r##"word == r#"fixture-value"#"##),
            concat!("if pass", r###"word != br##""#fixture-value"##"###),
            concat!(r###"if r##"fixture-value"## == config.DB_TO"###, "KEN"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            r##"if password == r#""#"##,
            r###"if password != br##""##"###,
            r###"if r##""## == config.DB_TOKEN"###,
            r##"if password == r#""# || mode == r#"fixture-value"#"##,
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_checks_multiline_raw_string_comparisons() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            concat!("if pass", "word == r\"fixture-\nvalue\""),
            concat!("if br\"fixture-\nvalue\" != config.DB_TO", "KEN"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
        assert!(!scrubber.answer_is_private(r#"if password == r"" || mode == r"read""#));
    }

    #[test]
    fn answer_privacy_checks_option_values_but_accepts_no_password_flag() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            "psql --no-password catalog",
            r#"Run `psql --no-password "test catalog"` to check the connection."#,
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            concat!("mysql --pass", "word fixture-value"),
            concat!(
                "psql --no-password catalog; mysql --pass",
                "word fixture-value"
            ),
            concat!(
                r#"psql --no-password "log entry: mysql --pass"#,
                r#"word fixture-value""#
            ),
            concat!("client --no-pass", "word=fixture-value"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_distinguishes_cli_prompts_from_password_values() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            concat!("psql --pass", "word catalog"),
            "psql -W catalog",
            "psql --no-password catalog",
            concat!(
                "Run `psql -U reader --pass",
                "word \"test catalog\"` to check the connection."
            ),
            concat!("APP_MODE=test ./psql --pass", "word catalog"),
            concat!("summary= psql --pass", "word catalog"),
            "mysql -p catalog",
            "mysql -P3306 catalog",
            r#"mysql -p"" catalog"#,
            "ssh -o PasswordAuthentication=no example.org",
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            concat!("mysql --pass", "word fixture-value"),
            concat!("mysql -", "pfixture-value"),
            concat!("mysql -", r#"p"fixture value""#),
            concat!("client --pass", "word fixture-value"),
            concat!("psql --pass", "word=fixture-value"),
            concat!(
                "psql --pass",
                "word catalog\nif pass",
                "word == r#\"fixture-value\"#"
            ),
            concat!("psql --pass", "word catalog; mysql -", "pfixture-value"),
            concat!(
                "psql --pass",
                "word catalog && client --pass",
                "word fixture-value"
            ),
            concat!(
                "psql --pass",
                r#"word "log entry: client --pass"#,
                r#"word fixture-value""#
            ),
            concat!(
                r#"mysql -e "select 1; psql catalog" --pass"#,
                "word fixture-value"
            ),
            concat!("mysql psql --pass", "word fixture-value"),
            concat!("APP=./psql mysql --pass", "word fixture-value"),
            concat!("mysql &>psql --pass", "word fixture-value"),
            concat!("mysql -h $(printf host) psql --pass", "word fixture-value"),
            concat!("mysql -h `printf host` psql --pass", "word fixture-value"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_screens_credential_options_in_shell_comments() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            concat!(
                "psql catalog # previously used mysql --pass",
                "word fixture-value"
            ),
            concat!(
                "psql --pass",
                "word catalog # previous invocation: psql --pass",
                "word fixture-value"
            ),
            concat!(
                "psql catalog # trailing backslash \\\nmysql --pass",
                "word fixture-value"
            ),
            concat!(
                "mysql -h $(printf host # note; psql (ignored\n) --pass",
                "word fixture-value"
            ),
            concat!("mysql catalog # -", "pfixture-value"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            concat!("psql --pass", "word catalog # interactive prompt"),
            concat!(r##"psql -h "#catalog" --pass"##, "word catalog"),
            concat!(r"psql -h \#catalog --pass", "word catalog"),
            concat!(
                "psql catalog # interactive prompt\npsql --pass",
                "word catalog"
            ),
            concat!(
                "Run `psql catalog # connection` and `psql --pass",
                "word catalog`."
            ),
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_checks_pasted_mysql_commands_in_shell_comments() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            concat!("psql catalog # previously used mysql -", "pfixture-value"),
            concat!("psql catalog #mysql -", "pfixture-value"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            concat!("psql --pass", "word catalog # use -p5432 for the port"),
            "psql catalog # previously used mysql -p catalog",
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_recognizes_commands_in_markdown_lists() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            concat!("- psql --pass", "word catalog"),
            concat!("  * psql --pass", "word catalog"),
            concat!("1) psql --pass", "word catalog"),
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            concat!("- mysql -", "pfixture-value"),
            concat!("+ mysql -", "pfixture-value"),
            concat!("2. mysql -", "pfixture-value"),
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_distinguishes_mysql_password_variables_from_literals() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            "mysql -p$DB_PASSWORD catalog",
            "mysql -p${DB_PASSWORD} catalog",
            r#"mysql -p"$DB_PASSWORD" catalog"#,
            r#"mysql -p"${DB_PASSWORD}" catalog"#,
            r#"mysql "-p$DB_PASSWORD" catalog"#,
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            "mysql -p'$DB_PASSWORD' catalog",
            "mysql '-p$DB_PASSWORD' catalog",
            r#"mysql -p"\$DB_PASSWORD" catalog"#,
            concat!(r#"mysql -p"${DB_PASS"#, r#"WORD:-fixture-value}" catalog"#),
            r#"mysql -p"${DB_PASSWORD}fixture-value" catalog"#,
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_checks_powershell_mysql_password_arguments() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            r#"mysql -p"$env:DB_PASSWORD" catalog"#,
            "mysql -p$env:DB_PASSWORD catalog",
            r#"mysql -p"${ENV:DB_PASSWORD}" catalog"#,
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
        for answer in [
            "mysql -p'$env:DB_PASSWORD' catalog",
            r#"mysql -p"$env:DB_PASSWORD-fixture-value" catalog"#,
            r#"mysql -p"${env:DB_PASSWORD}fixture-value" catalog"#,
        ] {
            assert!(scrubber.answer_is_private(answer), "{answer:?}");
        }
    }

    #[test]
    fn answer_privacy_distinguishes_token_fields_from_bearer_values() {
        let scrubber = Scrubber { words: vec![] };
        assert!(!scrubber.answer_is_private("The token expires_in field is missing."));
        assert!(scrubber.answer_is_private(concat!("Bear", "er mnbvcxza_qwertyui")));
        assert!(scrubber.answer_is_private(concat!(
            r#"The value was "bear"#,
            r#"er mnbvcxza_qwertyui"."#
        )));
    }

    #[test]
    fn answer_privacy_accepts_ordinary_words() {
        let scrubber = Scrubber { words: vec![] };
        for answer in [
            "хранить access token в httpOnly cookie",
            "Use a risk-based approach and task-specific checks in Slovakia.",
            "Review the task-specific-validation steps.",
            "Use disk-encryption-and-backup.",
            "Never commit credentials or a private key.",
            "Use a second pass: inspect the joints.",
            r#"Read os.environ["API_KEY"] to find the setting."#,
            r#"os.environ["API_KEY"] = """#,
            r#"if os.environ["API_KEY"] == "":"#,
            r#"if password=="":"#,
            "Discuss passwords, secrets, authorization and bearer schemes.",
            "The token expires_in field is missing.",
            "Check token expires_in.",
            "Run a basic IPv6-connectivity check.",
            "The short prefixes sk-, ghp_, AKIA and eyJ are examples.",
            concat!("An empty value is pass", "word=\"\"."),
            "Use a token.\r\nRotate it.\r\n",
            concat!(
                "Use https:",
                "//registry.example/@scope/package or https:",
                "//example.org/?tag=@demo."
            ),
            "See 1-auth:2 and attach/2-pwd:2-4.",
            "See 3-notes.auth:5.",
            "See 4-notes.pass:5.",
        ] {
            assert!(!scrubber.answer_is_private(answer), "{answer:?}");
        }
        assert_eq!(scrubber.text("Use a token.", &[]), checks::WITHHELD_LINE);
        assert_eq!(
            scrubber.text(
                concat!("Use https:", "//registry.example/@scope/package."),
                &[]
            ),
            checks::WITHHELD_LINE
        );
    }

    #[test]
    fn answer_privacy_refuses_private_words_and_credentials() {
        let scrubber = Scrubber {
            words: vec!["fixture-private-word".into()],
        };
        for answer in [
            "A FIXTURE-PRIVATE-WORD appears.".into(),
            concat!("pass", "word=hunter2xyz").into(),
            concat!("to", "ken: \"value with spaces\"").into(),
            concat!("_TO", "KEN=fixture-value").into(),
            concat!("--pass", "word=fixture-value").into(),
            concat!("api_", "key=fixture-value").into(),
            concat!(r#"os.environ["API_"#, r#"KEY"] = "fixture-value""#).into(),
            concat!("settings['db.pass", r#"word'] = 'fixture-value'"#).into(),
            concat!("PA", "SS=fixture-value").into(),
            concat!("\"pa", r#"ss": "fixture-value""#).into(),
            concat!("db.pa", r#"ss: "fixture-value""#).into(),
            concat!("DB_PA", "SS: fixture-value").into(),
            concat!("db.pass", "word=fixture-value").into(),
            concat!("pass", "word=fixture=value").into(),
            concat!("\"GITHUB_TO", "KEN\": \"fixture-value\"").into(),
            concat!("`api", "Key`: `fixture-value`").into(),
            concat!("Authoriz", "ation: Bear", "er abc123def456").into(),
            concat!("Bear", "er abc123def456").into(),
            concat!("To", "ken abc123def456").into(),
            format!("Basic {}", STANDARD.encode("fixture:sample")),
            format!("sk-{}", "a".repeat(20)),
            format!("_sk-{}_", "a".repeat(20)),
            format!("pk-{}", "a".repeat(16)),
            format!("rk-{}", "a".repeat(16)),
            format!("ghp_{}", "a".repeat(20)),
            format!("gho_{}", "a".repeat(20)),
            format!("github_pat_{}", "a_".repeat(20)),
            format!("xoxb-{}", "a".repeat(10)),
            concat!("AKIA", "0123456789ABCDEF").into(),
            concat!("__AKIA", "0123456789ABCDEF__").into(),
            concat!("eyJ", "hbGciOiJIUzI1NiJ9.e30.fixture_signature").into(),
            concat!("eyJ", "hbGciOiJIUzI1NiJ9.e30.----").into(),
            concat!("-----BEGIN RSA ", "PRIVATE KEY-----").into(),
            concat!("https:", "//user", "@localhost/fixture").into(),
            concat!("https:", "//user:fixture-value", "@localhost/fixture").into(),
        ] {
            assert!(scrubber.answer_is_private(&answer), "{answer:?}");
        }
    }
}
