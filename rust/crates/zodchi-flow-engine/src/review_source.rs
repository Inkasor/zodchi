//! Source diffs can show names used to look up configuration. Keep the stricter
//! screening for other material, and describe omissions in the local receipt.

use crate::{
    checks,
    git::Git,
    input_common::{key_or_credential_shape, Scrubber, PRIVATE_WITHHELD},
    patch,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::Path,
};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};

const LITERAL: &str = "[literal withheld]";

// An approved line may reach a reviewer but must not be echoed into records.
pub fn scrub_review(
    value: &mut Value,
    scrubber: &Scrubber,
    places: &[(String, &str)],
    lines: &[String],
) {
    fn clean(
        text: &str,
        scrubber: &Scrubber,
        places: &[(String, &str)],
        lines: &[String],
    ) -> String {
        fn reconstructed(code: &str, scrubber: &Scrubber, quoted: bool) -> String {
            let trimmed = code.trim();
            let assignment = trimmed.split_once('=').is_some_and(|(left, right)| {
                let name = left.trim();
                !name.is_empty()
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && !right.starts_with('=')
            });
            if checks::credential_line(trimmed) {
                if let Some(screened) = source_line(code) {
                    return screened;
                }
                if trimmed.starts_with("//") || (quoted && trimmed.starts_with('#')) || assignment {
                    return screen_with_locations(trimmed, &[], scrubber, &[]).0;
                }
            }
            code.to_owned()
        }

        let mut text = text.to_owned();
        for line in lines {
            for spelling in [line.as_str(), line.trim_end_matches('\r'), line.trim()] {
                if !spelling.is_empty() {
                    text = text.replace(spelling, "[withheld line]");
                }
            }
        }
        let mut fenced = false;
        let screened: Vec<_> = scrubber
            .design_lines(&text)
            .map(|(line, reason)| {
                let fence = line.trim_start().starts_with("```");
                let quoted = fenced;
                if fence {
                    fenced = !fenced;
                }
                if let Some(reason) = reason {
                    reason.marker().to_owned()
                } else if fence {
                    line.to_owned()
                } else {
                    // Screen code on its own, so quoted identifiers do not turn prose
                    // into a source line. Also handle an unquoted excerpt after a label.
                    let whole = reconstructed(line, scrubber, quoted);
                    if whole != line {
                        whole
                    } else {
                        let mut parts = line.split('`');
                        let mut result = parts.next().unwrap_or("").to_owned();
                        for (index, part) in parts.enumerate() {
                            result.push('`');
                            if index % 2 == 0 {
                                result.push_str(&reconstructed(part, scrubber, true));
                            } else {
                                result.push_str(part);
                            }
                        }
                        if let Some((label, excerpt)) = result.split_once(':') {
                            let screened = reconstructed(excerpt, scrubber, quoted);
                            if screened != excerpt {
                                return format!("{label}: {}", screened.trim_start());
                            }
                        }
                        result
                    }
                }
            })
            .collect();
        checks::screen_paths(screened.iter().map(String::as_str), places)
    }
    match value {
        Value::String(text) => *text = clean(text, scrubber, places, lines),
        Value::Array(items) => {
            for item in items {
                scrub_review(item, scrubber, places, lines);
            }
        }
        Value::Object(fields) => {
            let original = std::mem::take(fields);
            for (key, mut item) in original {
                scrub_review(&mut item, scrubber, places, lines);
                fields.insert(clean(&key, scrubber, places, lines), item);
            }
        }
        _ => {}
    }
}

pub fn source_path(path: &str) -> bool {
    if !patch::plain(path) {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    !name.starts_with(".env")
        && !["auth.json", "credentials.json", "id_rsa", "id_ed25519"].contains(&name.as_str())
        && ![".pem", ".key", ".pfx", ".p12"]
            .iter()
            .any(|extension| name.ends_with(extension))
}

pub struct File<'a> {
    pub path: &'a str,
    pub regular: bool,
}

#[derive(Clone, Copy)]
pub enum FileLine {
    Base(usize),
    Candidate(usize),
}

pub struct Omission<'a> {
    pub file: Option<&'a str>,
    pub diff_line: usize,
    pub reason: &'static str,
    scope: &'static str,
    pub file_line: Option<FileLine>,
}

pub const DIFF_ARGS: &[&str] = &[
    "diff",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--submodule=short",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

pub struct ReviewNumstat<'a> {
    rows: String,
    git: &'a Git,
    base: &'a str,
    head: &'a str,
}

fn read_numstat(git: &Git, args: &[&str], env: &[(&str, OsString)]) -> Option<String> {
    let output = git.output(args, env, None).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// All three views must describe the same diff queue, including path restrictions.
pub fn read_review_diff<'a>(
    git: &'a Git,
    base: &'a str,
    head: &'a str,
    options: &[&str],
    paths: &[String],
    env: &[(&str, OsString)],
    alignment_error: &str,
) -> Result<(String, String, ReviewNumstat<'a>)> {
    let mut args = DIFF_ARGS.to_vec();
    args.extend_from_slice(options);
    args.extend([base, head, "--"]);
    args.extend(paths.iter().map(String::as_str));
    let patch = git.run_env(&args, env, None)?;
    args.splice(1..1, ["--raw", "-z", "--no-abbrev"]);
    let raw = git.run_env(&args, env, None)?;
    args[1] = "--numstat";
    let rows = read_numstat(git, &args, env).ok_or_else(|| GatewayError(alignment_error.into()))?;
    Ok((
        patch,
        raw,
        ReviewNumstat {
            rows,
            git,
            base,
            head,
        },
    ))
}

