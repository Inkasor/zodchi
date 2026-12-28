//! The text patch of a lead: every section is placed in the original texts, or all is refused.

use crate::ask::Refusal;
use crate::edits::{splice, Change, Changed};

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const UPDATE: &str = "*** Update File: ";
const BOM: char = '\u{feff}';
const RESEND: &str = "correct this and send the whole patch again";
const CONTEXT: &str =
    "add context lines copied exactly from the file and send the whole patch again";
/// The unchanged lines around a change that a draft starts with.
const AROUND: usize = 3;
/// The most lines of a draft.
const DRAFT_LINES: usize = 400;
const LONG: &str = "the draft is longer than 400 lines";
const SECRET: &str = "the draft holds a secret";
const UNPROVEN: &str = "the draft does not give back the edit";

/// One section: the text after `@@` and its lines, each with its mark.
struct Section<'a> {
    anchor: Option<&'a str>,
    lines: Vec<(char, &'a str)>,
}

struct Update<'a> {
    path: &'a str,
    sections: Vec<Section<'a>>,
}

/// Applies the patch to the editable files, given as paths with their original texts.
pub fn apply(input: &str, files: &[(&str, String)]) -> Result<Vec<Changed>, Refusal> {
    let mut changed = Vec::new();
    for update in parse(input)? {
        let refused = |reason: &str| Refusal::new(update.path, reason, RESEND);
        let Some((path, text)) = files.iter().find(|file| file.0 == update.path) else {
            return Err(refused("the profile does not allow to edit this file"));
        };
        if update.sections.is_empty() {
            return Err(refused("the file has no section with changes"));
        }
        let file = place(path, text, &update.sections)?;
        if file.new != file.old {
            changed.push(file);
        }
    }
    if changed.is_empty() {
        let reason = "the patch changes nothing";
        return Err(Refusal::new("patch", reason, RESEND));
    }
    Ok(changed)
}

/// The old lines that one section of a draft shows, zero-based, and the changes in them.
struct Window<'a> {
    from: usize,
    to: usize,
    changes: Vec<&'a Change>,
}

/// The edit as a patch that `apply` places in the old texts and that gives exactly the new ones.
pub fn draft(files: &[Changed]) -> Result<String, &'static str> {
    let mut text = format!("{BEGIN}\n");
    for file in files {
        let plain = file.old.strip_prefix(BOM).unwrap_or(&file.old);
        let lines: Vec<&str> = plain.lines().collect();
        text.extend([UPDATE, file.path.as_str(), "\n"]);
        for window in windows(&lines, &file.changes)? {
            section(&mut text, &lines, &window);
        }
    }
    text.extend([END, "\n"]);
    if text.lines().count() > DRAFT_LINES {
        return Err(LONG);
    }
    if zodchi_request_env::secret(&text).is_some() {
        return Err(SECRET);
    }
    let old: Vec<(&str, String)> = files
        .iter()
        .map(|file| (file.path.as_str(), file.old.clone()))
        .collect();
    let placed = apply(&text, &old).map_err(|_| UNPROVEN)?;
    let same = |(made, file): (&Changed, &Changed)| made.path == file.path && made.new == file.new;
    if placed.len() != files.len() || !placed.iter().zip(files).all(same) {
        return Err(UNPROVEN);
    }
    Ok(text)
}

/// The sections of one file: each is widened until it has one place below the one before it,
/// and those that touch or overlap become one.
fn windows<'a>(lines: &[&str], changes: &'a [Change]) -> Result<Vec<Window<'a>>, &'static str> {
    let mut windows: Vec<Window<'a>> = Vec::new();
    for change in changes {
        let first = change.old_start.saturating_sub(1);
        let after = first.saturating_add(change.removed.len());
        let mut window = Window {
            from: first.saturating_sub(AROUND),
            to: after.saturating_add(AROUND).min(lines.len()),
            changes: vec![change],
        };
        loop {
            while windows.last().is_some_and(|last| window.from <= last.to) {
                let Some(last) = windows.pop() else { break };
                window.from = window.from.min(last.from);
                window.to = window.to.max(last.to);
                window.changes.splice(0..0, last.changes);
            }
            // Also bounds the search among many equal lines.
            if window.to.saturating_sub(window.from) > DRAFT_LINES {
                return Err(LONG);
            }
            let floor = windows.last().map_or(0, |last| last.to);
            if alone(lines, floor, &window) {
                break;
            }
            window.from = window.from.saturating_sub(1);
            window.to = window.to.saturating_add(1).min(lines.len());
        }
        windows.push(window);
    }
    Ok(windows)
}

/// Whether the old lines of a window stand only once from `floor` on, as `locate` asks.
fn alone(lines: &[&str], floor: usize, window: &Window<'_>) -> bool {
    let shown = lines.get(window.from..window.to).unwrap_or_default();
    if shown.is_empty() {
        return true;
    }
    let rest = lines.get(floor..).unwrap_or_default();
    let mut found = rest.windows(shown.len()).filter(|other| *other == shown);
    found.nth(1).is_none()
}

fn section(text: &mut String, lines: &[&str], window: &Window<'_>) {
    text.push_str("@@\n");
    let mut at = window.from;
    for change in &window.changes {
        let first = change.old_start.saturating_sub(1);
        let after = first.saturating_add(change.removed.len());
        marked(text, ' ', lines.get(at..first).unwrap_or_default());
        marked(text, '-', lines.get(first..after).unwrap_or_default());
        marked(text, '+', &change.added);
        at = after;
    }
    marked(text, ' ', lines.get(at..window.to).unwrap_or_default());
}

