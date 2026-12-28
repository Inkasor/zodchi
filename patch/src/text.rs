use crate::{Error, Kind, RelPath, Result, MAX_FILE};
use std::ops::Range;

const BOM: &str = "\u{feff}";

/// How many places of a repeated fragment are named.
const SHOWN: usize = 8;

pub(crate) fn check_size(path: &RelPath, size: usize) -> Result<()> {
    if size > MAX_FILE {
        return Err(Error::at(
            Kind::TooLarge,
            path,
            "the file exceeds the 4 MiB limit",
            "reduce the file size before applying the change",
        ));
    }
    Ok(())
}

pub(crate) fn utf8<'a>(path: &RelPath, bytes: &'a [u8]) -> Result<&'a str> {
    check_size(path, bytes.len())?;
    let text = std::str::from_utf8(bytes).map_err(|_| {
        Error::at(
            Kind::Text,
            path,
            "the file is not valid UTF-8",
            "provide UTF-8 text",
        )
    })?;
    if text.contains('\0') {
        return Err(nul(path));
    }
    Ok(text)
}

fn nul(path: &RelPath) -> Error {
    Error::at(
        Kind::Text,
        path,
        "the text contains a NUL character",
        "remove NUL characters and provide plain text",
    )
}

fn normalize(path: &RelPath, text: &str) -> Result<String> {
    if text.contains('\0') {
        return Err(nul(path));
    }
    let lf = text.replace("\r\n", "\n");
    if lf.contains('\r') {
        return Err(Error::at(
            Kind::Text,
            path,
            "the text contains a bare carriage return",
            "use LF or CRLF line endings",
        ));
    }
    Ok(lf)
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Style {
    bom: bool,
    crlf: bool,
}

impl Style {
    pub(crate) fn read(path: &RelPath, bytes: &[u8]) -> Result<(Self, String)> {
        let raw = utf8(path, bytes)?;
        let bom = raw.starts_with(BOM);
        let raw = raw.strip_prefix(BOM).unwrap_or(raw);
        let crlf = raw.contains("\r\n");
        let lf = normalize(path, raw)?;
        if crlf && raw.matches("\r\n").count() != lf.matches('\n').count() {
            return Ok((Self { bom, crlf: false }, raw.to_owned()));
        }
        Ok((Self { bom, crlf }, lf))
    }

    pub(crate) fn render(self, path: &RelPath, lf: &str) -> Result<Vec<u8>> {
        let extra = if self.crlf {
            lf.matches('\n').count()
        } else {
            0
        };
        let prefix = if self.bom { BOM } else { "" };
        let size = prefix.len().saturating_add(lf.len()).saturating_add(extra);
        check_size(path, size)?;
        let mut out = String::with_capacity(size);
        out.push_str(prefix);
        if self.crlf {
            for c in lf.chars() {
                if c == '\n' {
                    out.push('\r');
                }
                out.push(c);
            }
        } else {
            out.push_str(lf);
        }
        Ok(out.into_bytes())
    }
}

pub(crate) fn formatted(path: &RelPath, bytes: &[u8]) -> Result<String> {
    let raw = utf8(path, bytes)?;
    let body = raw.strip_prefix(BOM).unwrap_or(raw);
    if body.is_empty() {
        return Err(Error::at(
            Kind::Empty,
            path,
            "the formatter returned empty text",
            "provide nonempty formatter output",
        ));
    }
    normalize(path, body)
}

pub(crate) fn created(path: &RelPath, text: &str) -> Result<String> {
    if text.is_empty() {
        return Err(Error::at(
            Kind::Empty,
            path,
            "the new file has no content",
            "provide nonempty file content",
        ));
    }
    normalize(path, text)
}

pub(crate) fn replace(path: &RelPath, text: &mut String, old: &str, new: &str) -> Result<bool> {
    let old = normalize(path, old)?;
    let new = normalize(path, new)?;
    if old.is_empty() || old == new {
        return Err(Error::at(
            Kind::Empty,
            path,
            "the replacement is empty or unchanged",
            "provide a nonempty old fragment and a different replacement",
        ));
    }
    let (range, repaired) = match locate(text, &old) {
        Ok(range) => (range, false),
        Err(Kind::NotFound) => (
            recover(text, &old).map_err(|k| search_error(path, k, None))?,
            true,
        ),
        Err(kind) => return Err(search_error(path, kind, Some((text, &old)))),
    };
    text.replace_range(range, &new);
    Ok(repaired)
}

/// The first lines where the fragment begins, overlapping matches included.
fn lines(text: &str, old: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut from = 0_usize;
    while let Some(at) = text.get(from..).and_then(|rest| rest.find(old)) {
        let start = from.saturating_add(at);
        let before = text.get(..start).unwrap_or_default();
        let line = before.matches('\n').count().saturating_add(1);
        if found.len() == SHOWN {
            found.push("…".to_owned());
            break;
        }
        found.push(line.to_string());
        let step = text.get(start..).and_then(|rest| rest.chars().next());
        from = start.saturating_add(step.map_or(1, char::len_utf8));
    }
    found
}

fn search_error(path: &RelPath, kind: Kind, exact: Option<(&str, &str)>) -> Error {
    if kind == Kind::Ambiguous {
        let places = exact.map(|(text, old)| lines(text, old).join(", "));
        let places = places.map_or_else(String::new, |list| format!(", on lines {list}"));
        let reason = format!("the old fragment matches more than once{places}");
        Error::at(
            kind,
            path,
            &reason,
            "include more surrounding text to identify one occurrence",
        )
    } else {
        Error::at(
            kind,
            path,
            "the old fragment was not found",
            "copy the fragment from the current working text",
        )
    }
}

type Search = std::result::Result<Range<usize>, Kind>;

fn locate(hay: &str, needle: &str) -> Search {
    let start = hay.find(needle).ok_or(Kind::NotFound)?;
    // Searching from the second character also finds overlapping matches.
    let mut rest = hay.get(start..).unwrap_or_default().chars();
    rest.next();
    if rest.as_str().contains(needle) {
        return Err(Kind::Ambiguous);
    }
    Ok(start..start.saturating_add(needle.len()))
}

// Each normalized byte maps back to a complete source character or gap.
fn squeeze(text: &str, mut record: impl FnMut(Range<usize>)) -> String {
    let mut out = String::new();
    let mut gap = None;
    let mut started = false;
    for (i, c) in text.char_indices() {
        let end = i.saturating_add(c.len_utf8());
        if c == '\n' {
            out.push(c);
            record(i..end);
            gap = None;
            started = false;
        } else if c.is_whitespace() {
            if started && gap.is_none() {
                gap = Some(i);
            }
        } else {
            if let Some(start) = gap.take() {
                out.push(' ');
                record(start..i);
            }
            started = true;
            out.push(c);
            for _ in 0..c.len_utf8() {
                record(i..end);
            }
        }
    }
    out
}

fn recover(text: &str, old: &str) -> Search {
    let needle = squeeze(old, |_| {});
    if needle.is_empty() {
        return Err(Kind::NotFound);
    }
    let mut offsets = Vec::new();
    let hay = squeeze(text, |range| offsets.push(range));
    let hit = locate(&hay, &needle)?;
    let found = offsets.get(hit.clone()).unwrap_or_default();
    let (Some(first), Some(last)) = (found.first(), found.last()) else {
        return Err(Kind::NotFound);
    };
    let (mut start, mut end) = (first.start, last.end);
    let blank = |c: char| c != '\n' && c.is_whitespace();
    let before = hay.get(..hit.start).unwrap_or_default();
    let after = hay.get(hit.end..).unwrap_or_default();
    // A fragment quoted without its indentation leaves the indentation in place.
    let indented = old.starts_with(blank);
    if indented && (before.is_empty() || before.ends_with('\n')) {
        let head = text.get(..start).unwrap_or_default();
        start = head.trim_end_matches(blank).len();
    }
    if !needle.ends_with('\n') && (after.is_empty() || after.starts_with('\n')) {
        let tail = text.get(end..).unwrap_or_default();
        let kept = tail.trim_start_matches(blank);
        end = text.len().saturating_sub(kept.len());
    }
    Ok(start..end)
}