/// Recompute the branch-review screening from pinned commits. The returned receipts
/// contain no line text; their digests bind the exact blob bytes to this run and head.
pub fn branch_privacy(
    git: &Git,
    run: &Value,
    id: &str,
    scrubber: &Scrubber,
    places: &[(String, &str)],
    allowed: &[Value],
) -> Result<(String, Vec<Value>, Vec<String>)> {
    let base = run["base"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing review base.".into()))?;
    let head = run["head"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing review head.".into()))?;
    let head_ref = run["inputs"]["args"]["head"].as_str().unwrap_or("HEAD");
    if git.rev(&format!("{head_ref}^{{commit}}"))? != head {
        return fail("The reviewed head changed after screening; start a new review.");
    }
    let excluded: Vec<String> = run["excludedDiff"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["path"].as_str())
        .map(|path| format!(":(exclude,literal){path}"))
        .collect();
    let (diff, raw, stats) = read_review_diff(
        git,
        base,
        head,
        &["--no-renames"],
        &excluded,
        &[("GIT_LITERAL_PATHSPECS", "0".into())],
        "Cannot align review diff for privacy screening.",
    )?;
    let mut fields = raw.split_terminator('\0');
    let mut files = Vec::new();
    while let Some(header) = fields.next() {
        let path = fields
            .next()
            .ok_or_else(|| GatewayError("Cannot align review diff.".into()))?;
        let mut header = header.split_ascii_whitespace();
        let regular = matches!(header.next(), Some(":000000" | ":100644" | ":100755"))
            && matches!(header.next(), Some("000000" | "100644" | "100755"));
        files.push(File { path, regular });
    }
    let added = added_candidate_lines(&diff, &files, &raw, &stats)
        .ok_or_else(|| GatewayError("Cannot align review diff for privacy screening.".into()))?;
    let (screened, omissions) = screen_with_locations(&diff, &files, scrubber, places);
    let mut lines: Vec<String> = screened.split('\n').map(String::from).collect();
    let mut receipts = Vec::new();
    let mut approved_lines = Vec::new();
    let mut blobs: HashMap<&str, Vec<u8>> = HashMap::new();
    for omission in omissions {
        let (Some(file), Some(FileLine::Candidate(number))) = (omission.file, omission.file_line)
        else {
            continue;
        };
        if !added.contains(&(file, number)) {
            continue;
        }
        let visible_file = scrubber
            .text(file, places)
            .replace('\r', "\\r")
            .replace('\n', "\\n");
        if !blobs.contains_key(file) {
            let bytes = git
                .show(head, file)?
                .ok_or_else(|| GatewayError("Missing review blob.".into()))?;
            blobs.insert(file, bytes);
        }
        let bytes = blobs[file]
            .split(|byte| *byte == b'\n')
            .nth(number - 1)
            .ok_or_else(|| GatewayError("Cannot locate a withheld review line.".into()))?;
        let mut binding = Vec::new();
        let line_number = number.to_string();
        for part in [
            b"branch-review privacy line v1".as_slice(),
            id.as_bytes(),
            head.as_bytes(),
            file.as_bytes(),
            line_number.as_bytes(),
            bytes,
        ] {
            binding.extend_from_slice(&(part.len() as u64).to_be_bytes());
            binding.extend_from_slice(part);
        }
        let digest = sha256_hex(binding);
        let receipt = json!({"file": visible_file, "line": number, "reason": omission.reason, "digest": digest});
        if allowed.iter().any(|entry| entry == &receipt) {
            let content = std::str::from_utf8(bytes)
                .map_err(|_| GatewayError("A withheld line is not UTF-8.".into()))?;
            lines[omission.diff_line - 1] = format!("+{content}");
            approved_lines.push(content.to_string());
        }
        receipts.push(receipt);
    }
    Ok((
        checks::screen_paths(lines.iter().map(String::as_str), places),
        receipts,
        approved_lines,
    ))
}

fn hunk_start(header: &str) -> Option<(usize, usize)> {
    let ((base, _), (candidate, _)) = hunk_ranges(header)?;
    Some((base, candidate))
}

fn hunk_ranges(header: &str) -> Option<((usize, usize), (usize, usize))> {
    let mut fields = header.strip_prefix("@@ ")?.split_ascii_whitespace();
    let range = |field: &str, prefix: char| {
        let mut parts = field.strip_prefix(prefix)?.split(',');
        let start = parts.next()?.parse::<usize>().ok()?;
        let count = match parts.next() {
            Some(count) => count.parse::<usize>().ok()?,
            None => 1,
        };
        if parts.next().is_some()
            || (start == 0 && count != 0)
            || start.checked_add(count).is_none()
        {
            return None;
        }
        Some((start, count))
    };
    let base = range(fields.next()?, '-')?;
    let candidate = range(fields.next()?, '+')?;
    (fields.next()? == "@@").then_some((base, candidate))
}

fn hunk_line((base, candidate): &mut (usize, usize), line: &str) -> Option<FileLine> {
    match line.as_bytes().first() {
        Some(b'-') => {
            let location = FileLine::Base(*base);
            *base += 1;
            Some(location)
        }
        Some(b'+' | b' ') | None => {
            let location = FileLine::Candidate(*candidate);
            *candidate += 1;
            *base += (line.is_empty() || line.starts_with(' ')) as usize;
            Some(location)
        }
        _ => None,
    }
}

// Git quotes each path separately, using octal escapes for non-ASCII bytes when
// core.quotePath is enabled. Accept either setting without guessing the config.
fn patch_path(prefix: &str, path: &str, quote_non_ascii: bool) -> String {
    let bytes = format!("{prefix}{path}").into_bytes();
    let quoted = bytes
        .iter()
        .any(|&b| b < 32 || b == 127 || b == b'"' || b == b'\\' || (quote_non_ascii && b >= 128));
    if !quoted {
        return String::from_utf8(bytes).unwrap();
    }
    let mut result = vec![b'"'];
    for b in bytes {
        match b {
            b'"' => result.extend_from_slice(b"\\\""),
            b'\\' => result.extend_from_slice(b"\\\\"),
            7 => result.extend_from_slice(b"\\a"),
            8 => result.extend_from_slice(b"\\b"),
            b'\t' => result.extend_from_slice(b"\\t"),
            b'\n' => result.extend_from_slice(b"\\n"),
            11 => result.extend_from_slice(b"\\v"),
            12 => result.extend_from_slice(b"\\f"),
            b'\r' => result.extend_from_slice(b"\\r"),
            0..=31 | 127 => result.extend_from_slice(format!("\\{b:03o}").as_bytes()),
            128..=255 if quote_non_ascii => {
                result.extend_from_slice(format!("\\{b:03o}").as_bytes())
            }
            _ => result.push(b),
        }
    }
    result.push(b'"');
    String::from_utf8(result).unwrap()
}

fn section_path(header: &str, old: &str, new: &str) -> bool {
    [true, false].into_iter().any(|quote| {
        header
            == format!(
                "diff --git {} {}",
                patch_path("a/", old, quote),
                patch_path("b/", new, quote)
            )
    })
}

fn regular_mode(mode: &str) -> bool {
    matches!(mode, "100644" | "100755")
}

struct RawChange<'a> {
    old_mode: &'a str,
    new_mode: &'a str,
    old_id: &'a str,
    new_id: &'a str,
    status: char,
    old: &'a str,
    new: &'a str,
}

fn raw_changes(raw: &str) -> Option<Vec<RawChange<'_>>> {
    if !raw.is_empty() && !raw.ends_with('\0') {
        return None;
    }
    let mut fields = raw.split_terminator('\0');
    let mut changes = Vec::new();
    while let Some(header) = fields.next() {
        let parts: Vec<_> = header.split_ascii_whitespace().collect();
        let [old_mode, new_mode, old_id, new_id, status] = parts.as_slice() else {
            return None;
        };
        let (new_mode, old_id, new_id, status) = (*new_mode, *old_id, *new_id, *status);
        let old_mode = old_mode.strip_prefix(':')?;
        let valid_mode =
            |mode: &str| matches!(mode, "000000" | "100644" | "100755" | "120000" | "160000");
        let valid_id = |id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid_mode(old_mode) || !valid_mode(new_mode) || !valid_id(old_id) || !valid_id(new_id)
        {
            return None;
        }
        let kind = status.chars().next()?;
        if !matches!(kind, 'A' | 'D' | 'M' | 'T' | 'R' | 'C')
            || (matches!(kind, 'R' | 'C')
                && (status.len() == 1 || !status[1..].bytes().all(|b| b.is_ascii_digit())))
            || (!matches!(kind, 'R' | 'C') && status.len() != 1)
        {
            return None;
        }
        let old_zero = old_id.bytes().all(|b| b == b'0');
        let new_zero = new_id.bytes().all(|b| b == b'0');
        if (old_mode == "000000") != old_zero || (new_mode == "000000") != new_zero {
            return None;
        }
        let same_type = old_mode.get(..2) == new_mode.get(..2);
        if !match kind {
            'A' => old_zero && !new_zero,
            'D' => !old_zero && new_zero,
            'T' => !old_zero && !new_zero && !same_type,
            _ => !old_zero && !new_zero && same_type,
        } {
            return None;
        }
        let old = fields.next()?;
        let new = if matches!(kind, 'R' | 'C') {
            fields.next()?
        } else {
            old
        };
        if old.is_empty() || new.is_empty() {
            return None;
        }
        changes.push(RawChange {
            old_mode,
            new_mode,
            old_id,
            new_id,
            status: kind,
            old,
            new,
        });
    }
    Some(changes)
}

fn matching_id(patch: &str, raw: &str) -> bool {
    !patch.is_empty()
        && patch.bytes().all(|b| b.is_ascii_hexdigit())
        && (raw.starts_with(patch) || patch.starts_with(raw))
}

fn marker_path(value: &str, prefix: &str, path: &str) -> bool {
    [true, false].into_iter().any(|quote| {
        let expected = patch_path(prefix, path, quote);
        value == expected || value.strip_suffix('\t') == Some(expected.as_str())
    })
}

