//! A large 1C module by its routines: where each begins and ends, whom it calls and who calls
//! it, so that a model sees the needed ones with their links and not the whole module.

use std::collections::{BTreeMap, BTreeSet};

/// A procedure or function; lines are counted from 1 and include the comments and
/// directives right above it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Routine {
    pub name: String,
    pub first: usize,
    pub last: usize,
    /// The line of its own heading.
    pub heading: usize,
    /// Places in the list of the routines that it calls or names in a string.
    pub calls: Vec<usize>,
    /// It runs code from text, so that not every call of it can be seen.
    pub hidden_calls: bool,
}

/// The places of the routines that a task needs in a module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picked {
    /// Those to change: they are shown with their links.
    pub change: Vec<usize>,
    /// Those that are only read.
    pub read: Vec<usize>,
}

/// What a model is shown of a module.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// Inclusive ranges of whole lines, in order and apart from each other.
    pub ranges: Vec<(usize, usize)>,
    /// Lines outside the ranges that call a chosen routine.
    pub callers: Vec<usize>,
    /// Places of the routines that are named only by their headings.
    pub rest: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Text(&'a str),
    Sign(char),
}

const BEGIN: &[&str] = &["процедура", "функция", "procedure", "function"];
const END: &[&str] = &[
    "конецпроцедуры",
    "конецфункции",
    "endprocedure",
    "endfunction",
];
const DYNAMIC: &[&str] = &["выполнить", "вычислить", "execute", "eval"];
const SELF: &[&str] = &["этотобъект", "этаформа", "thisobject", "thisform"];

fn folded(word: &str) -> String {
    word.to_lowercase()
}

fn one_of(word: &str, list: &[&str]) -> bool {
    list.contains(&folded(word).as_str())
}

/// The words, strings and signs with their lines; comments and directives are left out.
fn tokens(text: &str) -> Vec<(usize, Token<'_>)> {
    let mut found = Vec::new();
    // A string goes on in the next line only behind a bar.
    let mut inside = false;
    for (number, line) in (1..).zip(text.split('\n')) {
        let start = line.trim_start();
        if inside {
            if start.starts_with("//") || start.trim_end().is_empty() {
                continue;
            }
            inside = start.starts_with('|');
        }
        if !inside && (start.starts_with('#') || start.starts_with('&')) {
            continue;
        }
        let mut rest = start;
        while let Some(sign) = rest.chars().next() {
            if inside {
                let (held, after) = quoted(rest);
                inside = after.is_none();
                found.push((number, Token::Text(held)));
                rest = after.unwrap_or("");
            } else if rest.starts_with("//") {
                break;
            } else if sign == '"' {
                inside = true;
                rest = rest.get(1..).unwrap_or("");
                // An opening quote at the end of a line.
                if rest.trim_end().is_empty() {
                    break;
                }
            } else if sign.is_alphanumeric() || sign == '_' {
                let end = rest
                    .find(|sign: char| !(sign.is_alphanumeric() || sign == '_'))
                    .unwrap_or(rest.len());
                let (word, after) = rest.split_at(end);
                found.push((number, Token::Word(word)));
                rest = after;
            } else {
                if !sign.is_whitespace() {
                    found.push((number, Token::Sign(sign)));
                }
                rest = rest.get(sign.len_utf8()..).unwrap_or("");
            }
        }
    }
    found
}

/// The text up to the closing quote and what follows it; nothing follows in this line when
/// the string is not closed. A doubled quote belongs to the string.
fn quoted(line: &str) -> (&str, Option<&str>) {
    let mut signs = line.char_indices().peekable();
    while let Some((at, sign)) = signs.next() {
        if sign == '"' && signs.next_if(|next| next.1 == '"').is_none() {
            let (held, after) = line.split_at(at);
            return (held, after.get(1..));
        }
    }
    (line, None)
}

