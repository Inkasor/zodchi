//! The answer of a model: strict line edits, applied only to the files it was shown.

use crate::ask::{Prepared, Refusal, Shown};
use std::collections::BTreeMap;
use zodchi_json::{Fault, Node, Result as Read};

/// Why an answer was not applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejected {
    /// No edits: the model cannot do the task and is not asked again.
    Blocked(Refusal),
    /// No edits but names of files: the needed code was not shown.
    Files(Vec<String>),
    /// The author can correct the answer.
    Wrong(Refusal),
}

/// Lines replaced at one place; the starts are one-based, also before an empty side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub old_start: usize,
    pub new_start: usize,
    pub removed: Vec<String>,
    pub added: Vec<String>,
}

/// A file that the answer really changes, with its changes in ascending order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub path: String,
    pub old: String,
    pub new: String,
    pub changes: Vec<Change>,
}

impl Changed {
    pub fn added(&self) -> usize {
        self.changes.iter().map(|change| change.added.len()).sum()
    }

    pub fn removed(&self) -> usize {
        self.changes.iter().map(|change| change.removed.len()).sum()
    }
}

/// First line, last line and replacement of each edit, by the index of the shown file.
type Edits = BTreeMap<usize, Vec<(usize, usize, Vec<String>)>>;

/// Reads the answer and applies it to the original texts of the request.
pub fn apply(prepared: &Prepared, answer: &str) -> Result<Vec<Changed>, Rejected> {
    let (edits, wanted) = read(&prepared.files, answer).map_err(|fault| {
        let place = format!("answer {}", fault.place);
        Rejected::Wrong(Refusal::new(place.trim_end(), &fault.reason, &fault.next))
    })?;
    if !wanted.is_empty() {
        return Err(Rejected::Files(wanted));
    }
    if edits.is_empty() {
        let next = "make the task clearer or name the files to change with --files";
        let blocked = Refusal::new("answer", "the model is blocked: no edits", next);
        return Err(Rejected::Blocked(blocked));
    }
    let changed: Vec<Changed> = edits
        .iter()
        .filter_map(|(at, own)| {
            let file = prepared.files.get(*at)?;
            Some(splice(&file.path, &file.text, own))
        })
        .filter(|file| file.new != file.old)
        .collect();
    if changed.is_empty() {
        let next = "return lines that differ from the shown ones";
        let same = Refusal::new("answer", "the edits change nothing", next);
        return Err(Rejected::Wrong(same));
    }
    Ok(changed)
}

/// Why an edit of a module shown in part touches what was not shown, if it does. The `ranges`
/// ascend; an edit that ends before it starts inserts and needs one shown neighbour.
fn unshown(ranges: &[(usize, usize)], first: usize, last: usize) -> Option<String> {
    if last < first {
        let shown = |line: usize| ranges.iter().any(|&(from, to)| (from..=to).contains(&line));
        let reason = format!("the place before line {first} is not next to a line shown whole");
        return (!shown(first) && !shown(last)).then_some(reason);
    }
    let span = |from: usize, to: usize| match from == to {
        true => from.to_string(),
        false => format!("{from} to {to}"),
    };
    let (mut hidden, mut next) = (Vec::new(), first);
    for &(from, to) in ranges {
        if to < next || from > last {
            continue;
        }
        if from > next {
            hidden.push(span(next, from.saturating_sub(1)));
        }
        next = to.saturating_add(1);
    }
    if next <= last {
        hidden.push(span(next, last));
    }
    let lines = hidden.join(", ");
    let reason = format!("lines {lines} are not shown whole and must not be edited");
    (!hidden.is_empty()).then_some(reason)
}

fn read(files: &[Shown], answer: &str) -> Read<(Edits, Vec<String>)> {
    let value = zodchi_json::parse(answer, 1_048_576)?;
    let root = Node::root(&value);
    root.fields("edits", "files")?;
    let mut edits = Edits::new();
    for item in root.key("edits").items()? {
        item.fields("file start end lines", "")?;
        let fault = |reason: &str| Fault::new(&item.place, reason, "Correct this edit");
        let name = item.key("file").text()?;
        let found = files.iter().enumerate().find(|(_, file)| file.path == name);
        let Some((index, file)) = found else {
            return Err(fault("Only a shown file can be edited"));
        };
        if file.read_only {
            let reason = format!("{name} is for reading only and must not be edited");
            return Err(fault(&reason));
        }
        let first = item.key("start").number(1, u64::from(u32::MAX))?;
        // In a module shown in part, lines may also be inserted without replacing one.
        let least = first.saturating_sub(u64::from(file.ranges.is_some()));
        let last = item.key("end").number(least, u64::from(u32::MAX))?;
        let line = |number: u64| usize::try_from(number).unwrap_or(usize::MAX);
        let (first, last, total) = (line(first), line(last), file.text.lines().count());
        if last > total {
            return Err(fault("The file has no such lines"));
        }
        let ranges = file.ranges.as_deref();
        if let Some(reason) = ranges.and_then(|ranges| unshown(ranges, first, last)) {
            return Err(fault(&format!("{name}: {reason}")));
        }
        let own = edits.entry(index).or_default();
        if own.last().is_some_and(|edit| edit.1 >= first) {
            return Err(fault("The ranges of one file must ascend without overlap"));
        }
        let mut lines = Vec::new();
        for node in item.key("lines").items()? {
            let one = node.value.as_str();
            let Some(one) = one.filter(|text| !text.contains(['\r', '\n', '\0'])) else {
                return Err(node.bad("one line without CR, LF or NUL"));
            };
            lines.push(one.to_owned());
        }
        // The model can move the original first line below a new header, mark included.
        // Strip only that verbatim copy, never a mark in arbitrary content or a patch.
        if first == 1 && last >= first && file.text.starts_with('\u{feff}') {
            if let Some(header) = file.text.lines().next() {
                if let Some(copy) = lines.iter_mut().skip(1).find(|s| s.as_str() == header) {
                    copy.remove(0);
                }
            }
        }
        own.push((first, last, lines));
    }
    let wanted = if root.has("files") {
        names(&root.key("files"), files, edits.is_empty())?
    } else {
        Vec::new()
    };
    Ok((edits, wanted))
}