fn empty_blob(id: &str) -> bool {
    const EMPTY: [&str; 2] = [
        "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
        "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
    ];
    id.len() >= 7 && EMPTY.iter().any(|empty| empty.starts_with(id))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stat {
    Text(usize, usize),
    Binary,
}

// With -z a rename or copy has an empty path field followed by two NUL-terminated names.
fn next_stat<'a>(
    fields: &mut impl Iterator<Item = &'a str>,
    old: &str,
    new: &str,
    paired: bool,
) -> Option<Stat> {
    let mut row = fields.next()?.splitn(3, '\t');
    let (added, deleted, path) = (row.next()?, row.next()?, row.next()?);
    if paired {
        if !path.is_empty() || fields.next()? != old || fields.next()? != new {
            return None;
        }
    } else if path != new {
        return None;
    }
    if (added, deleted) == ("-", "-") {
        return Some(Stat::Binary);
    }
    let count = |value: &str| {
        if !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse::<usize>().ok()
    };
    Some(Stat::Text(count(added)?, count(deleted)?))
}

impl ReviewNumstat<'_> {
    fn for_path(&self, base: &str, head: &str, path: &str) -> Option<Stat> {
        let mut args = DIFF_ARGS.to_vec();
        args.extend(["--numstat", "-z", "--no-renames", base, head, "--", path]);
        let row = read_numstat(self.git, &args, &[])?;
        let mut fields = row.strip_suffix('\0')?.split('\0');
        let stat = next_stat(&mut fields, path, path, false)?;
        fields.next().is_none().then_some(stat)
    }
}

fn text_hunks(lines: &[&str], expected: Stat) -> bool {
    let mut remaining: Option<(usize, usize)> = None;
    let mut marker_sides = None;
    let (mut old_ended, mut new_ended) = (false, false);
    let (mut added, mut deleted) = (0, 0);
    let mut changed_in_hunk = false;
    for line in lines {
        if line.starts_with("@@ ") {
            if remaining.is_some_and(|counts| counts != (0, 0) || !changed_in_hunk) {
                return false;
            }
            let Some(((_, old_count), (_, new_count))) = hunk_ranges(line) else {
                return false;
            };
            if old_count == 0 && new_count == 0 {
                return false;
            }
            remaining = Some((old_count, new_count));
            marker_sides = None;
            changed_in_hunk = false;
        } else if *line == "\\ No newline at end of file" {
            let Some((old, new)) = marker_sides.take() else {
                return false;
            };
            old_ended |= old;
            new_ended |= new;
        } else {
            let Some((old, new)) = remaining.as_mut() else {
                return false;
            };
            let (old_used, new_used) = match line.as_bytes().first() {
                Some(b' ') | None => (1, 1),
                Some(b'-') => (1, 0),
                Some(b'+') => (0, 1),
                _ => return false,
            };
            if (old_used != 0 && old_ended) || (new_used != 0 && new_ended) {
                return false;
            }
            if old_used != new_used {
                added += new_used;
                deleted += old_used;
                changed_in_hunk = true;
            }
            let (Some(next_old), Some(next_new)) =
                (old.checked_sub(old_used), new.checked_sub(new_used))
            else {
                return false;
            };
            *old = next_old;
            *new = next_new;
            marker_sides = Some((old_used != 0, new_used != 0));
        }
    }
    remaining == Some((0, 0)) && changed_in_hunk && expected == Stat::Text(added, deleted)
}

fn binary_blocks(git: &Git, section: &[&str], payload: &[&str]) -> bool {
    // Screening can forward these lines to a reviewer, though none are owner-eligible.
    // Git emits a forward and reverse block. Its read-only apply parser decodes each
    // base85/zlib stream and checks its expanded size against the literal/delta header.
    let mut lines = payload.iter().copied();
    for _ in 0..2 {
        let Some(header) = lines.next() else {
            return false;
        };
        let Some(size) = header
            .strip_prefix("literal ")
            .or_else(|| header.strip_prefix("delta "))
        else {
            return false;
        };
        if size.is_empty() || !size.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if !lines.next().is_some_and(|line| !line.is_empty()) {
            return false;
        }
        if !lines.any(|line| line.is_empty()) {
            return false;
        }
    }
    if lines.next().is_some() {
        return false;
    }
    let patch = format!("{}\n", section.join("\n"));
    git.run_env(
        &["apply", "--numstat", "-z", "-"],
        &[],
        Some(patch.as_bytes()),
    )
    .is_ok_and(|row| row.starts_with("-\t-\t"))
}

fn section_matches(lines: &[&str], change: &RawChange<'_>, expected: Stat, git: &Git) -> bool {
    let RawChange {
        old,
        new,
        old_mode,
        new_mode,
        old_id,
        new_id,
        status: kind,
    } = *change;
    if !lines
        .first()
        .is_some_and(|line| section_path(line, old, new))
    {
        return false;
    }
    let mut index = false;
    let mut old_header = false;
    let mut new_header = false;
    let mut from = false;
    let mut to = false;
    let mut old_marker = false;
    let mut new_marker = false;
    let mut content = false;
    for (offset, line) in lines[1..].iter().enumerate() {
        if line.starts_with("@@ ") {
            if !old_marker || !new_marker || !text_hunks(&lines[offset + 1..], expected) {
                return false;
            }
            content = true;
            break;
        }
        if line.starts_with("Binary files ") {
            let valid = [true, false].into_iter().any(|quote| {
                let before = if old_mode == "000000" {
                    "/dev/null".to_owned()
                } else {
                    patch_path("a/", old, quote)
                };
                let after = if new_mode == "000000" {
                    "/dev/null".to_owned()
                } else {
                    patch_path("b/", new, quote)
                };
                *line == format!("Binary files {before} and {after} differ")
            });
            if expected != Stat::Binary
                || old_marker
                || new_marker
                || !valid
                || offset + 2 != lines.len()
            {
                return false;
            }
            content = true;
            break;
        }
        if *line == "GIT binary patch" {
            if expected != Stat::Binary
                || old_marker
                || new_marker
                || !binary_blocks(git, lines, &lines[offset + 2..])
            {
                return false;
            }
            content = true;
            break;
        }
        if let Some(mode) = line
            .strip_prefix("deleted file mode ")
            .or_else(|| line.strip_prefix("old mode "))
        {
            if old_header || mode != old_mode {
                return false;
            }
            old_header = true;
        } else if let Some(mode) = line
            .strip_prefix("new file mode ")
            .or_else(|| line.strip_prefix("new mode "))
        {
            if new_header || mode != new_mode {
                return false;
            }
            new_header = true;
        } else if let Some(value) = line.strip_prefix("index ") {
            let mut fields = value.split_ascii_whitespace();
            let Some((before, after)) = fields.next().and_then(|ids| ids.split_once("..")) else {
                return false;
            };
            if index || !matching_id(before, old_id) || !matching_id(after, new_id) {
                return false;
            }
            if let Some(mode) = fields.next() {
                if mode != old_mode || mode != new_mode || fields.next().is_some() {
                    return false;
                }
            }
            index = true;
        } else if let Some(path) = if kind == 'R' {
            line.strip_prefix("rename from ")
        } else if kind == 'C' {
            line.strip_prefix("copy from ")
        } else {
            None
        } {
            if from || !marker_path(path, "", old) {
                return false;
            }
            from = true;
        } else if let Some(path) = if kind == 'R' {
            line.strip_prefix("rename to ")
        } else if kind == 'C' {
            line.strip_prefix("copy to ")
        } else {
            None
        } {
            if to || !marker_path(path, "", new) {
                return false;
            }
            to = true;
        } else if line.starts_with("rename ") || line.starts_with("copy ") {
            return false;
        } else if let Some(path) = line.strip_prefix("--- ") {
            if old_marker
                || (if old_mode == "000000" {
                    path != "/dev/null"
                } else {
                    !marker_path(path, "a/", old)
                })
            {
                return false;
            }
            old_marker = true;
        } else if let Some(path) = line.strip_prefix("+++ ") {
            if new_marker
                || (if new_mode == "000000" {
                    path != "/dev/null"
                } else {
                    !marker_path(path, "b/", new)
                })
            {
                return false;
            }
            new_marker = true;
        } else if !line.starts_with("similarity index ")
            && !line.starts_with("dissimilarity index ")
        {
            return false;
        }
    }
    let headers = match kind {
        'A' => new_header && !old_header,
        'D' => old_header && !new_header,
        'R' | 'C' => from && to && (old_mode == new_mode || (old_header && new_header)),
        _ => {
            if old_mode == new_mode {
                !old_header && !new_header
            } else {
                old_header && new_header
            }
        }
    };
    let empty_change = (kind == 'A' && empty_blob(new_id)) || (kind == 'D' && empty_blob(old_id));
    headers
        && old_marker == new_marker
        && (index || old_id == new_id || empty_change)
        && (content
            || ((old_id == new_id || empty_change)
                && matches!(expected, Stat::Text(0, 0) | Stat::Binary)))
}