fn marked<T: AsRef<str>>(text: &mut String, mark: char, lines: &[T]) {
    for line in lines {
        text.push(mark);
        text.extend([line.as_ref(), "\n"]);
    }
}

fn parse(input: &str) -> Result<Vec<Update<'_>>, Refusal> {
    let all: Vec<&str> = input.lines().collect();
    let filled = |line: &&str| !line.trim().is_empty();
    let start = all.iter().position(filled).unwrap_or(all.len());
    let end = all
        .iter()
        .rposition(filled)
        .map_or(start, |at| at.saturating_add(1));
    let marker = |at: usize, text: &str| all.get(at).is_some_and(|line| line.trim_end() == text);
    let from = start.saturating_add(usize::from(marker(start, BEGIN)));
    let to = end.saturating_sub(usize::from(marker(end.saturating_sub(1), END)));
    let mut updates: Vec<Update<'_>> = Vec::new();
    for (at, &line) in all.get(from..to).unwrap_or_default().iter().enumerate() {
        let number = from.saturating_add(at).saturating_add(1);
        let wrong = |reason: &str| Refusal::new(&format!("patch line {number}"), reason, RESEND);
        if let Some(path) = line.strip_prefix(UPDATE) {
            let path = path.trim();
            if updates.iter().any(|update| update.path == path) {
                return Err(wrong("the same file stands twice: join its sections"));
            }
            let sections = Vec::new();
            updates.push(Update { path, sections });
            continue;
        }
        if line.starts_with("*** ") {
            let reason = format!("only *** Update File is supported, not: {line}");
            return Err(wrong(&reason));
        }
        let Some(update) = updates.last_mut() else {
            if line.trim().is_empty() {
                continue;
            }
            return Err(wrong("expected *** Update File: PATH"));
        };
        if let Some(anchor) = line.strip_prefix("@@") {
            let anchor = Some(anchor.trim()).filter(|text| !text.is_empty());
            let lines = Vec::new();
            update.sections.push(Section { anchor, lines });
            continue;
        }
        let mark = line.chars().next().unwrap_or(' ');
        if !matches!(mark, ' ' | '-' | '+') || line.contains(['\r', '\0']) {
            let reason = "a line must start with a space, -, + or @@ and hold no CR or NUL";
            return Err(wrong(reason));
        }
        if update.sections.is_empty() {
            let (anchor, lines) = (None, Vec::new());
            update.sections.push(Section { anchor, lines });
        }
        if let Some(section) = update.sections.last_mut() {
            let text = line.get(1..).unwrap_or_default();
            section.lines.push((mark, text));
        }
    }
    if updates.is_empty() {
        let reason = "the patch has no *** Update File";
        return Err(Refusal::new("patch", reason, RESEND));
    }
    Ok(updates)
}

/// Places the sections downwards and turns each run of `-` and `+` lines into one edit.
fn place(path: &str, text: &str, sections: &[Section<'_>]) -> Result<Changed, Refusal> {
    let plain = text.strip_prefix(BOM).unwrap_or(text);
    let lines: Vec<&str> = plain.lines().collect();
    let (mut edits, mut floor) = (Vec::new(), 0);
    for (index, section) in sections.iter().enumerate() {
        let (first, length) = locate(&lines, floor, section).map_err(|reason| {
            let head = section.lines.first();
            let head = head.map_or_else(|| "@@".to_owned(), |(mark, line)| format!("{mark}{line}"));
            let number = index.saturating_add(1);
            let place = format!("{path} section {number} ({head})");
            Refusal::new(&place, reason, CONTEXT)
        })?;
        floor = first.saturating_add(length);
        let (mut at, mut open) = (first.saturating_add(1), false);
        for &(mark, line) in &section.lines {
            if mark == ' ' {
                (at, open) = (at.saturating_add(1), false);
                continue;
            }
            if !open {
                edits.push((at, at.saturating_sub(1), Vec::new()));
                open = true;
            }
            if let Some(edit) = edits.last_mut() {
                if mark == '-' {
                    (edit.1, at) = (at, at.saturating_add(1));
                } else {
                    edit.2.push(line.to_owned());
                }
            }
        }
    }
    let mut file = splice(path, plain, &edits);
    if plain.len() != text.len() {
        file.old.insert(0, BOM);
        file.new.insert(0, BOM);
    }
    Ok(file)
}

/// The zero-based first line and the length of the old lines of a section, from `floor` on.
fn locate(
    lines: &[&str],
    floor: usize,
    section: &Section<'_>,
) -> Result<(usize, usize), &'static str> {
    if section.lines.iter().all(|line| line.0 == ' ') {
        return Err("the section has no + or - lines");
    }
    let kept = section.lines.iter().filter(|line| line.0 != '+');
    let old: Vec<&str> = kept.map(|line| line.1).collect();
    if old.is_empty() {
        return Err("the section has no context and no old lines");
    }
    let from = match section.anchor {
        None => floor,
        Some(anchor) => {
            let mut below = lines.iter().enumerate().skip(floor);
            let found = below.find(|(_, line)| line.trim() == anchor);
            found
                .ok_or("the line after @@ is not in the rest of the file")?
                .0
        }
    };
    let rest = lines.get(from..).unwrap_or_default();
    let mut found = rest
        .windows(old.len())
        .enumerate()
        .filter(|(_, window)| *window == old.as_slice());
    let Some((first, _)) = found.next() else {
        return Err("the place is not found");
    };
    if section.anchor.is_none() && found.next().is_some() {
        return Err("the place is found more than once");
    }
    Ok((from.saturating_add(first), old.len()))
}