/// The names of the wanted files, if any; they stand only beside an empty edit list.
/// Each is a plain relative path of a file that was not shown; permissions are not asked.
fn names(list: &Node<'_>, files: &[Shown], alone: bool) -> Read<Vec<String>> {
    let unseen = |name: &&str| {
        zodchi_patch::RelPath::parse(name).is_ok() && files.iter().all(|file| file.path != *name)
    };
    let mut wanted = Vec::new();
    for node in list.items()? {
        let one = node.value.as_str();
        let Some(one) = one.filter(unseen) else {
            return Err(node.bad("a plain relative path of a file that is not shown"));
        };
        wanted.push(one.to_owned());
    }
    if !wanted.is_empty() && (!alone || wanted.len() > 12) {
        return Err(list.bad("1 to 12 names, only beside empty edits"));
    }
    Ok(wanted)
}

/// The last separator, also when the final line is unterminated.
fn ending(text: &str) -> Option<&'static str> {
    let (before, _) = text.rsplit_once('\n')?;
    Some(if before.ends_with('\r') { "\r\n" } else { "\n" })
}

/// Rebuilds a file by its original line numbers; untouched lines keep their own endings.
/// An edit that ends one line before its start inserts lines and replaces none.
pub(crate) fn splice(path: &str, old: &str, edits: &[(usize, usize, Vec<String>)]) -> Changed {
    const BOM: char = '\u{feff}';
    let plain = old.strip_prefix(BOM).unwrap_or(old);
    let mut rest = plain.split_inclusive('\n').peekable();
    let (mut new, mut next, mut changes) = (String::new(), 1, Vec::new());
    // The lines of the earlier edits: they shift the new numbers.
    let (mut added, mut removed) = (0_usize, 0_usize);
    for (first, last, lines) in edits {
        new.extend(rest.by_ref().take(first.saturating_sub(next)));
        let count = last.saturating_add(1).saturating_sub(*first);
        let cut: Vec<&str> = rest.by_ref().take(count).collect();
        let was: Vec<&str> = cut.iter().flat_map(|piece| piece.lines()).collect();
        let mut lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        if new.is_empty() {
            if let Some(line) = lines.first_mut() {
                *line = line.trim_start_matches(BOM);
            }
        }
        let head = was.iter().zip(&lines).take_while(|(a, b)| a == b).count();
        let ends = was.iter().skip(head).rev();
        let pairs = ends.zip(lines.iter().skip(head).rev());
        let tail = pairs.take_while(|(a, b)| a == b).count();
        let same = head.saturating_add(tail);
        let (gone, come) = (
            was.len().saturating_sub(same),
            lines.len().saturating_sub(same),
        );
        new.extend(cut.iter().take(head).copied());
        let after = head.saturating_add(gone);
        let following = cut
            .get(after)
            .or_else(|| rest.peek())
            .and_then(|s| ending(s));
        let mut local = ending(&new).or(following).unwrap_or("\n");
        // An append needs a separator before the first added line as well.
        if come > 0 && !new.is_empty() && !new.ends_with('\n') {
            new.push_str(local);
        }
        let mut replaced = cut.iter().skip(head).take(gone);
        for &line in lines.iter().skip(head).take(come) {
            if let Some(eol) = replaced.next().and_then(|s| ending(s)) {
                local = eol;
            }
            new.extend([line, local]);
        }
        new.extend(cut.iter().skip(after).copied());
        if gone > 0 || come > 0 {
            let old_start = first.saturating_add(head);
            let own = was.iter().skip(head).take(gone);
            let change = Change {
                old_start,
                new_start: old_start.saturating_add(added).saturating_sub(removed),
                removed: own.map(|&line| line.to_owned()).collect(),
                added: lines
                    .iter()
                    .skip(head)
                    .take(come)
                    .map(|&line| line.to_owned())
                    .collect(),
            };
            join(&mut changes, change);
        }
        added = added.saturating_add(come);
        removed = removed.saturating_add(gone);
        next = last.saturating_add(1);
    }
    new.extend(rest);
    // A file without a final newline stays without one.
    if !old.ends_with('\n') {
        let cut = new.strip_suffix("\r\n").or_else(|| new.strip_suffix('\n'));
        let kept = cut.map_or(new.len(), str::len);
        new.truncate(kept);
    }
    // A deletion can also expose a leading mark on the next original line.
    let marks = new.len().saturating_sub(new.trim_start_matches(BOM).len());
    new.drain(..marks);
    if old.starts_with(BOM) {
        new.insert(0, BOM);
    }
    Changed {
        path: path.to_owned(),
        old: old.to_owned(),
        new,
        changes,
    }
}

/// Edits that touch each other are one change; their new numbers then touch too.
fn join(changes: &mut Vec<Change>, next: Change) {
    match changes.last_mut() {
        Some(last) if last.old_start.saturating_add(last.removed.len()) == next.old_start => {
            last.removed.extend(next.removed);
            last.added.extend(next.added);
        }
        _ => changes.push(next),
    }
}