/// Candidate coordinates of added regular-text lines after raw metadata and
/// independent numstat counts have been matched to every patch section.
pub fn added_candidate_lines<'a>(
    diff: &str,
    files: &[File<'a>],
    raw: &str,
    stats: &ReviewNumstat<'_>,
) -> Option<HashSet<(&'a str, usize)>> {
    let changes = raw_changes(raw)?;
    if changes.len() != files.len() {
        return None;
    }
    let mut sections: Vec<Vec<&str>> = Vec::new();
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            sections.push(Vec::new());
        }
        sections.last_mut()?.push(line);
    }
    let mut sections = sections.iter();
    let mut added = HashSet::new();
    if !stats.rows.is_empty() && !stats.rows.ends_with('\0') {
        return None;
    }
    let mut rows = stats.rows.split_terminator('\0');
    let mut empty_tree = None;
    for (change, file) in changes.iter().zip(files) {
        let stat = next_stat(
            &mut rows,
            change.old,
            change.new,
            matches!(change.status, 'R' | 'C'),
        )?;
        if file.path != change.new
            || (file.regular
                && (!regular_mode(change.old_mode) && change.old_mode != "000000"
                    || !regular_mode(change.new_mode) && change.new_mode != "000000"
                    || matches!(change.status, 'R' | 'C')))
        {
            return None;
        }
        let section = if change.status == 'T' {
            // The paired numstat discounts common lines, while the patch prints
            // the entire deletion and addition. Count each half against the empty tree.
            if empty_tree.is_none() {
                empty_tree = Some(
                    stats
                        .git
                        .run_env(&["hash-object", "-t", "tree", "--stdin"], &[], Some(b""))
                        .ok()?,
                );
            }
            let empty = empty_tree.as_deref()?.trim();
            let before = stats.for_path(stats.base, empty, change.old)?;
            let after = stats.for_path(empty, stats.head, change.new)?;
            let paired = match (before, after) {
                (Stat::Binary, _) | (_, Stat::Binary) => Stat::Binary,
                (Stat::Text(0, 0), Stat::Text(added, 0)) => Stat::Text(added, 0),
                (Stat::Text(0, deleted), Stat::Text(0, 0)) => Stat::Text(0, deleted),
                // The half counts alone cannot determine how many lines were common.
                (Stat::Text(0, _), Stat::Text(_, 0)) => {
                    stats.for_path(stats.base, stats.head, change.new)?
                }
                _ => return None,
            };
            if stat != paired {
                return None;
            }
            let deleted = sections.next()?;
            let deletion = RawChange {
                new_mode: "000000",
                new_id: "0000000",
                status: 'D',
                ..*change
            };
            if !section_matches(deleted, &deletion, before, stats.git) {
                return None;
            }
            let added_section = sections.next()?;
            let addition = RawChange {
                old_mode: "000000",
                old_id: "0000000",
                status: 'A',
                ..*change
            };
            if !section_matches(added_section, &addition, after, stats.git) {
                return None;
            }
            added_section
        } else {
            let section = sections.next()?;
            if !section_matches(section, change, stat, stats.git) {
                return None;
            }
            section
        };
        let eligible = (file.regular || (change.status == 'T' && regular_mode(change.new_mode)))
            && !section.iter().any(|line| {
                line.starts_with("Binary files ")
                    || line.starts_with("GIT binary patch")
                    || line.contains('\0')
            });
        let mut position = None;
        for line in section.iter().skip(1) {
            if line.starts_with("@@ ") {
                position = Some(hunk_start(line)?);
                continue;
            }
            if let Some(position) = position.as_mut() {
                let location = hunk_line(position, line);
                if line.starts_with('+') && eligible {
                    let Some(FileLine::Candidate(number)) = location else {
                        return None;
                    };
                    added.insert((file.path, number));
                }
            }
        }
    }
    if sections.next().is_some() || rows.next().is_some() {
        return None;
    }
    Some(added)
}

fn source_file(file: &File<'_>) -> bool {
    file.regular
        && source_path(file.path)
        && matches!(
            Path::new(file.path)
                .extension()
                .and_then(|ext| ext.to_str()),
            Some("rs" | "js" | "mjs" | "jsx" | "ts" | "tsx")
        )
}