/// The routines of a module in their order; none when the text is no 1C code.
pub fn routines(text: &str) -> Vec<Routine> {
    let lines: Vec<&str> = text.split('\n').collect();
    let tokens = tokens(text);
    let mut found: Vec<Routine> = Vec::new();
    let mut bodies: Vec<&[(usize, Token<'_>)]> = Vec::new();
    let mut at = 0_usize;
    while let Some(window) = tokens.get(at..) {
        let [(heading, Token::Word(begin)), (_, Token::Word(name)), (_, Token::Sign('(')), body @ ..] =
            window
        else {
            if window.is_empty() {
                break;
            }
            at = at.saturating_add(1);
            continue;
        };
        if !one_of(begin, BEGIN) {
            at = at.saturating_add(1);
            continue;
        }
        let end = body.iter().position(|token| match token.1 {
            Token::Word(word) => one_of(word, END),
            _ => false,
        });
        // A routine without its end reaches to the end of the module.
        let length = end.unwrap_or(body.len());
        let body = body.get(..length).unwrap_or(&[]);
        let last = match end {
            Some(_) => tokens.get(at.saturating_add(3).saturating_add(length)),
            None => None,
        };
        let above = lines.get(..heading.saturating_sub(1)).unwrap_or(&[]);
        let notes = above.iter().rev().take_while(|line| {
            let line = line.trim_start();
            line.starts_with('&') || line.starts_with("//")
        });
        found.push(Routine {
            name: (*name).to_owned(),
            first: heading.saturating_sub(notes.count()),
            last: last.map_or(lines.len(), |token| token.0),
            heading: *heading,
            calls: Vec::new(),
            hidden_calls: false,
        });
        bodies.push(body);
        at = at.saturating_add(4).saturating_add(length);
    }
    let places: BTreeMap<String, usize> = found
        .iter()
        .enumerate()
        .map(|(place, routine)| (folded(&routine.name), place))
        .collect();
    let links: Vec<(BTreeSet<usize>, bool)> =
        bodies.iter().map(|body| linked(body, &places)).collect();
    for (place, (routine, (calls, hidden))) in found.iter_mut().zip(links).enumerate() {
        routine.calls = calls.into_iter().filter(|call| *call != place).collect();
        routine.hidden_calls = hidden;
    }
    found
}

/// The routines that a body calls or names in a string, as a handler of the platform is, and
/// whether it runs code from text.
fn linked(
    body: &[(usize, Token<'_>)],
    places: &BTreeMap<String, usize>,
) -> (BTreeSet<usize>, bool) {
    let mut calls = BTreeSet::new();
    let mut hidden = false;
    for (at, (_, token)) in body.iter().enumerate() {
        let near = |step: usize| at.checked_sub(step).and_then(|at| body.get(at));
        let of = near(1).is_some_and(|before| before.1 == Token::Sign('.'));
        let own = near(2).is_some_and(|object| match object.1 {
            Token::Word(word) => one_of(word, SELF),
            _ => false,
        });
        let called = body
            .get(at.saturating_add(1))
            .is_some_and(|after| after.1 == Token::Sign('('));
        match token {
            Token::Word(word) if called && (!of || own) => {
                calls.extend(places.get(&folded(word)));
                hidden |= !of && one_of(word, DYNAMIC);
            }
            Token::Text(text) => calls.extend(places.get(&folded(text))),
            _ => {}
        }
    }
    (calls, hidden)
}

/// The lines of `text` that call one of `names` of another module: behind its own name, or,
/// for a file of the same object, behind any name.
pub fn callers(text: &str, module: &str, same: bool, names: &[&str]) -> Vec<usize> {
    let names: BTreeSet<String> = names.iter().map(|name| folded(name)).collect();
    let module = folded(module);
    let tokens = tokens(text);
    let mut found = BTreeSet::new();
    for window in tokens.windows(4) {
        let [before, (_, Token::Sign('.')), (line, Token::Word(name)), (_, Token::Sign('('))] =
            window
        else {
            continue;
        };
        let named = matches!(before.1, Token::Word(word) if folded(word) == module);
        if (named || same) && names.contains(&folded(name)) {
            found.insert(*line);
        }
    }
    found.into_iter().collect()
}

/// What to show for the `picked` routines: they and the head of the module always; those that
/// the ones to change call while all shown lines stay within `limit` bytes, and the callers of
/// the ones to change as lines.
pub fn view(text: &str, routines: &[Routine], picked: &Picked, limit: usize) -> View {
    let lines: Vec<&str> = text.split('\n').collect();
    let size = |(first, last): (usize, usize)| {
        let shown = lines.get(first.saturating_sub(1)..last).unwrap_or(&[]);
        let sizes = shown.iter().map(|line| line.len().saturating_add(8));
        sizes.fold(0, usize::saturating_add)
    };
    let span = |place: usize| routines.get(place).map(|one| (one.first, one.last));
    let mut wanted: BTreeSet<usize> = picked.change.iter().copied().collect();
    wanted.retain(|place| *place < routines.len());
    let mut taken: BTreeSet<usize> = picked.read.iter().copied().collect();
    taken.retain(|place| *place < routines.len());
    taken.extend(&wanted);
    let mut ranges: Vec<(usize, usize)> = taken.iter().filter_map(|place| span(*place)).collect();
    // The variables of the module stand before its first routine, its own code after the last.
    let head = routines
        .first()
        .map_or(lines.len(), |one| one.first.saturating_sub(1));
    if head > 0 {
        ranges.push((1, head));
    }
    if let Some(after) = routines.last().map(|one| one.last.saturating_add(1)) {
        if after <= lines.len() {
            ranges.push((after, lines.len()));
        }
    }
    let mut bytes = ranges
        .iter()
        .map(|range| size(*range))
        .fold(0, usize::saturating_add);
    let called = wanted.iter().filter_map(|place| routines.get(*place));
    for place in called.flat_map(|routine| routine.calls.iter().copied()) {
        let Some(range) = span(place).filter(|_| !taken.contains(&place)) else {
            continue;
        };
        let more = bytes.saturating_add(size(range));
        if more <= limit {
            bytes = more;
            taken.insert(place);
            ranges.push(range);
        }
    }
    ranges.sort_unstable();
    ranges.dedup();
    let places: BTreeMap<String, usize> = wanted
        .iter()
        .filter_map(|place| Some((folded(&routines.get(*place)?.name), *place)))
        .collect();
    let shown = |line: usize| {
        ranges
            .iter()
            .any(|(first, last)| (*first..=*last).contains(&line))
    };
    let tokens = tokens(text);
    let mut found = BTreeSet::new();
    for (at, (line, _)) in tokens.iter().enumerate() {
        let from = at.saturating_sub(2);
        let near = tokens.get(from..).unwrap_or(&[]);
        let near = near.get(..near.len().min(4)).unwrap_or(&[]);
        if !shown(*line) && names_one(near, at.saturating_sub(from), &places) {
            found.insert(*line);
        }
    }
    View {
        ranges,
        callers: found.into_iter().collect(),
        rest: (0..routines.len())
            .filter(|place| !taken.contains(place))
            .collect(),
    }
}

/// Whether the token at `at` of a few near ones calls or names one of the routines.
fn names_one(near: &[(usize, Token<'_>)], at: usize, places: &BTreeMap<String, usize>) -> bool {
    let is = |step: usize, sign: char| {
        near.get(step)
            .is_some_and(|token| token.1 == Token::Sign(sign))
    };
    let of = at.checked_sub(1).is_some_and(|before| is(before, '.'));
    let own = at.checked_sub(2).and_then(|object| near.get(object));
    let own = own.is_some_and(|object| matches!(object.1, Token::Word(word) if one_of(word, SELF)));
    match near.get(at).map(|token| token.1) {
        Some(Token::Word(word)) => {
            is(at.saturating_add(1), '(') && (!of || own) && places.contains_key(&folded(word))
        }
        Some(Token::Text(text)) => places.contains_key(&folded(text)),
        _ => false,
    }
}