pub fn screen(
    diff: &str,
    files: &[File<'_>],
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> (String, Vec<Value>) {
    let (text, omissions) = screen_with_locations(diff, files, scrubber, places);
    let mut safe_paths = HashMap::new();
    let receipt = omissions
        .into_iter()
        .map(|omission| {
            let file = omission.file.map(|path| {
                safe_paths
                    .entry(path)
                    .or_insert_with(|| scrubber.text(path, places))
                    .clone()
            });
            let (side, line) = match omission.file_line {
                Some(FileLine::Base(line)) => (Some("base"), Some(line)),
                Some(FileLine::Candidate(line)) => (Some("candidate"), Some(line)),
                None => (None, None),
            };
            json!({
                "stage": "diff screening", "file": file, "diffLine": omission.diff_line,
                "fileSide": side, "fileLine": line, "reason": omission.reason, "scope": omission.scope,
            })
        })
        .collect();
    (text, receipt)
}

pub fn screen_with_locations<'a>(
    diff: &str,
    files: &[File<'a>],
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> (String, Vec<Omission<'a>>) {
    let mut sections: Vec<Vec<&str>> = Vec::new();
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            sections.push(Vec::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push(line);
        }
    }
    let mut mapping = Vec::new();
    if sections.len() == files.len() {
        mapping.extend(0..files.len());
    } else {
        let mut section = 0;
        for (index, entry) in files.iter().enumerate() {
            let Some(first) = sections.get(section) else {
                break;
            };
            let split = sections.get(section + 1).is_some_and(|second| {
                section_path(first[0], entry.path, entry.path)
                    && section_path(second[0], entry.path, entry.path)
                    && first
                        .iter()
                        .any(|line| line.starts_with("deleted file mode "))
                    && second.iter().any(|line| line.starts_with("new file mode "))
            });
            mapping.push(index);
            section += 1;
            if split {
                mapping.push(index);
                section += 1;
            }
        }
        if mapping.len() != sections.len() || mapping.last().copied() != files.len().checked_sub(1)
        {
            mapping.clear();
        }
    }
    let mut next = mapping.into_iter();
    let mut file = None;
    let mut position = None;
    let mut key_or_shape = key_or_credential_shape();
    let mut withheld = Vec::new();
    let mut screened = Vec::new();
    for (index, line) in diff.lines().enumerate() {
        if line.starts_with("diff --git ") {
            file = next.next().and_then(|index| files.get(index));
            position = None;
        } else if line.starts_with("@@ ") {
            position = hunk_start(line);
        }
        let file_line = position
            .as_mut()
            .and_then(|position| hunk_line(position, line));
        let reason = if key_or_shape(line) || checks::credential_url(line) {
            Some("credential")
        } else if scrubber.has_private_word(line) {
            Some("private-word")
        } else {
            None
        };
        let record = |reason, scope| Omission {
            file: file.map(|entry| entry.path),
            diff_line: index + 1,
            reason,
            scope,
            file_line: file.and(file_line),
        };
        let hide = |reason| {
            let marker = if reason == "private-word" {
                PRIVATE_WITHHELD
            } else {
                checks::WITHHELD_LINE
            };
            (marker.to_string(), Some(record(reason, "line")))
        };
        let (visible, note) = if let Some(reason) = reason {
            hide(reason)
        } else if !checks::credential_line(line) {
            (line.to_string(), None)
        } else if let Some(code) = file_line
            .filter(|_| file.is_some_and(source_file))
            .and_then(|_| source_line(&line[1..]))
        {
            let note = (code != line[1..]).then(|| record("credential", "literal"));
            (format!("{}{code}", &line[..1]), note)
        } else {
            hide("credential")
        };
        withheld.extend(note);
        screened.push(visible);
    }
    (
        checks::screen_paths(screened.iter().map(String::as_str), places),
        withheld,
    )
}

fn env_name(name: &str) -> bool {
    name.len() <= 96
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name.contains('_')
        && name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

fn header_name(name: &str) -> bool {
    name.len() <= 96
        && !name.is_empty()
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn format_slot(text: &str) -> bool {
    text.strip_prefix('{')
        .and_then(|text| text.strip_suffix('}'))
        .is_some_and(|name| name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
}

/// Retain request header names and placeholders. Keep the request target screened.
fn http_template(value: &str) -> Option<String> {
    let mut lines = value.split(r"\r\n");
    let request = lines.next()?.split_ascii_whitespace().collect::<Vec<_>>();
    let [method @ ("GET" | "POST" | "PUT" | "PATCH" | "DELETE"), target, "HTTP/1.1"] =
        request.as_slice()
    else {
        return None;
    };
    let target = if format_slot(target) { target } else { LITERAL };
    let mut out = format!("{method} {target} HTTP/1.1");
    let mut body = false;
    for line in lines {
        out.push_str(r"\r\n");
        if line.is_empty() {
            body = true;
            continue;
        }
        if body {
            out.push_str(if format_slot(line) { line } else { LITERAL });
            continue;
        }
        let (name, value) = line.split_once(':')?;
        if !header_name(name) {
            return None;
        }
        out.push_str(name);
        out.push(':');
        let trimmed = value.trim();
        if format_slot(trimmed)
            || trimmed.strip_prefix("Bearer ").is_some_and(format_slot)
            || matches!(
                (name.to_ascii_lowercase().as_str(), trimmed),
                ("content-type", "application/json") | ("connection", "close" | "keep-alive")
            )
        {
            out.push_str(value);
        } else {
            out.push(' ');
            out.push_str(LITERAL);
        }
    }
    Some(out)
}

fn visible_literal(before: &str, value: &str) -> bool {
    let before = before.trim_end();
    value.is_empty()
        || (env_name(value)
            && [
                "env::var(",
                "env::var_os(",
                "getenv(",
                "env.get(",
                "process.env[",
            ]
            .iter()
            .any(|prefix| before.ends_with(prefix)))
        || (header_name(value)
            && [
                ".header(",
                ".equiv(",
                ".get_header(",
                ".set_header(",
                "HeaderName::from_static(",
            ]
            .iter()
            .any(|prefix| before.ends_with(prefix)))
}

/// Screen literals in a single syntactically simple source line. Comments,
/// alternate literal syntax and incomplete lines use the original whole-line rule.
fn source_line(code: &str) -> Option<String> {
    let line = code.trim_start();
    let declaration = ["let ", "const ", "export const ", "pub ", "if ", "return "]
        .iter()
        .any(|prefix| line.starts_with(prefix));
    let lookup = [
        ".header(",
        ".equiv(",
        ".get_header(",
        ".set_header(",
        "HeaderName::from_static(",
        "format!(",
    ]
    .iter()
    .any(|operation| line.contains(operation));
    if !declaration && !lookup {
        return None;
    }
    let bytes = code.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut cursor = 0;
    while let Some(&byte) = bytes.get(cursor) {
        let start = cursor;
        cursor += 1;
        if matches!(byte, b'"' | b'\'') {
            if start != 0 && bytes[start - 1].is_ascii_alphanumeric() {
                return None;
            }
            loop {
                match *bytes.get(cursor)? {
                    b'\\' => cursor += 2,
                    end if end == byte => break,
                    _ => cursor += 1,
                }
            }
            let value = &code[start + 1..cursor];
            cursor += 1;
            let before = &code[..start];
            out.push(byte as char);
            if visible_literal(before, value) {
                out.push_str(value);
            } else if let Some(template) = before
                .trim_end()
                .ends_with("format!(")
                .then(|| http_template(value))
                .flatten()
            {
                out.push_str(&template);
            } else {
                out.push_str(LITERAL);
            }
            out.push(byte as char);
        } else if byte.is_ascii_digit()
            && (start == 0
                || !matches!(bytes[start - 1], b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z'))
        {
            while bytes
                .get(cursor)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
            {
                cursor += 1;
            }
            // A numeric or encoded literal could be a PIN or raw key bytes.
            out.push_str(LITERAL);
        } else if byte.is_ascii_alphanumeric() || b" \t_()[]{}.,;:=+-*%<>!&|?".contains(&byte) {
            out.push(byte as char);
        } else {
            return None;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        path::PathBuf,
        process::{Command, Stdio},
    };

    struct Repo {
        root: PathBuf,
        git: Git,
    }

    impl Repo {
        fn new() -> Self {
            let root = checks::temp_dir("test", "review-alignment").unwrap();
            fs::create_dir_all(&root).unwrap();
            let repo = Self {
                git: Git::new(&root),
                root,
            };
            repo.git(&["init", "-q"]);
            repo.git(&["config", "core.autocrlf", "false"]);
            repo
        }

        fn command(&self) -> Command {
            let mut cmd = Command::new("git");
            cmd.current_dir(&self.root)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", self.root.join("no-config"))
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
                .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE");
            cmd
        }

        fn git(&self, args: &[&str]) -> String {
            let output = self.command().args(args).output().unwrap();
            assert!(
                output.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        }

        fn entry(&self, path: &str, mode: &str, bytes: &[u8]) {
            let mut child = self
                .command()
                .args(["hash-object", "-w", "--stdin"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(bytes).unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            let id = String::from_utf8(output.stdout).unwrap();
            self.git(&[
                "update-index",
                "--add",
                "--cacheinfo",
                mode,
                id.trim(),
                path,
            ]);
        }

        fn commit(&self, parent: Option<&str>) -> String {
            let tree = self.git(&["write-tree"]);
            let tree = tree.trim();
            let commit = if let Some(parent) = parent {
                self.git(&["commit-tree", tree, "-p", parent, "-m", "candidate"])
            } else {
                self.git(&["commit-tree", tree, "-m", "base"])
            };
            commit.trim().to_owned()
        }

        fn diff<'a>(
            &'a self,
            base: &'a str,
            head: &'a str,
            options: &[&str],
        ) -> (String, String, ReviewNumstat<'a>) {
            let env = [
                ("GIT_CONFIG_NOSYSTEM", "1".into()),
                (
                    "GIT_CONFIG_GLOBAL",
                    self.root.join("no-config").into_os_string(),
                ),
            ];
            read_review_diff(
                &self.git,
                base,
                head,
                options,
                &[],
                &env,
                "cannot read fixture numstat",
            )
            .unwrap()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            checks::remove(&self.root);
        }
    }

    fn aligned(
        diff: &str,
        raw: &str,
        stats: &ReviewNumstat<'_>,
    ) -> Option<HashSet<(String, usize)>> {
        let changes = raw_changes(raw)?;
        let files: Vec<_> = changes
            .iter()
            .map(|change| File {
                path: change.new,
                regular: !matches!(change.status, 'R' | 'C')
                    && (regular_mode(change.old_mode) || change.old_mode == "000000")
                    && (regular_mode(change.new_mode) || change.new_mode == "000000"),
            })
            .collect();
        Some(
            added_candidate_lines(diff, &files, raw, stats)?
                .into_iter()
                .map(|(path, line)| (path.to_owned(), line))
                .collect(),
        )
    }

    #[test]
    fn added_coordinates_exclude_base_and_context_lines() {
        let diff = "diff --git a/file.txt b/file.txt\nindex 1111111..2222222 100644\n--- a/file.txt\n+++ b/file.txt\n@@ -1,2 +1,3 @@\n unchanged\n-old\n+new\n+another\n";
        let raw = ":100644 100644 1111111 2222222 M\0file.txt\0";
        let files = [File {
            path: "file.txt",
            regular: true,
        }];
        let git = Git::new(Path::new("."));
        let stats = ReviewNumstat {
            rows: "2\t1\tfile.txt\0".into(),
            git: &git,
            base: "",
            head: "",
        };
        let added = added_candidate_lines(diff, &files, raw, &stats).unwrap();
        assert_eq!(added, HashSet::from([("file.txt", 2), ("file.txt", 3)]));
        assert!(added_candidate_lines(diff, &[], raw, &stats).is_none());
        assert!(added_candidate_lines(
            &diff.replace("@@ -1,2 +1,3 @@", "@@ malformed"),
            &files,
            raw,
            &stats
        )
        .is_none());
        let non_regular = [File {
            path: "file.txt",
            regular: false,
        }];
        assert!(added_candidate_lines(diff, &non_regular, raw, &stats)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn changed_sections_require_complete_hunks() {
        let repo = Repo::new();
        repo.entry("entry.txt", "100644", b"one\ntwo\nthree\n");
        let base = repo.commit(None);
        repo.entry("entry.txt", "100644", b"one\nchanged\nthree\nlast");
        let head = repo.commit(Some(&base));
        let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
        assert!(aligned(&diff, &raw, &stats).is_some(), "{diff}");
        let header_only = diff.split("--- ").next().unwrap();
        assert!(aligned(header_only, &raw, &stats).is_none());
        assert!(aligned(&diff.replace("+changed\n", ""), &raw, &stats).is_none());
        assert!(aligned(
            &diff.replace("+changed\n", "+changed\n+extra\n"),
            &raw,
            &stats
        )
        .is_none());
        assert!(aligned(
            &diff.replace("@@ -1,3 +1,4 @@", "@@ -1,3,2 +1,4 @@"),
            &raw,
            &stats
        )
        .is_none());
        assert!(aligned(
            &format!("{header_only}--- a/entry.txt\n+++ b/entry.txt\n@@ -0,0 +0,0 @@\n"),
            &raw,
            &stats
        )
        .is_none());
        assert!(aligned(
            &format!("{header_only}--- a/entry.txt\n+++ b/entry.txt\n@@ -1 +1 @@\n one\n"),
            &raw,
            &stats
        )
        .is_none());
        assert!(aligned(
            &diff.replace("+changed\n", "+changed\n\\ No newline at end of file\n"),
            &raw,
            &stats
        )
        .is_none());
        assert!(aligned(
            &diff.replace(
                "\\ No newline at end of file\n",
                "\\ No newline at end of file\n\\ No newline at end of file\n"
            ),
            &raw,
            &stats
        )
        .is_none());
    }

    #[test]
    fn empty_files_and_multiple_hunks_align() {
        let repo = Repo::new();
        repo.entry("empty-deleted.txt", "100644", b"");
        let before = (0..30).map(|n| format!("line {n}\n")).collect::<String>();
        repo.entry("entry.txt", "100644", before.as_bytes());
        let base = repo.commit(None);
        repo.git(&["update-index", "--force-remove", "empty-deleted.txt"]);
        repo.entry("empty-added.txt", "100644", b"");
        let after = before
            .replace("line 1\n", "first change\n")
            .replace("line 28\n", "second change\n");
        repo.entry("entry.txt", "100644", after.as_bytes());
        let head = repo.commit(Some(&base));
        let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
        assert_eq!(diff.matches("@@ -").count(), 2, "{diff}");
        let added = aligned(&diff, &raw, &stats).expect("empty files and both hunks align");
        assert_eq!(
            added,
            HashSet::from([("entry.txt".to_owned(), 2), ("entry.txt".to_owned(), 29)])
        );
        let second = diff.rfind("\n@@ -").unwrap() + 1;
        assert!(aligned(&diff[..second], &raw, &stats).is_none());
        assert!(aligned(&format!("{diff}@@ -30,0 +31 @@\n+extra\n"), &raw, &stats).is_none());
        assert!(aligned(&diff.replace("+second change\n", ""), &raw, &stats).is_none());
        assert!(aligned(
            &diff.replace("+first change\n", "+first change\n+extra\n"),
            &raw,
            &stats
        )
        .is_none());
    }

    #[test]
    fn moving_a_complete_hunk_preserves_totals_but_fails_per_file_counts() {
        let repo = Repo::new();
        let before = (0..30).map(|n| format!("line {n}\n")).collect::<String>();
        repo.entry("first.txt", "100644", before.as_bytes());
        repo.entry("later.txt", "100644", before.as_bytes());
        let base = repo.commit(None);
        let after = before
            .replace("line 1\n", "first change\n")
            .replace("line 28\n", "last change\n");
        repo.entry("first.txt", "100644", after.as_bytes());
        repo.entry(
            "later.txt",
            "100644",
            before.replace("line 1\n", "another change\n").as_bytes(),
        );
        let head = repo.commit(Some(&base));
        let (diff, raw, mut stats) = repo.diff(&base, &head, &["--no-renames"]);
        let (first, later) = diff.split_at(diff.find("diff --git a/later.txt").unwrap());
        let (retained, moved) = first.split_at(first.rfind("\n@@ -").unwrap() + 1);
        assert!(aligned(&diff, &raw, &stats).is_some());
        assert!(aligned(&format!("{retained}{later}{moved}"), &raw, &stats).is_none());

        let rows = stats.rows.clone();
        let first_row = rows.split_inclusive('\0').next().unwrap().to_owned();
        for invalid in [
            String::new(),
            first_row,
            rows.trim_end_matches('\0').to_owned(),
            rows.replace("first.txt", "other.txt"),
            rows.replace("1\t1\t", "-\t1\t"),
            rows.replace("2\t2\t", "1\t1\t"),
            rows.repeat(2),
        ] {
            stats.rows = invalid;
            assert!(aligned(&diff, &raw, &stats).is_none());
        }
    }

    #[test]
    fn binary_blocks_must_expand_to_their_declared_sizes() {
        let repo = Repo::new();
        repo.entry("data.bin", "100644", b"old\0bytes");
        let base = repo.commit(None);
        let bytes: Vec<_> = (0..=255).collect();
        repo.entry("data.bin", "100644", &bytes);
        let head = repo.commit(Some(&base));
        let (summary, raw, mut stats) = repo.diff(&base, &head, &["--no-renames"]);
        let patch = repo.git(&["diff", "--binary", "--no-renames", &base, &head, "--"]);
        assert!(aligned(&summary, &raw, &stats).unwrap().is_empty());
        assert!(aligned(&patch, &raw, &stats).unwrap().is_empty());
        let (first, reverse) = patch.split_once("\n\n").unwrap();
        assert!(first.contains("literal 256\n"));
        let (truncated, _) = first.rsplit_once('\n').unwrap();
        assert!(aligned(&format!("{truncated}\n\n{reverse}"), &raw, &stats).is_none());
        assert!(aligned(&format!("{first}\n\n"), &raw, &stats).is_none());
        assert!(aligned(&patch.replace("literal 256", "literal 255"), &raw, &stats).is_none());
        stats.rows = "1\t1\tdata.bin\0".into();
        assert!(aligned(&summary, &raw, &stats).is_none());
        assert!(aligned(&patch, &raw, &stats).is_none());
    }

    #[test]
    fn binary_delta_size_is_the_expanded_delta_program_length() {
        let repo = Repo::new();
        let mut bytes: Vec<u8> = (0..4096_u32).flat_map(u32::to_le_bytes).collect();
        repo.entry("data.bin", "100644", &bytes);
        let base = repo.commit(None);
        bytes[2048] ^= 1;
        repo.entry("data.bin", "100644", &bytes);
        let head = repo.commit(Some(&base));
        let (_, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
        let patch = repo.git(&["diff", "--binary", "--no-renames", &base, &head, "--"]);
        let delta = patch
            .lines()
            .find(|line| line.starts_with("delta "))
            .unwrap();
        assert!(aligned(&patch, &raw, &stats).unwrap().is_empty());
        assert!(aligned(&patch.replacen(delta, "delta 1", 1), &raw, &stats).is_none());
    }

    #[test]
    fn suppressed_blank_context_preserves_alignment_and_locations() {
        let repo = Repo::new();
        repo.git(&["config", "diff.suppressBlankEmpty", "true"]);
        repo.entry("entry.txt", "100644", b"first\n\nold\n");
        let base = repo.commit(None);
        let changed = ["// ", "token", " reference"].concat();
        repo.entry(
            "entry.txt",
            "100644",
            format!("first\n\n{changed}\n").as_bytes(),
        );
        let head = repo.commit(Some(&base));
        let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
        assert!(diff.contains(" first\n\n-old\n"), "{diff:?}");
        assert_eq!(
            aligned(&diff, &raw, &stats).unwrap(),
            HashSet::from([("entry.txt".to_owned(), 3)])
        );
        assert!(aligned(
            &diff.replace(" first\n\n-old", " first\n-old"),
            &raw,
            &stats
        )
        .is_none());
        let files = [File {
            path: "entry.txt",
            regular: true,
        }];
        let (_, omissions) =
            screen_with_locations(&diff, &files, &Scrubber::with_private_words(""), &[]);
        assert!(omissions
            .iter()
            .any(|omission| matches!(omission.file_line, Some(FileLine::Candidate(3)))));
    }

    #[test]
    fn no_newline_markers_cover_both_sides() {
        let repo = Repo::new();
        repo.entry("entry.txt", "100644", b"before");
        let base = repo.commit(None);
        repo.entry("entry.txt", "100644", b"after");
        let head = repo.commit(Some(&base));
        let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
        assert_eq!(diff.matches("\\ No newline at end of file").count(), 2);
        assert_eq!(
            aligned(&diff, &raw, &stats).unwrap(),
            HashSet::from([("entry.txt".to_owned(), 1)])
        );
        assert!(aligned(&diff.replace("+after\n", "+after\n+extra\n"), &raw, &stats).is_none());
    }

    #[test]
    fn review_prose_uses_answer_screening_and_hides_approved_lines() {
        let word = ["hushed", "asteroid"].join("-");
        let scrubber = Scrubber::with_private_words(&word);
        let path = ["private", "location"].join("-");
        let places = [(path.clone(), "<private-path>")];
        let allowed = ["    ordinary ", "quoted line"].concat();
        let cr_allowed = ["    another ", "quoted line\r"].concat();
        let other = ["tokens", " = ", "\"", "fixture", "-planet-7351", "\""].concat();
        let reconstructed = ["`// ", "token", " reference`"].concat();
        let fenced_comment = ["# ", "token", " reference"].concat();
        let secret = ["Bearer", " ", "fixture", "-orbit-4826"].concat();
        let problem =
            "The `token` expiry check in `auth.rs` runs after the credentials are accepted.";
        let consequence = "The token's check uses == instead of <=.";
        let fix = "Check token expiry before accepting credentials.";
        let heading = "# Token expiry and credentials";
        let prose = [
            "Fix: if the token is expired, refuse the request.",
            "Note: return the token only after the check.",
            "Not checked: let the credentials cache expire first.",
            "if the token is expired, refuse the request.",
            "return the token only after the check.",
        ];
        let excerpt_value = ["fixture", "-mercury-1294"].concat();
        let excerpt = ["Quoted: let ", "token", " = \"", &excerpt_value, "\";"].concat();
        let plural_excerpt = ["Quoted: let ", "tokens", " = \"", &excerpt_value, "\";"].concat();
        let assignment = ["Excerpt: ", "tokens", " = \"", &excerpt_value, "\""].concat();
        let screened_excerpt = ["Quoted: let ", "tokens", " = \"", LITERAL, "\";"].concat();
        let mut value = json!({"finding": {"problem": problem, "consequence": consequence, "fix": fix},
            "heading": heading, "inline": format!("Reconstructed: {reconstructed} in the finding."),
            "fenced": format!("```shell\n{fenced_comment}\n```"),
            "prose": prose, "excerpts": [excerpt, plural_excerpt, assignment],
            "quotes": [allowed, format!("  {}", allowed.trim()), format!("{}\r", allowed), cr_allowed.trim_end_matches('\r'), other, reconstructed, word, path, secret]});
        scrub_review(
            &mut value,
            &scrubber,
            &places,
            &[allowed.clone(), cr_allowed.clone()],
        );
        assert_eq!(value["finding"]["problem"], problem);
        assert_eq!(value["finding"]["consequence"], consequence);
        assert_eq!(value["finding"]["fix"], fix);
        assert_eq!(value["heading"], heading);
        for (actual, expected) in value["prose"].as_array().unwrap().iter().zip(prose) {
            assert_eq!(actual.as_str().unwrap(), expected);
        }
        assert!(!value["excerpts"].to_string().contains(&excerpt_value));
        assert_eq!(value["excerpts"][1], screened_excerpt);
        assert!(!value["inline"]
            .as_str()
            .unwrap()
            .contains(reconstructed.as_str()));
        assert!(!value["fenced"]
            .as_str()
            .unwrap()
            .contains(fenced_comment.as_str()));
        for quote in value["quotes"].as_array().unwrap().iter().take(4) {
            assert!(quote.as_str().unwrap().contains("[withheld line]"));
            assert!(!quote.as_str().unwrap().contains(allowed.trim()));
        }
        let result = value.to_string();
        for withheld in [&other, &reconstructed, &word, &path, &secret] {
            assert!(!result.contains(withheld.as_str()));
        }
    }

    #[test]
    fn git_type_changes_and_other_patch_forms_align() {
        for (before_mode, before, after_mode, after, eligible) in [
            (
                "120000",
                &b"old-target"[..],
                "100644",
                &b"regular line\n"[..],
                true,
            ),
            ("120000", &b"same"[..], "100644", &b"same"[..], true),
            (
                "100644",
                &b"regular line\n"[..],
                "120000",
                &b"new-target"[..],
                false,
            ),
            (
                "120000",
                &b"old-target"[..],
                "100644",
                &b"binary\0data"[..],
                false,
            ),
        ] {
            let repo = Repo::new();
            repo.entry("entry.txt", before_mode, before);
            let base = repo.commit(None);
            repo.entry("entry.txt", after_mode, after);
            let head = repo.commit(Some(&base));
            let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
            assert!(raw.contains(" T\0"), "{raw:?}");
            let added = aligned(&diff, &raw, &stats).expect("type-change sections align");
            assert_eq!(
                added.contains(&("entry.txt".to_owned(), 1)),
                eligible,
                "{diff}"
            );
            assert_eq!(added.len(), usize::from(eligible));
            assert!(aligned(
                &diff.replace("diff --git a/entry.txt", "diff --git a/other.txt"),
                &raw,
                &stats
            )
            .is_none());
        }

        let repo = Repo::new();
        repo.entry("old.txt", "100644", b"one\ntwo\nthree\nfour\n");
        repo.entry("mode.txt", "100644", b"same\n");
        repo.entry("mode.bin", "100644", b"same\0bytes");
        repo.entry("deleted.txt", "100644", b"gone\n");
        let base = repo.commit(None);
        repo.git(&["update-index", "--force-remove", "old.txt", "deleted.txt"]);
        repo.entry("renamed.txt", "100644", b"one\ntwo\nthree\nchanged\n");
        repo.entry("mode.txt", "100755", b"same\n");
        repo.entry("mode.bin", "100755", b"same\0bytes");
        repo.entry("binary.bin", "100644", b"binary\0data");
        repo.entry("empty.txt", "100644", b"");
        let head = repo.commit(Some(&base));
        let (diff, raw, stats) = repo.diff(&base, &head, &["-M"]);
        assert!(raw.contains(" R"), "rename must be detected: {raw:?}");
        assert!(aligned(&diff, &raw, &stats)
            .expect("other Git patch forms align")
            .is_empty());
        assert!(aligned(&diff, "", &stats).is_none());
        assert!(aligned(&diff.replace("100755", "100644"), &raw, &stats).is_none());
    }

    #[test]
    fn type_change_with_common_lines_checks_both_full_sections() {
        let repo = Repo::new();
        repo.entry("entry.txt", "120000", b"common\nold\n");
        let base = repo.commit(None);
        repo.entry("entry.txt", "100644", b"common\nnew\n");
        let head = repo.commit(Some(&base));
        let (diff, raw, mut stats) = repo.diff(&base, &head, &["--no-renames"]);
        assert_eq!(stats.rows, "1\t1\tentry.txt\0");
        assert_eq!(aligned(&diff, &raw, &stats).unwrap().len(), 2);
        let shortened = diff
            .replace("-common\n", "")
            .replace("@@ -1,2 +0,0 @@", "@@ -1 +0,0 @@");
        assert!(aligned(&shortened, &raw, &stats).is_none());
        stats.rows = "2\t2\tentry.txt\0".into();
        assert!(aligned(&diff, &raw, &stats).is_none());
    }

    #[test]
    fn copy_with_content_change_aligns() {
        let repo = Repo::new();
        repo.entry("source.txt", "100644", b"one\ntwo\nthree\nfour\n");
        let base = repo.commit(None);
        repo.entry("copy.txt", "100644", b"one\ntwo\nthree\nchanged\n");
        let head = repo.commit(Some(&base));
        let (diff, raw, stats) = repo.diff(&base, &head, &["-C", "--find-copies-harder"]);
        assert!(raw.contains(" C"), "copy must be detected: {raw:?}");
        assert!(aligned(&diff, &raw, &stats).unwrap().is_empty());
    }

    #[test]
    fn submodules_are_ineligible_and_quoted_paths_align() {
        let repo = Repo::new();
        repo.entry("café file.txt", "100644", b"before\n");
        let base = repo.commit(None);
        repo.entry("café file.txt", "100644", b"after\n");
        repo.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000",
            &base,
            "module",
        ]);
        let head = repo.commit(Some(&base));
        for quote in ["true", "false"] {
            repo.git(&["config", "core.quotePath", quote]);
            let (_, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
            // The production Git wrapper pins core.quotePath. Exercise both Git spellings here.
            let diff = repo.git(&["diff", "--no-renames", &base, &head, "--"]);
            let added = aligned(&diff, &raw, &stats).unwrap();
            assert_eq!(added, HashSet::from([("café file.txt".to_owned(), 1)]));
            assert!(aligned(&diff.replace("+++ b/module", "+++ b/other"), &raw, &stats).is_none());
        }
        repo.git(&["config", "diff.submodule", "log"]);
        let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
        assert!(aligned(&diff, &raw, &stats).is_some());
    }

    #[test]
    fn split_sections_keep_locations_for_the_candidate_file() {
        let repo = Repo::new();
        repo.entry("entry.txt", "120000", b"target");
        repo.entry("later.txt", "100644", b"before\n");
        let base = repo.commit(None);
        let word = ["hushed", "asteroid"].join("-");
        repo.entry("entry.txt", "100644", format!("{word}\n").as_bytes());
        repo.entry("later.txt", "100644", format!("{word}\n").as_bytes());
        let head = repo.commit(Some(&base));
        let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
        let changes = raw_changes(&raw).unwrap();
        let files: Vec<_> = changes
            .iter()
            .map(|change| File {
                path: change.new,
                regular: regular_mode(change.old_mode) && regular_mode(change.new_mode),
            })
            .collect();
        let added = added_candidate_lines(&diff, &files, &raw, &stats).unwrap();
        let scrubber = Scrubber::with_private_words(&word);
        let (_, omissions) = screen_with_locations(&diff, &files, &scrubber, &[]);
        for path in ["entry.txt", "later.txt"] {
            assert!(added.contains(&(path, 1)));
            assert!(omissions.iter().any(|omission| omission.file == Some(path)
                && matches!(omission.file_line, Some(FileLine::Candidate(1)))));
        }
    }

    #[test]
    fn explicit_diff_prefixes_override_repository_configuration() {
        let repo = Repo::new();
        repo.entry("entry.txt", "120000", b"target");
        repo.entry("later.txt", "100644", b"before\n");
        let base = repo.commit(None);
        repo.entry("entry.txt", "100644", b"regular line\n");
        repo.entry("later.txt", "100644", b"after\n");
        let head = repo.commit(Some(&base));
        for no_prefix in [true, false] {
            repo.git(&[
                "config",
                "diff.noprefix",
                if no_prefix { "true" } else { "false" },
            ]);
            if !no_prefix {
                repo.git(&["config", "diff.srcPrefix", "before/"]);
                repo.git(&["config", "diff.dstPrefix", "after/"]);
            }
            let (diff, raw, stats) = repo.diff(&base, &head, &["--no-renames"]);
            assert_eq!(
                aligned(&diff, &raw, &stats).unwrap(),
                HashSet::from([("entry.txt".to_owned(), 1), ("later.txt".to_owned(), 1)])
            );
            assert!(aligned(
                &diff.replace("+++ b/later.txt", "+++ b/extra/later.txt"),
                &raw,
                &stats
            )
            .is_none());
        }
    }

    #[test]
    fn only_preserves_values_in_recognized_name_positions() {
        let source = r#"let secret = std::env::var("SVC_INTERNAL_SECRET")?;"#;
        assert_eq!(source_line(source).as_deref(), Some(source));
        assert_eq!(
            source_line(r#"req.header("X-Service-Secret", "OTHER_STRING");"#).as_deref(),
            Some(r#"req.header("X-Service-Secret", "[literal withheld]");"#)
        );
        assert_eq!(
            source_line(r#"const secret = String(env.SVC_INTERNAL_SECRET || "inline value");"#)
                .as_deref(),
            Some(r#"const secret = String(env.SVC_INTERNAL_SECRET || "[literal withheld]");"#)
        );
        assert_eq!(
            source_line("const secret = 1234;").as_deref(),
            Some("const secret = [literal withheld];")
        );
        assert_eq!(source_line("// password = inline value"), None);
        assert_eq!(source_line("secret=inline-value"), None);
        assert_eq!(
            source_line("const secret = \u{60}inline value\u{60};"),
            None
        );
        assert_eq!(source_line("let secret = \"incomplete"), None);
    }

    #[test]
    fn a_request_template_never_preserves_a_header_value() {
        let source = r#"format!("POST {} HTTP/1.1\r\nX-Service-Secret: {}\r\nConnection: close\r\n\r\n{}", path, self.secret, body)"#;
        assert_eq!(source_line(source).as_deref(), Some(source));
        let source = r#"format!("POST /connect HTTP/1.1\r\nX-Service-Secret: literal-value\r\n\r\n", self.secret)"#;
        assert_eq!(
            source_line(source).as_deref(),
            Some(
                r#"format!("POST [literal withheld] HTTP/1.1\r\nX-Service-Secret: [literal withheld]\r\n\r\n", self.secret)"#
            )
        );
    }
}
