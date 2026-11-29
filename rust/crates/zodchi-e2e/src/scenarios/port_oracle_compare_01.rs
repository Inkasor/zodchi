use super::record_flow;
use crate::harness::World;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::{io, path::Path};

const ID: &str = "oracle-compare";
const VALUE_SLOT: &str = "{value}";
const MAX_SAFE_INDEX: u64 = (1 << 53) - 1;

pub fn oracle_compare(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    record_flow(bin, out, scratch, ID, ID, |world, _, _| {
        paths(world)?;
        differences(world)?;
        expectations(world)?;
        binding(world)?;
        substitution(world)?;
        target_urls(world)?;
        effects(world)
    })
}

fn error(message: impl Into<String>) -> io::Error {
    let message: String = message.into();
    io::Error::other(message)
}

fn checked(world: &mut World, name: &str, passed: bool) -> io::Result<()> {
    // The original recorder strips diagnostic suffixes from assertion names.
    let recorded = name.split_once(": ").map_or(name, |(prefix, _)| prefix);
    world.assertion(recorded.into(), passed)
}

fn equal(world: &mut World, name: &str, got: Value, expected: Value) -> io::Result<()> {
    checked(world, name, got == expected)
        .map_err(|failure| error(format!("{failure} (got {got}, expected {expected})")))
}

macro_rules! eq {
    ($world:expr, $name:expr, $got:expr, $expected:expr $(,)?) => {
        equal($world, $name, json!($got), json!($expected))?
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    Key(String),
    Index(u64),
    Any,
}

fn parse_path(text: Option<&str>) -> io::Result<Vec<Segment>> {
    let text = text.ok_or_else(|| error("a path is text"))?;
    let bad = || error(format!("bad path {}", json!(text)));
    let mut chars = text.chars().peekable();
    let mut result = Vec::new();
    while chars.peek().is_some() {
        let mut key = String::new();
        while let Some(&ch) = chars.peek() {
            match ch {
                '.' | '[' => break,
                ']' => return Err(bad()),
                '\\' => {
                    chars.next();
                    key.push(chars.next().ok_or_else(bad)?);
                }
                _ => {
                    chars.next();
                    key.push(ch);
                }
            }
        }
        if !key.is_empty() {
            result.push(Segment::Key(key));
        } else if !result.is_empty() || chars.peek() != Some(&'[') {
            return Err(bad());
        }
        while chars.next_if_eq(&'[').is_some() {
            let mut inner = String::new();
            loop {
                match chars.next().ok_or_else(bad)? {
                    ']' => break,
                    ch => inner.push(ch),
                }
            }
            if inner == "*" {
                result.push(Segment::Any);
            } else {
                let index = inner.parse::<u64>().map_err(|_| bad())?;
                if index > MAX_SAFE_INDEX || inner != index.to_string() {
                    return Err(bad());
                }
                result.push(Segment::Index(index));
            }
        }
        if chars.peek().is_some() && (chars.next() != Some('.') || chars.peek().is_none()) {
            return Err(bad());
        }
    }
    Ok(result)
}

fn decode_segments(value: &Value) -> io::Result<Vec<Segment>> {
    let bad = || error("invalid typed path segment");
    value
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .map(|part| {
            let kinds = ["key", "index", "any"];
            let mut kinds = kinds.into_iter().filter(|kind| part.get(*kind).is_some());
            let kind = kinds.next().ok_or_else(bad)?;
            if kinds.next().is_some() {
                return Err(bad());
            }
            match kind {
                "key" => part[kind]
                    .as_str()
                    .filter(|key| !key.is_empty())
                    .map(|key| Segment::Key(key.to_owned())),
                "index" => part[kind]
                    .as_f64()
                    .filter(|n| *n >= 0.0 && *n <= MAX_SAFE_INDEX as f64 && n.fract() == 0.0)
                    .map(|n| Segment::Index(n as u64)),
                "any" => (part[kind] == true).then_some(Segment::Any),
                _ => None,
            }
            .ok_or_else(bad)
        })
        .collect()
}

fn path_input(value: &Value) -> io::Result<Vec<Segment>> {
    match value.as_str() {
        Some(text) => parse_path(Some(text)),
        None => decode_segments(value),
    }
}

fn format_path(segments: &[Segment]) -> String {
    let mut text = String::new();
    for segment in segments {
        match segment {
            Segment::Key(key) => {
                if !text.is_empty() {
                    text.push('.');
                }
                for ch in key.chars() {
                    if matches!(ch, '.' | '[' | ']' | '\\') {
                        text.push('\\');
                    }
                    text.push(ch);
                }
            }
            Segment::Index(index) => text.push_str(&format!("[{index}]")),
            Segment::Any => text.push_str("[*]"),
        }
    }
    text
}

fn concrete_path(text: &str) -> io::Result<Vec<Segment>> {
    let segments = parse_path(Some(text))?;
    if segments.contains(&Segment::Any) {
        return Err(error("a concrete path cannot contain [*]"));
    }
    Ok(segments)
}

#[derive(Clone, Debug)]
enum Data {
    Scalar(Value),
    // Keep input order so the diff fixtures exercise sorting and order independence.
    Object(Vec<(String, Data)>),
    Array(Vec<Data>),
    Bound { name: String, template: String },
}

fn object_field<'a>(fields: &'a [(String, Data)], key: &str) -> Option<&'a Data> {
    fields
        .iter()
        .find_map(|(field, value)| (field == key).then_some(value))
}

impl PartialEq for Data {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Scalar(left), Self::Scalar(right)) => left == right,
            (Self::Object(left), Self::Object(right)) => {
                left.len() == right.len()
                    && left
                        .iter()
                        .all(|(key, value)| object_field(right, key) == Some(value))
            }
            (Self::Array(left), Self::Array(right)) => left == right,
            (
                Self::Bound { name, template },
                Self::Bound {
                    name: other_name,
                    template: other_template,
                },
            ) => name == other_name && template == other_template,
            _ => false,
        }
    }
}

impl Data {
    fn display(&self) -> Value {
        match self {
            Self::Scalar(value) => value.clone(),
            Self::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, val)| (key.clone(), val.display()))
                    .collect(),
            ),
            Self::Array(items) => Value::Array(items.iter().map(Self::display).collect()),
            Self::Bound { name, template } if template == VALUE_SLOT => {
                json!(format!("<bound:{name}>"))
            }
            Self::Bound { name, template } => json!(format!("<bound:{name}:{template}>")),
        }
    }

    fn at(&self, segment: &Segment) -> Option<&Self> {
        match (self, segment) {
            (Self::Object(fields), Segment::Key(key)) => object_field(fields, key),
            (Self::Array(items), Segment::Index(index)) => items.get(usize::try_from(*index).ok()?),
            _ => None,
        }
    }

    fn at_mut(&mut self, segments: &[Segment]) -> Option<&mut Self> {
        let Some((first, rest)) = segments.split_first() else {
            return Some(self);
        };
        match (self, first) {
            (Self::Object(fields), Segment::Key(key)) => fields
                .iter_mut()
                .find(|(field, _)| field == key)?
                .1
                .at_mut(rest),
            (Self::Array(items), Segment::Index(index)) => {
                items.get_mut(usize::try_from(*index).ok()?)?.at_mut(rest)
            }
            _ => None,
        }
    }

    fn get(&self, path: &str) -> io::Result<&Self> {
        let mut node = self;
        for segment in concrete_path(path)? {
            node = node
                .at(&segment)
                .ok_or_else(|| error(format!("missing {path}")))?;
        }
        Ok(node)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Scalar(value) => value.as_str(),
            _ => None,
        }
    }

    fn is_bound(&self) -> bool {
        matches!(self, Self::Bound { .. })
    }
}

impl From<Value> for Data {
    fn from(value: Value) -> Self {
        match value {
            Value::Object(fields) => Self::Object(
                fields
                    .into_iter()
                    .map(|(key, val)| (key, Self::from(val)))
                    .collect(),
            ),
            Value::Array(items) => Self::Array(items.into_iter().map(Self::from).collect()),
            scalar => Self::Scalar(scalar),
        }
    }
}

fn locations<'a>(root: &'a Data, path: &[Segment]) -> Vec<(Vec<Segment>, &'a Data)> {
    let mut hits = vec![(Vec::new(), root)];
    for segment in path {
        let mut next = Vec::new();
        for (prefix, node) in hits {
            if let (Segment::Any, Data::Array(items)) = (segment, node) {
                for (index, child) in items.iter().enumerate() {
                    let mut concrete = prefix.clone();
                    concrete.push(Segment::Index(index as u64));
                    next.push((concrete, child));
                }
            } else if let Some(child) = node.at(segment) {
                let mut concrete = prefix;
                concrete.push(segment.clone());
                next.push((concrete, child));
            }
        }
        hits = next;
    }
    hits
}

fn read_paths(view: Value, path: Value) -> io::Result<Vec<Value>> {
    Ok(locations(&Data::from(view), &path_input(&path)?)
        .into_iter()
        .map(|(at, value)| json!({"path": format_path(&at), "value": value.display()}))
        .collect())
}

#[derive(Clone, Debug, PartialEq)]
struct Difference {
    path: String,
    old: Data,
    new: Data,
    old_absent: bool,
    new_absent: bool,
}

impl Difference {
    fn display(&self) -> Value {
        json!({
            "path": self.path,
            "old": self.old.display(),
            "new": self.new.display(),
            "oldAbsent": self.old_absent,
            "newAbsent": self.new_absent,
        })
    }
}

fn diff_views(old: &Data, new: &Data) -> Vec<Difference> {
    fn visit(
        old: Option<&Data>,
        new: Option<&Data>,
        path: &mut Vec<Segment>,
        output: &mut Vec<Difference>,
    ) {
        match (old, new) {
            (Some(Data::Object(old)), Some(Data::Object(new))) => {
                let mut fields: BTreeMap<&str, (Option<&Data>, Option<&Data>)> = BTreeMap::new();
                for (key, value) in old {
                    fields.entry(key).or_default().0 = Some(value);
                }
                for (key, value) in new {
                    fields.entry(key).or_default().1 = Some(value);
                }
                for (key, (previous, current)) in fields {
                    path.push(Segment::Key(key.to_owned()));
                    visit(previous, current, path, output);
                    path.pop();
                }
            }
            (Some(Data::Array(old)), Some(Data::Array(new))) if old.len() == new.len() => {
                for (index, (old, new)) in old.iter().zip(new).enumerate() {
                    path.push(Segment::Index(index as u64));
                    visit(Some(old), Some(new), path, output);
                    path.pop();
                }
            }
            _ if old != new => output.push(Difference {
                path: format_path(path),
                old: old.cloned().unwrap_or(Data::Scalar(Value::Null)),
                new: new.cloned().unwrap_or(Data::Scalar(Value::Null)),
                old_absent: old.is_none(),
                new_absent: new.is_none(),
            }),
            _ => {}
        }
    }

    let mut output = Vec::new();
    visit(Some(old), Some(new), &mut Vec::new(), &mut output);
    output
}

fn diffs(old: Value, new: Value) -> Vec<Difference> {
    diff_views(&old.into(), &new.into())
}

fn diff_paths(diffs: &[Difference]) -> Vec<&str> {
    diffs.iter().map(|change| change.path.as_str()).collect()
}

fn diff_display(diffs: &[Difference]) -> Vec<Value> {
    diffs.iter().map(Difference::display).collect()
}

fn paths(w: &mut World) -> io::Result<()> {
    for text in [
        "",
        "a",
        "a.b",
        r"a\.b",
        r"a\[0\]",
        r"a\]b",
        r"a\\b",
        "0",
        "[0]",
        "a[0]",
        "a[0][1].b",
        "a[*]",
        "[*].x",
        "[0][*]",
        r"a.b[2].c\.d",
    ] {
        eq!(
            w,
            &format!("round trip of the canonical path {}", json!(text)),
            format_path(&parse_path(Some(text))?),
            text
        );
    }
    let cases = [
        (r"a\.b", json!([{"key":"a.b"}]), r"a\.b is ONE key"),
        ("a.b", json!([{"key":"a"},{"key":"b"}]), "a.b is TWO keys"),
        (
            "a[0]",
            json!([{"key":"a"},{"index":0}]),
            "a[0] is a key and an index",
        ),
        (r"a\[0\]", json!([{"key":"a[0]"}]), r"a\[0\] is one key"),
        ("0", json!([{"key":"0"}]), "0 is the key 0"),
        ("[0]", json!([{"index":0}]), "[0] is the index 0"),
        (
            "a[*]",
            json!([{"key":"a"},{"any":true}]),
            "[*] is the any segment",
        ),
        ("", json!([]), "the empty text is the root"),
    ];
    for (text, typed, label) in &cases {
        checked(w, label, parse_path(Some(text))? == decode_segments(typed)?)?;
    }
    let texts: Vec<_> = cases[..6]
        .iter()
        .map(|(_, typed, _)| Ok(format_path(&decode_segments(typed)?)))
        .collect::<io::Result<_>>()?;
    eq!(
        w,
        "six different typed segment lists give six different texts",
        texts.iter().collect::<BTreeSet<_>>().len(),
        texts.len()
    );
    eq!(
        w,
        "typed key 0 and typed index 0 format differently",
        &texts[4..6],
        ["0", "[0]"]
    );
    eq!(
        w,
        "formatPath writes an any segment",
        format_path(&decode_segments(
            &json!([{"key":"a"},{"any":true},{"key":"b"}])
        )?),
        "a[*].b"
    );
    checked(
        w,
        "the empty key has no text: formatPath throws",
        decode_segments(&json!([{"key":""}])).is_err(),
    )?;
    checked(
        w,
        "an index segment is a non-negative integer",
        decode_segments(&json!([{"index":-1}])).is_err()
            && decode_segments(&json!([{"index":1.5}])).is_err(),
    )?;
    checked(
        w,
        "a segment with two kinds throws",
        decode_segments(&json!([{"key":"a","index":1}])).is_err(),
    )?;
    for bad in [
        "a..b", ".a", "a.", "a[", "a[x]", "a[01]", "a[-1]", "a[]", "a[0]b", "a]", "a\\", "a.[0]",
        "a[1.5]", "a[ 1]",
    ] {
        let text = json!(bad).to_string();
        checked(
            w,
            &format!("parsePath throws an Error naming the text for {text}"),
            parse_path(Some(bad)).is_err_and(|e| e.to_string().contains(&text)),
        )?;
    }
    checked(
        w,
        "parsePath of a non-text throws",
        parse_path(json!(5).as_str()).is_err(),
    )?;

    let reads = [
        (
            json!({"a":[{"b":1},{"b":2},{"c":3}]}),
            json!("a[*].b"),
            json!([{"path":"a[0].b","value":1},{"path":"a[1].b","value":2}]),
            "[*] expands to concrete indices and skips elements without the key",
        ),
        (
            json!({"a":[10,20]}),
            json!("a[1]"),
            json!([{"path":"a[1]","value":20}]),
            "an index reads an array element",
        ),
        (
            json!({"a":[10,20]}),
            json!([{"key":"a"},{"index":0}]),
            json!([{"path":"a[0]","value":10}]),
            "readPaths takes typed segments too",
        ),
        (
            json!({"a":{"b":1}}),
            json!("a.zz"),
            json!([]),
            "a missing key gives no entry",
        ),
        (
            json!({"a":[1]}),
            json!("a[5]"),
            json!([]),
            "an index past the end gives no entry",
        ),
        (
            json!({"a":{"0":"x"}}),
            json!("a[0]"),
            json!([]),
            "an index reads only an array: an object with the key 0 is not an array",
        ),
        (
            json!({"a":["x"]}),
            json!("a.0"),
            json!([]),
            "a key reads only an object: the key 0 does not read an array element",
        ),
    ];
    for (view, path, expected, label) in reads {
        eq!(w, label, read_paths(view, path)?, expected);
    }
    let inherited = ["toString", "constructor", "__proto__"]
        .map(|name| read_paths(json!({}), json!(name)))
        .into_iter()
        .collect::<io::Result<Vec<_>>>()?;
    eq!(
        w,
        "a key reads only an own property, never an inherited one",
        inherited,
        json!([[], [], []])
    );
    let reads = [
        (
            json!({"a":1}),
            "",
            json!([{"path":"","value":{"a":1}}]),
            "the root path reads the whole view",
        ),
        (
            json!({"a.b":1}),
            r"a\.b",
            json!([{"path":r"a\.b","value":1}]),
            r"the literal key a.b is found by a\.b",
        ),
        (
            json!({"a.b":1}),
            "a.b",
            json!([]),
            "the nested path a.b does not find the literal key a.b",
        ),
        (
            json!({"a":{"b":1}}),
            "a.b",
            json!([{"path":"a.b","value":1}]),
            "the nested a then b is found by a.b",
        ),
        (
            json!({"a":{"b":1}}),
            r"a\.b",
            json!([]),
            r"a\.b does not find the nested a then b",
        ),
        (
            json!({"a[0]":1,"a":[2]}),
            r"a\[0\]",
            json!([{"path":r"a\[0\]","value":1}]),
            r"a\[0\] finds only the literal key a[0]",
        ),
        (
            json!({"a[0]":1,"a":[2]}),
            "a[0]",
            json!([{"path":"a[0]","value":2}]),
            "a[0] finds only the array element",
        ),
    ];
    for (view, path, expected, label) in reads {
        eq!(w, label, read_paths(view, json!(path))?, expected);
    }
    Ok(())
}

fn differences(w: &mut World) -> io::Result<()> {
    eq!(
        w,
        "key order never matters",
        diff_display(&diffs(
            json!({"a":1,"b":{"c":2,"d":3}}),
            json!({"b":{"d":3,"c":2},"a":1})
        )),
        json!([])
    );
    eq!(
        w,
        "array order is significant",
        diff_paths(&diffs(json!({"x":[1,2]}), json!({"x":[2,1]}))),
        ["x[0]", "x[1]"]
    );
    eq!(
        w,
        "arrays of different length are ONE diff at the array path holding both arrays",
        diff_display(&diffs(json!({"x":[1,2]}), json!({"x":[1,2,3]}))),
        json!([{"path":"x","old":[1,2],"new":[1,2,3],"oldAbsent":false,"newAbsent":false}])
    );
    eq!(
        w,
        "a shorter array is one diff, not a diff per element",
        diffs(json!({"x":[{"a":1}]}), json!({"x":[]})).len(),
        1
    );
    eq!(
        w,
        "a type change (number to string) is a diff",
        diff_display(&diffs(json!({"x":1}), json!({"x":"1"}))),
        json!([{"path":"x","old":1,"new":"1","oldAbsent":false,"newAbsent":false}])
    );
    eq!(
        w,
        "an object against an array is a diff",
        diffs(json!({"x":{}}), json!({"x":[]})).len(),
        1
    );
    eq!(
        w,
        "null against 0 is a diff",
        diffs(json!({"x":null}), json!({"x":0})).len(),
        1
    );
    let scalars = json!({"x":1,"y":"s","z":true,"n":null});
    eq!(
        w,
        "equal scalars give no diff",
        diff_display(&diffs(scalars.clone(), scalars)),
        json!([])
    );
    let marker = json!({"$absent":true});
    eq!(
        w,
        "absent to the marker object: old absent, new the marker",
        diff_display(&diffs(json!({}), json!({"x":marker}))),
        json!([{"path":"x","old":null,"new":marker,"oldAbsent":true,"newAbsent":false}])
    );
    eq!(
        w,
        "the marker object to absent: new absent",
        diff_display(&diffs(json!({"x":marker}), json!({}))),
        json!([{"path":"x","old":marker,"new":null,"oldAbsent":false,"newAbsent":true}])
    );
    eq!(
        w,
        "the marker object to 1: both present",
        diff_display(&diffs(json!({"x":marker}), json!({"x":1}))),
        json!([{"path":"x","old":marker,"new":1,"oldAbsent":false,"newAbsent":false}])
    );
    eq!(
        w,
        "a present null against an absent key is a diff (flags tell them apart)",
        diff_display(&diffs(json!({"x":null}), json!({}))),
        json!([{"path":"x","old":null,"new":null,"oldAbsent":false,"newAbsent":true}])
    );
    eq!(
        w,
        "an absent key against a present null is a diff",
        diff_display(&diffs(json!({}), json!({"x":null}))),
        json!([{"path":"x","old":null,"new":null,"oldAbsent":true,"newAbsent":false}])
    );
    eq!(
        w,
        r"the literal key a.b against the nested a then b: diffs at two different canonical paths",
        diff_paths(&diffs(json!({"a.b":1}), json!({"a":{"b":1}}))),
        ["a", r"a\.b"]
    );
    eq!(
        w,
        r"a changed literal key a.b is reported at a\.b",
        diff_paths(&diffs(json!({"a.b":1}), json!({"a.b":2}))),
        [r"a\.b"]
    );
    eq!(
        w,
        "a changed nested a then b is reported at a.b",
        diff_paths(&diffs(json!({"a":{"b":1}}), json!({"a":{"b":2}}))),
        ["a.b"]
    );
    let wide = |n| (0..11).map(|i| i * n).collect::<Vec<_>>();
    eq!(
        w,
        "indices come in numeric order (x[2] before x[10])",
        diff_paths(&diffs(json!({"x":wide(1)}), json!({"x":wide(2)}))),
        ["x[1]", "x[2]", "x[3]", "x[4]", "x[5]", "x[6]", "x[7]", "x[8]", "x[9]", "x[10]"]
    );
    let ordered = diffs(
        json!({"z":1,"a":1,"m":1,"😀":1,"\u{ffff}":1}),
        json!({"z":2,"a":2,"m":2,"😀":2,"\u{ffff}":2}),
    );
    eq!(
        w,
        "keys come in code-point order (U+FFFF before U+1F600, which the UTF-16 sort would reverse)",
        diff_paths(&ordered),
        ["a", "m", "z", "\u{ffff}", "😀"]
    );
    let shuffled = diffs(
        json!({"\u{ffff}":1,"😀":1,"m":1,"a":1,"z":1}),
        json!({"m":2,"z":2,"😀":2,"a":2,"\u{ffff}":2}),
    );
    eq!(
        w,
        "the output does not depend on the key order of the inputs",
        json!(diff_display(&ordered)).to_string(),
        json!(diff_display(&shuffled)).to_string()
    );
    let bad = diffs(json!({"x":{"y":1}}), json!({"x":{"y":2}}));
    checked(
        w,
        "the diff holds plain values",
        matches!(bad.as_slice(), [change] if change.old == Data::from(json!(1))),
    )?;
    let src = Data::from(json!({"x":{"y":[1]}}));
    let mut out = diff_views(&src, &json!({"x":{"y":[1,2]}}).into());
    let Some(Data::Array(old)) = out.first_mut().map(|change| &mut change.old) else {
        return checked(
            w,
            "a diff value is a copy: changing it does not change the input view",
            false,
        );
    };
    old.push(json!(99).into());
    eq!(
        w,
        "a diff value is a copy: changing it does not change the input view",
        src.display(),
        json!({"x":{"y":[1]}})
    );
    Ok(())
}

#[derive(Clone)]
struct Expected {
    id: String,
    step: Value,
    path: String,
    old: Option<Data>,
    new: Option<Data>,
    old_absent: bool,
    new_absent: bool,
    used: bool,
}

struct Tracker {
    expected: Vec<Expected>,
    applied: BTreeSet<String>,
}

#[derive(Clone)]
struct Applied {
    change: Difference,
    step: String,
    approved: Option<String>,
}

impl Tracker {
    fn new(expectations: Option<&[Value]>, scenario: &str) -> io::Result<Self> {
        let mut ids = BTreeSet::new();
        let mut expected = Vec::new();
        for entry in expectations.unwrap_or_default() {
            let id = entry["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| error("an expectation requires an id"))?;
            if !ids.insert(id) {
                return Err(error(format!("duplicate expectation id {id}")));
            }
            let path = entry["at"]
                .as_str()
                .ok_or_else(|| error("an expectation requires a path"))?;
            let path = format_path(&concrete_path(path)?);
            if entry["scenario"] == scenario {
                let old_absent = entry["oldAbsent"] == true;
                let new_absent = entry["newAbsent"] == true;
                let side = |field: &str, absent: bool| {
                    entry
                        .get(field)
                        .cloned()
                        .or_else(|| absent.then_some(Value::Null))
                        .map(Data::from)
                };
                expected.push(Expected {
                    id: id.into(),
                    step: entry["step"].clone(),
                    path,
                    old_absent,
                    new_absent,
                    old: side("old", old_absent),
                    new: side("new", new_absent),
                    used: false,
                });
            }
        }
        Ok(Self {
            expected,
            applied: BTreeSet::new(),
        })
    }

    fn apply(&mut self, diffs: &[Difference], step: &str) -> io::Result<Vec<Applied>> {
        if !self.applied.insert(step.into()) {
            return Err(error(format!("step {step} was already applied")));
        }
        Ok(diffs
            .iter()
            .map(|change| {
                let path = parse_path(Some(&change.path))
                    .map_or_else(|_| change.path.clone(), |segments| format_path(&segments));
                let approved = self
                    .expected
                    .iter_mut()
                    .find(|e| {
                        !e.used
                            && e.step == step
                            && e.path == path
                            && e.old_absent == change.old_absent
                            && e.new_absent == change.new_absent
                            && e.old.as_ref() == Some(&change.old)
                            && e.new.as_ref() == Some(&change.new)
                    })
                    .map(|e| {
                        e.used = true;
                        e.id.clone()
                    });
                Applied {
                    change: change.clone(),
                    step: step.into(),
                    approved,
                }
            })
            .collect())
    }

    fn unused(&self) -> Vec<&str> {
        self.expected
            .iter()
            .filter(|e| !e.used)
            .map(|e| e.id.as_str())
            .collect()
    }
}

fn approvals(diffs: &[Applied]) -> Vec<Option<&str>> {
    diffs.iter().map(|d| d.approved.as_deref()).collect()
}

fn first_applied(diffs: &[Applied]) -> io::Result<&Applied> {
    diffs
        .first()
        .ok_or_else(|| error("expected an applied diff"))
}

fn approved_by(expectation: Value, diffs: &[Difference]) -> io::Result<Option<String>> {
    let output = Tracker::new(Some(&[expectation]), "s")?.apply(diffs, "A")?;
    Ok(first_applied(&output)?.approved.clone())
}

fn unapproved(diffs: &[Applied]) -> Vec<&Difference> {
    diffs
        .iter()
        .filter(|d| d.approved.is_none())
        .map(|d| &d.change)
        .collect()
}

fn summarize(diffs: &[Applied], cap: usize) -> (Vec<&Applied>, usize) {
    let mut unique: Vec<&Applied> = Vec::new();
    for diff in diffs {
        if !unique
            .iter()
            .any(|earlier| earlier.change == diff.change && earlier.approved == diff.approved)
        {
            unique.push(diff);
        }
    }
    let more = unique.len().saturating_sub(cap);
    unique.truncate(cap);
    (unique, more)
}

fn merged(mut base: Value, extra: Value) -> Value {
    if let (Some(base), Value::Object(extra)) = (base.as_object_mut(), extra) {
        base.extend(extra);
    }
    base
}

fn view(response: Value, effects: Value) -> Value {
    json!({
        "response": merged(json!({"status":200,"headers":{},"body":null}), response),
        "effects": merged(json!({"rows":{},"calls":[],"jobs":[]}), effects),
    })
}

fn exp(extra: Value) -> Value {
    merged(
        json!({"id":"e1","scenario":"s","step":"A","at":"response.status","old":200,"new":201}),
        extra,
    )
}

fn expectations(w: &mut World) -> io::Result<()> {
    let status = diffs(
        view(json!({"status":200}), json!({})),
        view(json!({"status":201}), json!({})),
    );
    let mut one = Tracker::new(Some(&[exp(json!({}))]), "s")?;
    let mut all = one.apply(&status, "A")?;
    let b = one.apply(&status, "B")?;
    let first = |out: &[Applied]| out.first().map(|d| json!([d.approved, d.step]));
    eq!(
        w,
        "(1) the expectation for step A approves the diff of step A",
        first(&all),
        json!(["e1", "A"])
    );
    eq!(
        w,
        "(1) the same diff at step B is NOT approved by the expectation of step A",
        first(&b),
        json!([null, "B"])
    );
    all.extend(b);
    eq!(
        w,
        "(1) the unapproved diff of the whole output is not empty",
        unapproved(&all).len(),
        1
    );
    eq!(
        w,
        "(1) the expectation was used, so unused() is empty although step B has an unapproved diff",
        one.unused(),
        json!([])
    );
    let mut two = Tracker::new(
        Some(&[exp(json!({})), exp(json!({"id":"e2","step":"B"}))]),
        "s",
    )?;
    let mut both = two.apply(&status, "A")?;
    both.extend(two.apply(&status, "B")?);
    eq!(
        w,
        "(1) an expectation for A and one for B approve both steps",
        approvals(&both),
        ["e1", "e2"]
    );
    eq!(
        w,
        "(1) nothing unapproved and nothing unused then",
        [
            unapproved(&both)
                .iter()
                .map(|d| d.display())
                .collect::<Vec<_>>(),
            two.unused().iter().map(|id| json!(id)).collect()
        ],
        json!([[], []])
    );

    for (extra, label) in [
        (json!({"old":199}), "(2) a wrong old value approves nothing"),
        (json!({"new":202}), "(2) a wrong new value approves nothing"),
        (
            json!({"step":"B"}),
            "(2) an expectation of another step approves nothing",
        ),
        (
            json!({"scenario":"other"}),
            "(2) an expectation of another scenario approves nothing",
        ),
        (
            json!({"at":"response"}),
            "(2) the parent path does not approve a child diff",
        ),
        (
            json!({"at":"response.status.x"}),
            "(2) a child path does not approve a diff at the parent",
        ),
        (
            json!({"oldAbsent":true}),
            "(2) a wrong presence flag approves nothing",
        ),
        (
            json!({"old":"200"}),
            "(2) the string 200 is not the number 200",
        ),
    ] {
        eq!(w, label, approved_by(exp(extra), &status)?, Value::Null);
    }
    let parent = diffs(json!({"x":[1]}), json!({"x":[1,2]}));
    let child = diffs(json!({"x":[1]}), json!({"x":[2]}));
    eq!(
        w,
        "(2) the parent and the child diff used below sit at x and x[0]",
        [
            parent.first().map(|d| &d.path),
            child.first().map(|d| &d.path)
        ],
        ["x", "x[0]"]
    );
    eq!(
        w,
        "(2) an expectation at x[0] does not approve the diff of the whole array x",
        approved_by(exp(json!({"at":"x[0]","old":1,"new":2})), &parent)?,
        Value::Null
    );
    eq!(
        w,
        "(2) an expectation at x does not approve the diff of the element x[0]",
        approved_by(exp(json!({"at":"x","old":[1],"new":[2]})), &child)?,
        Value::Null
    );
    eq!(
        w,
        "(2) an expectation at x with both arrays approves the array diff",
        approved_by(exp(json!({"at":"x","old":[1],"new":[1,2]})), &parent)?,
        "e1"
    );

    let marker = json!({"$absent":true});
    let absent_marker = diffs(json!({}), json!({"x":marker}));
    let marker_absent = diffs(json!({"x":marker}), json!({}));
    let marker_one = diffs(json!({"x":marker}), json!({"x":1}));
    let m1 = json!({"id":"m1","scenario":"s","step":"s1","at":"x","oldAbsent":true,"new":marker});
    let mut results = Vec::new();
    for change in [&absent_marker, &marker_absent, &marker_one] {
        let output = Tracker::new(Some(std::slice::from_ref(&m1)), "s")?.apply(change, "s1")?;
        results.push(first_applied(&output)?.approved.clone());
    }
    eq!(
        w,
        "(3) { oldAbsent: true, new: marker } approves only absent-to-marker, not marker-to-absent nor marker-to-1",
        results,
        json!(["m1", null, null])
    );
    let mut m2 = Tracker::new(
        Some(&[
            json!({"id":"m2","scenario":"s","step":"s2","at":"x","old":marker,"new":1}),
            json!({"id":"m3","scenario":"s","step":"s1","at":"x","old":marker,"new":1}),
            json!({"id":"m4","scenario":"s","step":"s3","at":"x","old":marker,"new":1}),
        ]),
        "s",
    )?;
    let wrong_field = diffs(json!({"y":marker}), json!({"y":1}));
    let output = [
        m2.apply(&absent_marker, "s1")?,
        m2.apply(&marker_one, "s2")?,
        m2.apply(&wrong_field, "s3")?,
    ];
    let results = [
        first_applied(&output[0])?.approved.as_deref(),
        first_applied(&output[1])?.approved.as_deref(),
        first_applied(&output[2])?.approved.as_deref(),
    ];
    eq!(
        w,
        "(3) an expectation for marker-to-1 approves neither absent-to-marker nor a change of another field",
        results,
        json!([null, "m2", null])
    );
    let absent_one = diffs(json!({}), json!({"x":1}));
    eq!(
        w,
        "(3) an expectation with old null does not approve a diff whose old side is absent",
        approved_by(
            json!({"id":"m5","scenario":"s","step":"A","at":"x","old":null,"new":1}),
            &absent_one
        )?,
        Value::Null
    );
    eq!(
        w,
        "(3) the absent side written with oldAbsent and null approves absent-to-1",
        approved_by(
            json!({"id":"m6","scenario":"s","step":"A","at":"x","oldAbsent":true,"old":null,"new":1}),
            &absent_one
        )?,
        "m6"
    );

    let literal = diffs(json!({"x":{"a.b":1}}), json!({"x":{"a.b":2}}));
    let nested = diffs(json!({"x":{"a":{"b":1}}}), json!({"x":{"a":{"b":2}}}));
    let dot = |at| -> io::Result<[Option<String>; 2]> {
        let expectation = json!({"id":"d1","scenario":"s","step":"A","at":at,"old":1,"new":2});
        Ok([
            approved_by(expectation.clone(), &literal)?,
            approved_by(expectation, &nested)?,
        ])
    };
    eq!(
        w,
        r"(4) an expectation at x.a\.b approves only the literal-key diff",
        dot(r"x.a\.b")?,
        json!(["d1", null])
    );
    eq!(
        w,
        "(4) an expectation at x.a.b approves only the nested diff",
        dot("x.a.b")?,
        json!([null, "d1"])
    );

    let mut unused = Tracker::new(
        Some(&[
            exp(json!({"id":"u1","step":"never"})),
            exp(json!({"id":"u2","at":"response.nothing"})),
            exp(json!({"id":"u3"})),
            exp(json!({"id":"u4","scenario":"other"})),
        ]),
        "s",
    )?;
    eq!(
        w,
        "(5) before any apply all expectations of the scenario are unused, in list order, other scenarios left out",
        unused.unused(),
        ["u1", "u2", "u3"]
    );
    unused.apply(&status, "A")?;
    eq!(
        w,
        "(5) an expectation of a step never applied and one that matched nothing are unused",
        unused.unused(),
        ["u1", "u2"]
    );
    checked(
        w,
        "(5) a second apply of the same step throws",
        unused.apply(&[], "A").is_err(),
    )?;
    checked(
        w,
        "(5) another step can be applied",
        unused.apply(&[], "B").is_ok(),
    )?;
    checked(
        w,
        "(5) a duplicate id throws",
        Tracker::new(Some(&[exp(json!({})), exp(json!({}))]), "s").is_err(),
    )?;
    checked(
        w,
        "(5) a duplicate id throws even across scenarios",
        Tracker::new(
            Some(&[exp(json!({})), exp(json!({"scenario":"other"}))]),
            "s",
        )
        .is_err(),
    )?;
    checked(
        w,
        "(5) a bad at throws",
        Tracker::new(Some(&[exp(json!({"at":"a["}))]), "s").is_err(),
    )?;
    checked(
        w,
        "(5) an at with [*] throws",
        Tracker::new(Some(&[exp(json!({"at":"a[*].b"}))]), "s").is_err(),
    )?;
    let twin = Tracker::new(Some(&[exp(json!({}))]), "s")?
        .apply(&[status.clone(), status.clone()].concat(), "A")?;
    eq!(
        w,
        "(5) one expectation approves at most one diff",
        approvals(&twin),
        json!(["e1", null])
    );
    let original = status.clone();
    let applied = Tracker::new(Some(&[exp(json!({}))]), "s")?.apply(&status, "A")?;
    checked(
        w,
        "(5) apply returns new diffs and leaves its input alone",
        status == original
            && matches!(
                applied.as_slice(),
                [result] if status.first().is_some_and(|input| !std::ptr::eq(input, &result.change))
            ),
    )?;
    checked(
        w,
        "(5) a tracker with no expectation approves nothing and returns an empty list for an empty step",
        Tracker::new(Some(&[]), "s")?.apply(&[], "A")?.is_empty(),
    )?;
    eq!(
        w,
        "(5) no expectations at all is allowed",
        Tracker::new(None, "s")?.unused(),
        json!([])
    );

    let mut old = json!({"zz":0});
    let mut new = json!({"zz":1});
    let mut list = Vec::new();
    for i in 0..60 {
        let key = format!("k{i:02}");
        old[key.as_str()] = json!(0);
        new[key.as_str()] = json!(1);
        list.push(exp(json!({"id":format!("w{i}"),"at":key,"old":0,"new":1})));
    }
    let mut tracker = Tracker::new(Some(&list), "s")?;
    let wide = tracker.apply(&diffs(old, new), "A")?;
    let (shown, more) = summarize(&wide, 50);
    eq!(
        w,
        "(6) 61 diffs: the display shows 50 and says 11 more",
        [wide.len(), shown.len(), more],
        [61, 50, 11]
    );
    eq!(
        w,
        "(6) the unapproved diff is the 61st, past the cap",
        wide.get(60).map(|d| &d.change.path),
        "zz"
    );
    checked(
        w,
        "(6) the display does not show it",
        shown.iter().all(|d| d.change.path != "zz"),
    )?;
    eq!(
        w,
        "(6) the unapproved diff beyond the cap is still found in the full output",
        unapproved(&wide)
            .iter()
            .map(|d| &d.path)
            .collect::<Vec<_>>(),
        ["zz"]
    );
    eq!(
        w,
        "(6) every expectation was used although the display cut the list",
        tracker.unused(),
        json!([])
    );
    eq!(
        w,
        "(6) the cap is a parameter",
        summarize(&wide, 3).0.len(),
        3
    );
    let base = Applied {
        change: Difference {
            path: "p".into(),
            old: json!(1).into(),
            new: json!(2).into(),
            old_absent: false,
            new_absent: false,
        },
        step: "s1".into(),
        approved: None,
    };
    let mixed = [
        Applied {
            approved: Some("e".into()),
            ..base.clone()
        },
        base.clone(),
    ];
    let (shown, more) = summarize(&mixed, 50);
    eq!(
        w,
        "(6) an approved and an unapproved diff with the same path and values both survive",
        [shown.len(), more],
        [2, 0]
    );
    let repeated = ["s1", "s2", "s3"].map(|step| Applied {
        step: step.into(),
        ..base.clone()
    });
    let (shown, more) = summarize(&repeated, 50);
    eq!(
        w,
        "(6) a repeated identical diff is shown once and the first keeps its step",
        json!([shown.len(), more, shown.first().map(|d| &d.step)]),
        json!([1, 0, "s1"])
    );
    let mut other_value = base.clone();
    other_value.change.new = json!(3).into();
    let mut other_flag = base.clone();
    other_flag.change.old_absent = true;
    eq!(
        w,
        "(6) a differing value or flag is a different diff",
        summarize(&[base, other_value, other_flag], 50).0.len(),
        3
    );
    eq!(
        w,
        "(6) the unapproved copy of a repeated diff is not merged into the approved one, and counts in the verdict",
        [summarize(&twin, 50).0.len(), unapproved(&twin).len()],
        [2, 1]
    );
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
struct Reference {
    path: Vec<Segment>,
    name: String,
    template: String,
}

#[derive(Default)]
struct Bindings {
    names: BTreeMap<String, String>,
    persistent: Vec<Reference>,
}

struct Normalized {
    view: Data,
    violations: Vec<Value>,
}

impl Normalized {
    fn kinds(&self) -> Vec<&str> {
        self.violations
            .iter()
            .filter_map(|v| v["kind"].as_str())
            .collect()
    }

    fn at(&self, path: &str) -> io::Result<Value> {
        Ok(self.view.get(path)?.display())
    }
}

fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=30).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(u8::is_ascii_alphanumeric)
}

const NOTE_PATTERN: &str = "n_[0-9a-f]{8}";
const NOTE_AT: &str = "response.body.id";

// The fixture uses two ASCII classes and an alternation of literal strings.
fn matches_fixture_pattern(pattern: &str, value: &str) -> io::Result<bool> {
    match pattern {
        NOTE_PATTERN => Ok(value.strip_prefix("n_").is_some_and(|tail| {
            tail.len() == 8
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })),
        "[0-9]" => Ok(value.len() == 1 && value.as_bytes()[0].is_ascii_digit()),
        literals
            if literals
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'|') =>
        {
            Ok(literals.split('|').any(|literal| literal == value))
        }
        _ => Err(error(format!("unsupported fixture pattern {pattern}"))),
    }
}

fn violation(kind: &str, name: &str, at: &str) -> Value {
    json!({"kind":kind,"name":name,"at":at})
}

fn apply_ref(
    view: &mut Data,
    violations: &mut Vec<Value>,
    names: &BTreeMap<String, String>,
    reference: &Reference,
) -> io::Result<()> {
    let at = format_path(&reference.path);
    let Some(value) = names.get(&reference.name) else {
        violations.push(violation("ref-unbound", &reference.name, &at));
        return Ok(());
    };
    let expected = reference.template.replacen(VALUE_SLOT, value, 1);
    let hits = locations(view, &reference.path);
    if hits.is_empty() {
        violations.push(violation("ref-missing", &reference.name, &at));
    }
    let matches: Vec<_> = hits
        .into_iter()
        .filter_map(|(path, node)| {
            if node.as_str() == Some(expected.as_str()) {
                Some(path)
            } else {
                violations.push(violation(
                    "ref-mismatch",
                    &reference.name,
                    &format_path(&path),
                ));
                None
            }
        })
        .collect();
    for path in matches {
        let hit = view
            .at_mut(&path)
            .ok_or_else(|| error("lost reference location"))?;
        *hit = Data::Bound {
            name: reference.name.clone(),
            template: reference.template.clone(),
        };
    }
    Ok(())
}

fn normalize(view: &Data, step: &Value, state: &mut Bindings) -> io::Result<Normalized> {
    let mut view = view.clone();
    let mut violations = Vec::new();
    if let Some(binds) = step["bind"].as_object() {
        for (name, spec) in binds {
            if !valid_name(name) {
                return Err(error(format!("invalid bind name {name}")));
            }
            let pattern = spec["pattern"]
                .as_str()
                .ok_or_else(|| error("a bind requires a pattern"))?;
            let path = concrete_path(
                spec["at"]
                    .as_str()
                    .ok_or_else(|| error("a bind requires a path"))?,
            )?;
            if !matches!(path.first(), Some(Segment::Key(key)) if key == "response" || key == "effects")
            {
                return Err(error("a bind path starts with response or effects"));
            }
            let at = format_path(&path);
            let Some((hit, value)) = view.at_mut(&path).and_then(|node| {
                let value = node.as_str()?.to_owned();
                Some((node, value))
            }) else {
                violations.push(violation("bind-missing", name, &at));
                continue;
            };
            let refusal = if !matches_fixture_pattern(pattern, &value)? {
                Some("bind-pattern")
            } else if state.names.contains_key(name) {
                Some("bind-rebound")
            } else if spec["unique"] != false
                && state.names.values().any(|existing| existing == &value)
            {
                Some("bind-not-unique")
            } else {
                None
            };
            if let Some(kind) = refusal {
                violations.push(violation(kind, name, &at));
                continue;
            }
            state.names.insert(name.clone(), value);
            *hit = Data::Bound {
                name: name.clone(),
                template: VALUE_SLOT.into(),
            };
        }
    }

    for reference in &state.persistent {
        apply_ref(&mut view, &mut violations, &state.names, reference)?;
    }
    for spec in step["refs"].as_array().into_iter().flatten() {
        let path = parse_path(spec["at"].as_str())?;
        if path.is_empty() {
            return Err(error("a ref cannot be at the root"));
        }
        let name = spec["to"]
            .as_str()
            .map_or_else(|| spec["to"].to_string(), str::to_owned);
        let template = spec.get("template").map_or(Some(VALUE_SLOT), Value::as_str);
        let Some(template) = template.filter(|text| text.matches(VALUE_SLOT).count() == 1) else {
            violations.push(violation("ref-template", &name, &format_path(&path)));
            continue;
        };
        let reference = Reference {
            path,
            name,
            template: template.into(),
        };
        if !state.persistent.contains(&reference) {
            apply_ref(&mut view, &mut violations, &state.names, &reference)?;
            if spec["persist"] == true {
                state.persistent.push(reference);
            }
        }
    }
    Ok(Normalized { view, violations })
}

fn body(value: Value) -> Data {
    view(json!({"body":value}), json!({})).into()
}

fn note_decl() -> Value {
    json!({"bind":{"noteId":{"at":NOTE_AT,"pattern":NOTE_PATTERN}}})
}

fn with_refs(decl: &Value, refs: Value) -> Value {
    merged(decl.clone(), json!({"refs":refs}))
}

fn binding(w: &mut World) -> io::Result<()> {
    let engine = |id: &str| -> (Data, Data) {
        let create = view(
            json!({"status":201,"headers":{"location":format!("/notes/{id}")},"body":{"id":id,"title":"T"}}),
            json!({"rows":{"notes":[{"id":id,"title":"T"}]},"calls":[{"method":"POST","path":"/notify","body":{"noteId":id}}]}),
        );
        let archive = view(
            json!({"status":200,"body":{"id":id,"state":"archived"}}),
            json!({"rows":{"notes":[{"id":id,"title":"T","state":"archived"}]},"calls":[{"method":"POST","path":"/notify","body":{"noteId":id,"event":"note.archived"}}]}),
        );
        (create.into(), archive.into())
    };
    let decl = note_decl();
    let create_decl = with_refs(
        &decl,
        json!([
            {"at":"response.headers.location","to":"noteId","template":"/notes/{value}"},
            {"at":"effects.rows.notes[*].id","to":"noteId","persist":true},
            {"at":"effects.calls[0].body.noteId","to":"noteId"},
        ]),
    );
    let archive_decl = json!({"refs":[
        {"at":NOTE_AT,"to":"noteId"},
        {"at":"effects.calls[0].body.noteId","to":"noteId"},
    ]});
    let normalized_engine = |id| -> io::Result<_> {
        let (create, archive) = engine(id);
        let mut state = Bindings::default();
        let first = normalize(&create, &create_decl, &mut state)?;
        let second = normalize(&archive, &archive_decl, &mut state)?;
        Ok((first, second, state))
    };
    let (old_first, old_second, old_state) = normalized_engine("n_aaaa1111")?;
    let (new_first, new_second, new_state) = normalized_engine("n_bbbb2222")?;
    eq!(
        w,
        "two engines with different ids: the declared bind and refs raise no violation",
        [
            &old_first.violations,
            &old_second.violations,
            &new_first.violations,
            &new_second.violations
        ],
        json!([[], [], [], []])
    );
    eq!(
        w,
        "two engines with different ids and the same declared binds give NO diff in either step (id, Location, call body, persisted row)",
        [
            diff_display(&diff_views(&old_first.view, &new_first.view)),
            diff_display(&diff_views(&old_second.view, &new_second.view))
        ],
        json!([[], []])
    );
    let id = old_first.view.get(NOTE_AT)?;
    let location = old_first.view.get("response.headers.location")?;
    checked(
        w,
        "the id, the Location and the call body are bound references",
        id.is_bound()
            && location.is_bound()
            && old_first
                .view
                .get("effects.calls[0].body.noteId")?
                .is_bound(),
    )?;
    checked(
        w,
        "the persisted row ref bound the id of the cumulative row in the second step",
        new_second.view.get("effects.rows.notes[0].id")?.is_bound(),
    )?;
    let template = match location {
        Data::Bound { template, .. } => Some(template),
        _ => None,
    };
    eq!(
        w,
        "a composite ref keeps its template; the display text names it",
        json!([template, location.display().to_string()]),
        json!([
            "/notes/{value}",
            json!("<bound:noteId:/notes/{value}>").to_string()
        ])
    );
    eq!(
        w,
        "a default template displays as <bound:NAME>",
        id.display().to_string(),
        json!("<bound:noteId>").to_string()
    );
    eq!(
        w,
        "each engine's state keeps its own produced id",
        [old_state.names, new_state.names],
        json!([{"noteId":"n_aaaa1111"},{"noteId":"n_bbbb2222"}])
    );
    eq!(
        w,
        "an undeclared field stays as it is",
        old_first.at("response.body.title")?,
        "T"
    );

    let (original, _) = engine("n_aaaa1111");
    let frozen = serde_json::to_vec(&original.display())?;
    let copy = normalize(&original, &create_decl, &mut Bindings::default())?;
    checked(
        w,
        "the input view is not mutated and the result is a deep copy",
        serde_json::to_vec(&original.display())? == frozen
            && !std::ptr::eq(&original, &copy.view)
            && !std::ptr::eq(original.get("response")?, copy.view.get("response")?)
            && !std::ptr::eq(
                original.get("effects.rows.notes")?,
                copy.view.get("effects.rows.notes")?,
            ),
    )?;

    let norm = |value, step: &Value| -> io::Result<_> {
        let mut state = Bindings::default();
        let result = normalize(&body(value), step, &mut state)?;
        Ok((result, state.names))
    };
    let (r, names) = norm(json!({}), &decl)?;
    eq!(
        w,
        "bind-missing: no value at the location, nothing stored",
        json!([r.violations, names, r.at("response.body")?]),
        json!([[{"kind":"bind-missing","name":"noteId","at":NOTE_AT}],{},{}])
    );
    let (r, names) = norm(
        json!({"id":7}),
        &json!({"bind":{"noteId":{"at":NOTE_AT,"pattern":"[0-9]"}}}),
    )?;
    eq!(
        w,
        "bind-missing: a number is not a string, kept raw",
        json!([r.kinds(), names, r.at(NOTE_AT)?]),
        json!([["bind-missing"], {}, 7])
    );
    let (r, names) = norm(json!({"id":"zzz"}), &decl)?;
    eq!(
        w,
        "bind-pattern: the value does not match, kept raw, nothing stored",
        json!([r.violations, names, r.at(NOTE_AT)?]),
        json!([[{"kind":"bind-pattern","name":"noteId","at":NOTE_AT}],{},"zzz"])
    );
    let (r, _) = norm(json!({"id":"n_aaaa1111x"}), &decl)?;
    eq!(
        w,
        "bind-pattern: the pattern must match the FULL string",
        json!([r.kinds(), r.at(NOTE_AT)?]),
        json!([["bind-pattern"], "n_aaaa1111x"])
    );
    let (r, names) = norm(
        json!({"id":"n_1x"}),
        &json!({"bind":{"noteId":{"at":NOTE_AT,"pattern":"n_1|n_2"}}}),
    )?;
    eq!(
        w,
        "bind-pattern: an alternation is anchored as a whole (n_1x does not match n_1|n_2)",
        json!([r.kinds(), names]),
        json!([["bind-pattern"], {}])
    );

    let mut prior = Bindings::default();
    normalize(&body(json!({"id":"n_aaaa1111"})), &decl, &mut prior)?;
    let r = normalize(&body(json!({"id":"n_bbbb2222"})), &decl, &mut prior)?;
    eq!(
        w,
        "bind-rebound: a name bound already keeps its first value and the new location stays raw",
        json!([r.violations, prior.names, r.at(NOTE_AT)?]),
        json!([[{"kind":"bind-rebound","name":"noteId","at":NOTE_AT}],{"noteId":"n_aaaa1111"},"n_bbbb2222"])
    );
    let first = json!({"at":"response.body.a","pattern":NOTE_PATTERN});
    let second = json!({"at":"response.body.b","pattern":NOTE_PATTERN});
    let duplicate = json!({"a":"n_aaaa1111","b":"n_aaaa1111"});
    let (r, names) = norm(
        duplicate.clone(),
        &json!({"bind":{"first":first,"second":second}}),
    )?;
    eq!(
        w,
        "bind-not-unique: the same value under another name is refused, kept raw, nothing stored for it",
        json!([
            r.violations,
            names,
            r.view.get("response.body.a")?.is_bound(),
            r.at("response.body.b")?
        ]),
        json!([[{"kind":"bind-not-unique","name":"second","at":"response.body.b"}],{"first":"n_aaaa1111"},true,"n_aaaa1111"])
    );
    let mut prior = Bindings::default();
    normalize(
        &body(json!({"a":"n_aaaa1111"})),
        &json!({"bind":{"first":first}}),
        &mut prior,
    )?;
    let r = normalize(
        &body(json!({"b":"n_aaaa1111"})),
        &json!({"bind":{"second":second}}),
        &mut prior,
    )?;
    eq!(
        w,
        "bind-not-unique: a value bound in an earlier step counts too",
        r.kinds(),
        ["bind-not-unique"]
    );
    let (r, names) = norm(
        duplicate.clone(),
        &json!({"bind":{"first":first,"second":merged(second.clone(),json!({"unique":false}))}}),
    )?;
    eq!(
        w,
        "unique: false allows a repeated value",
        json!([r.violations, names]),
        json!([[],{"first":"n_aaaa1111","second":"n_aaaa1111"}])
    );
    let (r, _) = norm(
        duplicate,
        &json!({"bind":{"first":merged(first,json!({"unique":false})),"second":second}}),
    )?;
    eq!(
        w,
        "unique: false on the first bind does not excuse the second one",
        r.kinds(),
        ["bind-not-unique"]
    );

    let loc = "response.body.loc";
    let base_ref = json!({"at":loc,"to":"noteId"});
    let note = |extra| merged(json!({"id":"n_aaaa1111"}), extra);
    let (r, _) = norm(
        note(json!({"loc":"/notes/n_aaaa1111"})),
        &with_refs(
            &decl,
            json!([merged(base_ref.clone(), json!({"template":"/notes/"}))]),
        ),
    )?;
    eq!(
        w,
        "ref-template: a template with no {value} is refused, location kept raw",
        json!([r.violations, r.at(loc)?]),
        json!([[{"kind":"ref-template","name":"noteId","at":loc}],"/notes/n_aaaa1111"])
    );
    let (r, _) = norm(
        note(json!({"loc":"x"})),
        &with_refs(
            &decl,
            json!([
                merged(base_ref.clone(), json!({"template":"{value}{value}"})),
                merged(base_ref.clone(), json!({"template":5})),
            ]),
        ),
    )?;
    eq!(
        w,
        "ref-template: two {value} and a non-text template are refused",
        r.kinds(),
        ["ref-template", "ref-template"]
    );
    let (r, _) = norm(json!({"loc":"n_aaaa1111"}), &json!({"refs":[base_ref]}))?;
    eq!(
        w,
        "ref-unbound: the name is not bound, the location stays raw",
        json!([r.violations, r.at(loc)?]),
        json!([[{"kind":"ref-unbound","name":"noteId","at":loc}],"n_aaaa1111"])
    );
    let (r, _) = norm(
        note(json!({})),
        &with_refs(&decl, json!([{"at":"response.body.nowhere","to":"noteId"}])),
    )?;
    eq!(
        w,
        "ref-missing: no value at the location",
        r.violations,
        json!([{"kind":"ref-missing","name":"noteId","at":"response.body.nowhere"}])
    );
    let list = with_refs(&decl, json!([{"at":"response.body.list[*]","to":"noteId"}]));
    let (r, _) = norm(note(json!({"list":[]})), &list)?;
    eq!(
        w,
        "ref-missing: [*] over an empty array matches nothing",
        r.kinds(),
        ["ref-missing"]
    );
    let (r, _) = norm(
        note(json!({"loc":"n_bbbb2222"})),
        &with_refs(&decl, json!([base_ref])),
    )?;
    eq!(
        w,
        "ref-mismatch: another value, kept raw",
        json!([r.violations, r.at(loc)?]),
        json!([[{"kind":"ref-mismatch","name":"noteId","at":loc}],"n_bbbb2222"])
    );
    let (r, _) = norm(
        note(json!({"list":["n_aaaa1111","nope","n_aaaa1111"]})),
        &list,
    )?;
    eq!(
        w,
        "[*] checks every element: only the wrong one is a violation, at its own index",
        json!([
            r.violations,
            r.view.get("response.body.list[0]")?.is_bound(),
            r.at("response.body.list[1]")?,
            r.view.get("response.body.list[2]")?.is_bound()
        ]),
        json!([[{"kind":"ref-mismatch","name":"noteId","at":"response.body.list[1]"}],true,"nope",true])
    );

    let composite = with_refs(
        &decl,
        json!([merged(
            base_ref.clone(),
            json!({"template":"/notes/{value}"})
        )]),
    );
    for (label, value) in [
        ("a suffix", "/notes/n_aaaa1111x"),
        ("a longer path", "/notes/n_aaaa1111/extra"),
        ("a prefix", "x/notes/n_aaaa1111"),
        ("the id without the template", "n_aaaa1111"),
    ] {
        let (r, _) = norm(note(json!({"loc":value})), &composite)?;
        eq!(
            w,
            &format!("a partial reference ({label}) is ref-mismatch and stays raw"),
            json!([r.kinds(), r.at(loc)?]),
            json!([["ref-mismatch"], value])
        );
    }
    let (r, _) = norm(
        note(json!({"text":"see n_aaaa1111 now"})),
        &with_refs(&decl, json!([{"at":"response.body.text","to":"noteId"}])),
    )?;
    eq!(
        w,
        "the id inside a longer text under the default template is ref-mismatch (never contains)",
        json!([r.kinds(), r.at("response.body.text")?]),
        json!([["ref-mismatch"], "see n_aaaa1111 now"])
    );
    let (old, _) = norm(note(json!({"loc":"/notes/n_aaaa1111x"})), &composite)?;
    let (new, _) = norm(
        json!({"id":"n_bbbb2222","loc":"/notes/n_bbbb2222x"}),
        &composite,
    )?;
    eq!(
        w,
        "a partial reference stays a diff between the two engines",
        diff_paths(&diff_views(&old.view, &new.view)),
        [loc]
    );

    let (old, _) = norm(note(json!({"echo":"n_aaaa1111"})), &decl)?;
    let (new, _) = norm(json!({"id":"n_bbbb2222","echo":"n_bbbb2222"}), &decl)?;
    eq!(
        w,
        "the declared id binds in both engines",
        [&old.violations, &new.violations],
        json!([[], []])
    );
    eq!(
        w,
        "an UNRELATED undeclared field holding each engine's own bound id stays a diff with the raw values",
        diff_display(&diff_views(&old.view, &new.view)),
        json!([{"path":"response.body.echo","old":"n_aaaa1111","new":"n_bbbb2222","oldAbsent":false,"newAbsent":false}])
    );

    let bound = norm(note(json!({})), &decl)?.0.view;
    let literal = norm(json!({"id":"<bound:noteId>"}), &Value::Null)?.0.view;
    eq!(
        w,
        "a literal string <bound:noteId> in one view against a Bound in the other is a diff",
        diff_views(&bound, &literal).len(),
        1
    );
    eq!(
        w,
        "... in either direction",
        diff_views(&literal, &bound).len(),
        1
    );
    eq!(
        w,
        "equal literal strings are not a diff",
        diff_display(&diff_views(
            &literal,
            &norm(json!({"id":"<bound:noteId>"}), &Value::Null)?.0.view
        )),
        json!([])
    );
    checked(
        w,
        "isBound accepts only a normalized reference",
        !Data::from(json!("<bound:noteId>")).is_bound()
            && !Data::from(json!({"name":"noteId","template":VALUE_SLOT})).is_bound()
            && bound.get(NOTE_AT)?.is_bound(),
    )?;
    let other = norm(
        note(json!({})),
        &json!({"bind":{"other":{"at":NOTE_AT,"pattern":NOTE_PATTERN}}}),
    )?
    .0
    .view;
    eq!(
        w,
        "two references with different names are a diff",
        diff_views(&bound, &other).len(),
        1
    );
    let other = norm(
        note(json!({"loc":"/x/n_aaaa1111"})),
        &with_refs(
            &decl,
            json!([merged(base_ref.clone(), json!({"template":"/x/{value}"}))]),
        ),
    )?
    .0
    .view;
    let default = norm(
        note(json!({"loc":"n_aaaa1111"})),
        &with_refs(&decl, json!([base_ref])),
    )?
    .0
    .view;
    eq!(
        w,
        "two references to one name with different templates are a diff",
        diff_paths(&diff_views(&other, &default)),
        [loc]
    );
    let same = norm(json!({"id":"n_cccc3333"}), &decl)?.0.view;
    eq!(
        w,
        "two references with the same name and template are equal whatever the raw values",
        diff_display(&diff_views(&bound, &same)),
        json!([])
    );
    let display_twins = [bound.get(NOTE_AT)?, literal.get(NOTE_AT)?].map(|old| Applied {
        change: Difference {
            path: "p".into(),
            old: old.clone(),
            new: json!(1).into(),
            old_absent: false,
            new_absent: false,
        },
        step: String::new(),
        approved: None,
    });
    eq!(
        w,
        "the display deduplication never merges a Bound with a string that looks like its display text",
        summarize(&display_twins, 50).0.len(),
        2
    );

    let (r, _) = norm(note(json!({"other":"n_deadbeef"})), &decl)?;
    let other = r.view.get("response.body.other")?;
    checked(
        w,
        "a value that merely looks like an id (right pattern, not bound) is not replaced",
        !other.is_bound() && other.as_str() == Some("n_deadbeef"),
    )?;
    checked(
        w,
        "a bind at a path with [*] is refused",
        norm(
            note(json!({})),
            &json!({"bind":{"noteId":{"at":"response.body[*].id","pattern":NOTE_PATTERN}}}),
        )
        .is_err(),
    )?;
    checked(
        w,
        "a bind outside response and effects is refused",
        norm(
            note(json!({})),
            &json!({"bind":{"noteId":{"at":"other.id","pattern":NOTE_PATTERN}}}),
        )
        .is_err(),
    )?;
    checked(
        w,
        "a bind name outside the grammar is refused",
        norm(
            note(json!({})),
            &json!({"bind":{"Bad name":{"at":NOTE_AT,"pattern":NOTE_PATTERN}}}),
        )
        .is_err(),
    )?;
    eq!(
        w,
        "a step with no declaration changes and reports nothing",
        norm(note(json!({})), &Value::Null)?.0.violations,
        json!([])
    );
    Ok(())
}

fn substitute_text(text: &str, bound: &Value) -> io::Result<String> {
    let mut output = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let candidate = &rest[start + 2..];
        if let Some((name, tail)) = candidate
            .split_once("}}")
            .filter(|(name, _)| valid_name(name))
        {
            let value = bound
                .get(name)
                .and_then(Value::as_str)
                .ok_or_else(|| error(format!("name {name} is not bound")))?;
            output.push_str(value);
            rest = tail;
        } else {
            // Advance one brace so that overlapping openings can still be examined.
            output.push('{');
            rest = &rest[start + 1..];
        }
    }
    output.push_str(rest);
    Ok(output)
}

fn substitute_in(value: &mut Value, bound: &Value) -> io::Result<()> {
    match value {
        Value::String(text) => *text = substitute_text(text, bound)?,
        Value::Array(items) => {
            for item in items {
                substitute_in(item, bound)?;
            }
        }
        Value::Object(fields) => {
            for child in fields.values_mut() {
                substitute_in(child, bound)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn substitute(request: &Value, bound: &Value) -> io::Result<Value> {
    let mut output = request.clone();
    if let Some(Value::String(path)) = output.get_mut("path") {
        *path = substitute_text(path, bound)?;
    }
    if let Some(Value::Object(headers)) = output.get_mut("headers") {
        for value in headers.values_mut() {
            substitute_in(value, bound)?;
        }
    }
    if let Some(body) = output.get_mut("body") {
        substitute_in(body, bound)?;
    }
    Ok(output)
}

fn substitution(w: &mut World) -> io::Result<()> {
    let names = json!({"noteId":"n_1","other":"X"});
    let request = json!({
        "method":"POST",
        "path":"/notes/{{noteId}}/archive",
        "headers":{"x-note":"{{noteId}}","{{noteId}}":"key-kept"},
        "body":{"{{noteId}}":"key","list":["{{noteId}}",{"deep":"pre-{{noteId}}-{{other}}-post"}],"count":1},
    });
    let frozen = serde_json::to_vec(&request)?;
    let sub = substitute(&request, &names)?;
    eq!(w, "the path is replaced", sub["path"], "/notes/n_1/archive");
    eq!(
        w,
        "a header value is replaced",
        sub["headers"]["x-note"],
        "n_1"
    );
    eq!(
        w,
        "strings in nested body arrays and objects are replaced",
        sub["body"]["list"],
        json!(["n_1",{"deep":"pre-n_1-X-post"}])
    );
    let keys = |field: &str| {
        sub[field]
            .as_object()
            .into_iter()
            .flat_map(|object| object.keys())
            .collect::<Vec<_>>()
    };
    eq!(
        w,
        "keys are never replaced",
        [keys("headers"), keys("body")],
        json!([["x-note", "{{noteId}}"], ["{{noteId}}", "list", "count"]])
    );
    eq!(
        w,
        "other fields stay",
        json!([sub["method"], sub["body"]["count"]]),
        json!(["POST", 1])
    );
    checked(
        w,
        "the request is not mutated",
        serde_json::to_vec(&request)? == frozen && !std::ptr::eq(&request, &sub),
    )?;
    eq!(
        w,
        "a body that is itself a string is replaced",
        substitute(&json!({"path":"/x","body":"{{noteId}}"}), &names)?["body"],
        "n_1"
    );
    checked(
        w,
        "an unbound name in the path throws",
        substitute(&json!({"path":"/{{missing}}"}), &names).is_err(),
    )?;
    checked(
        w,
        "an unbound name in a header throws",
        substitute(&json!({"path":"/x","headers":{"h":"{{missing}}"}}), &names).is_err(),
    )?;
    checked(
        w,
        "an unbound name deep in the body throws",
        substitute(
            &json!({"path":"/x","body":{"a":[{"b":"{{missing}}"}]}}),
            &names,
        )
        .is_err(),
    )?;
    checked(
        w,
        "a name that only exists on Object.prototype is unbound",
        substitute(&json!({"path":"/{{toString}}"}), &json!({})).is_err(),
    )?;
    let invalid = "/{{ x }}/{{Bad}}/{{noteId/{{9a}}";
    eq!(
        w,
        "text that is not of the grammar is left alone",
        substitute(&json!({"path":invalid}), &names)?["path"],
        invalid
    );
    eq!(
        w,
        "the replaced text is not scanned again",
        substitute(&json!({"path":"/{{a}}"}), &json!({"a":"{{b}}","b":"X"}))?["path"],
        "/{{b}}"
    );
    let long = "a".repeat(31);
    let path = format!("/{{{{{long}}}}}");
    eq!(
        w,
        "a name longer than 30 characters is not of the grammar",
        substitute(&json!({"path":path}), &json!({(long):"X"}))?["path"],
        path
    );
    Ok(())
}

fn target_url(base: Option<&str>, path: Option<&str>) -> io::Result<String> {
    const PREFIX: &str = "http://127.0.0.1:";
    let port_text = base
        .and_then(|base| base.strip_prefix(PREFIX))
        .map(|port| port.strip_suffix('/').unwrap_or(port))
        .ok_or_else(|| error("the base must be a literal HTTP loopback origin"))?;
    let port = port_text
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0 && port.to_string() == port_text)
        .ok_or_else(|| error("the base requires a canonical port from 1 to 65535"))?;
    let path = path
        .filter(|path| path.starts_with('/') && !path.starts_with("//"))
        .ok_or_else(|| error("the path must start with one slash"))?;

    // HTTP URL parsing removes tabs and line breaks and treats backslashes in the
    // path as separators. Check for an authority after those transformations.
    let cleaned = path
        .trim_end_matches(|ch| ch <= ' ')
        .replace(['\r', '\n', '\t'], "");
    let (path, suffix) = cleaned.split_at(cleaned.find(['?', '#']).unwrap_or(cleaned.len()));
    let path = path.replace('\\', "/");
    if path.starts_with("//") {
        return Err(error("the request path introduces an authority"));
    }
    let mut segments = Vec::new();
    let mut parts = path[1..].split('/').peekable();
    while let Some(part) = parts.next() {
        let decoded_dots = part.replace("%2e", ".").replace("%2E", ".");
        match decoded_dots.as_str() {
            ".." => {
                segments.pop();
                if parts.peek().is_none() {
                    segments.push("");
                }
            }
            "." if parts.peek().is_none() => segments.push(""),
            "." => {}
            _ => segments.push(part),
        }
    }
    let origin = if port == 80 {
        "http://127.0.0.1".to_owned()
    } else {
        format!("{PREFIX}{port}")
    };
    Ok(format!("{origin}/{}{suffix}", segments.join("/")))
}

fn target_urls(w: &mut World) -> io::Result<()> {
    let (scheme, authority) = ("http", "127.0.0.1:4010");
    let base = format!("{scheme}://{authority}");
    let base = base.as_str();
    eq!(
        w,
        "a loopback base and a path give exactly the loopback URL",
        target_url(Some(base), Some("/notes/n_1?x=1"))?,
        "http://127.0.0.1:4010/notes/n_1?x=1"
    );
    eq!(
        w,
        "a trailing slash on the base is allowed",
        target_url(Some("http://127.0.0.1:4010/"), Some("/a/b"))?,
        "http://127.0.0.1:4010/a/b"
    );
    eq!(
        w,
        "port 65535 is allowed",
        target_url(Some("http://127.0.0.1:65535"), Some("/"))?,
        "http://127.0.0.1:65535/"
    );
    eq!(
        w,
        "port 1 is allowed",
        target_url(Some("http://127.0.0.1:1"), Some("/x#f"))?,
        "http://127.0.0.1:1/x#f"
    );
    for path in [
        "//example.invalid/x",
        r"/\example.invalid/x",
        "http://example.invalid/",
        "",
        "notes",
        "/\t/example.invalid/x",
        "///example.invalid",
        r"\\example.invalid\x",
    ] {
        checked(
            w,
            &format!("targetUrl refuses the path {}", json!(path)),
            target_url(Some(base), Some(path)).is_err(),
        )?;
    }
    checked(
        w,
        "targetUrl refuses a path that is not text",
        target_url(Some(base), None).is_err() && target_url(Some(base), json!(5).as_str()).is_err(),
    )?;
    let fixture_username = "user";
    let base_with_userinfo = format!("{scheme}://{fixture_username}@{authority}");
    for base in [
        Some("http://example.invalid:80"),
        Some("http://localhost:4010"),
        Some("https://127.0.0.1:4010"),
        Some("http://127.0.0.1"),
        Some("http://127.0.0.1:0"),
        Some("http://127.0.0.1:65536"),
        Some("http://127.0.0.1:04010"),
        Some("http://127.0.0.1:4010/x"),
        Some("http://127.0.0.1:4010?x=1"),
        Some("http://127.0.0.1:4010#f"),
        Some(base_with_userinfo.as_str()),
        Some(concat!("http://127.0.0.1:4010", "@", "example.invalid")),
        Some("http://[::1]:4010"),
        Some("http://0.0.0.0:4010"),
        Some("http://127.0.0.2:4010"),
        Some(" http://127.0.0.1:4010"),
        Some("HTTP://127.0.0.1:4010"),
        Some(""),
        None,
    ] {
        let label = base.map_or_else(|| "undefined".into(), |base| json!(base).to_string());
        checked(
            w,
            &format!("targetUrl refuses the base {label}"),
            target_url(base, Some("/x")).is_err(),
        )?;
    }
    Ok(())
}

type Node = usize;
const MALFORMED: &str = "effects malformed";

#[derive(Clone, Copy)]
enum Prototype {
    Ordinary,
    Null,
    Date,
    Map,
    Job,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum EffectKey {
    Text(String),
    Symbol(String),
}

enum EffectValue {
    Object(Prototype, BTreeMap<EffectKey, Node>),
    Array(Vec<Option<Node>>),
    Scalar,
    Number(f64),
    Undefined,
    Function,
    BigInt,
    Symbol,
    Reference,
}

// An arena represents shared objects, cycles, sparse arrays and the deep chain
// without recursive traversal or destruction.
#[derive(Default)]
struct EffectGraph(Vec<EffectValue>);

impl EffectGraph {
    fn add(&mut self, value: EffectValue) -> Node {
        let node = self.0.len();
        self.0.push(value);
        node
    }

    fn add_json(&mut self, value: &Value) -> Node {
        let value = match value {
            Value::Object(fields) => EffectValue::Object(
                Prototype::Ordinary,
                fields
                    .iter()
                    .map(|(key, child)| (EffectKey::Text(key.clone()), self.add_json(child)))
                    .collect(),
            ),
            Value::Array(items) => EffectValue::Array(
                items
                    .iter()
                    .map(|child| Some(self.add_json(child)))
                    .collect(),
            ),
            Value::Number(number) => EffectValue::Number(number.as_f64().unwrap_or(f64::NAN)),
            _ => EffectValue::Scalar,
        };
        self.add(value)
    }

    fn field(&self, node: Node, key: &str) -> io::Result<Node> {
        match self.0.get(node) {
            Some(EffectValue::Object(_, fields)) => {
                fields.get(&EffectKey::Text(key.into())).copied()
            }
            _ => None,
        }
        .ok_or_else(|| error(format!("missing effect field {key}")))
    }

    fn set(&mut self, node: Node, key: EffectKey, child: Node) -> io::Result<()> {
        let Some(EffectValue::Object(_, fields)) = self.0.get_mut(node) else {
            return Err(error("effect fixture expected an object"));
        };
        fields.insert(key, child);
        Ok(())
    }

    fn index(&self, node: Node, index: usize) -> io::Result<Node> {
        match self.0.get(node) {
            Some(EffectValue::Array(items)) => items.get(index).copied().flatten(),
            _ => None,
        }
        .ok_or_else(|| error(format!("missing effect array index {index}")))
    }

    fn object(&self, node: Node) -> Option<&BTreeMap<EffectKey, Node>> {
        match self.0.get(node)? {
            EffectValue::Object(Prototype::Ordinary | Prototype::Null, fields) => Some(fields),
            _ => None,
        }
    }

    fn objects_in_array(&self, node: Node, min_len: usize) -> bool {
        let Some(EffectValue::Array(items)) = self.0.get(node) else {
            return false;
        };
        items.len() >= min_len
            && items
                .iter()
                .all(|item| item.is_some_and(|item| self.object(item).is_some()))
    }

    fn is_json(&self, root: Node) -> bool {
        #[derive(Clone, Copy)]
        enum Visit {
            Unseen,
            Active,
            Done,
        }
        let mut visits = vec![Visit::Unseen; self.0.len()];
        let mut pending = vec![(root, false)];
        while let Some((node, leave)) = pending.pop() {
            if leave {
                visits[node] = Visit::Done;
                continue;
            }
            match visits[node] {
                Visit::Done => continue,
                Visit::Active => return false,
                Visit::Unseen => {}
            }
            visits[node] = Visit::Active;
            pending.push((node, true));
            match &self.0[node] {
                EffectValue::Object(Prototype::Ordinary | Prototype::Null, fields) => {
                    for (key, child) in fields {
                        if matches!(key, EffectKey::Symbol(_)) {
                            return false;
                        }
                        pending.push((*child, false));
                    }
                }
                EffectValue::Array(items) => {
                    for item in items {
                        let Some(child) = item else { return false };
                        pending.push((*child, false));
                    }
                }
                EffectValue::Scalar => {}
                EffectValue::Number(n) if n.is_finite() => {}
                _ => return false,
            }
        }
        true
    }

    fn well_formed(&self, root: Node, seen_calls: f64) -> Option<()> {
        let fields = self.object(root)?;
        if fields
            .keys()
            .filter(|key| matches!(key, EffectKey::Text(_)))
            .count()
            != 3
        {
            return None;
        }
        let rows = self.object(self.field(root, "rows").ok()?)?;
        if !rows.values().all(|&table| self.objects_in_array(table, 0)) {
            return None;
        }
        let calls = self.field(root, "calls").ok()?;
        let jobs = self.field(root, "jobs").ok()?;
        (seen_calls.is_finite()
            && seen_calls >= 0.0
            && seen_calls.fract() == 0.0
            && self.objects_in_array(calls, seen_calls as usize)
            && self.objects_in_array(jobs, 0)
            && self.is_json(root))
        .then_some(())
    }

    fn validate(&self, root: Node, seen_calls: f64) -> Option<&'static str> {
        self.well_formed(root, seen_calls)
            .is_none()
            .then_some(MALFORMED)
    }
}

fn good_effects() -> Value {
    json!({"rows":{"notes":[{"id":"a","tags":["x",{"deep":[1,null,true]}]}],"empty":[]},"calls":[{"method":"POST"}],"jobs":[{"kind":"index"}]})
}

fn effect_fixture() -> (EffectGraph, Node) {
    let mut graph = EffectGraph::default();
    let root = graph.add_json(&good_effects());
    (graph, root)
}

fn validate_json_effects(value: Value, seen: f64) -> Option<&'static str> {
    let mut graph = EffectGraph::default();
    let root = graph.add_json(&value);
    graph.validate(root, seen)
}

fn effects(w: &mut World) -> io::Result<()> {
    eq!(
        w,
        "a good projection gives null",
        validate_json_effects(good_effects(), 0.0),
        Value::Null
    );
    eq!(
        w,
        "calls with exactly seenCalls entries are fine",
        validate_json_effects(good_effects(), 1.0),
        Value::Null
    );
    eq!(
        w,
        "an empty projection is well formed",
        validate_json_effects(json!({"rows":{},"calls":[],"jobs":[]}), 0.0),
        Value::Null
    );
    let mut graph = EffectGraph::default();
    let root = graph.add_json(&json!({"rows":{"t":[{"a":1}]},"calls":[],"jobs":[]}));
    let table = graph.field(graph.field(root, "rows")?, "t")?;
    let row = graph.index(table, 0)?;
    let EffectValue::Object(prototype, _) = &mut graph.0[row] else {
        return Err(error("effect fixture expected an object row"));
    };
    *prototype = Prototype::Null;
    eq!(
        w,
        "an object without a prototype is a plain object",
        graph.validate(root, 0.0),
        Value::Null
    );

    let mut graph = EffectGraph::default();
    let root = graph.add_json(&json!({"rows":{"t":[{}]},"calls":[],"jobs":[]}));
    let row = graph.index(graph.field(graph.field(root, "rows")?, "t")?, 0)?;
    let shared = graph.add_json(&json!({"v":1}));
    graph.set(row, EffectKey::Text("a".into()), shared)?;
    graph.set(row, EffectKey::Text("b".into()), shared)?;
    eq!(
        w,
        "a value reached twice (not a cycle) is well formed",
        graph.validate(root, 0.0),
        Value::Null
    );

    let malformed = |w: &mut World, label: &str, result| {
        equal(
            w,
            &format!("malformed: {label}"),
            json!(result),
            json!(MALFORMED),
        )
    };
    for (label, patch, seen) in [
        ("rows of { notes: 5 }", json!({"rows":{"notes":5}}), 0.0),
        ("rows of { notes: [1] }", json!({"rows":{"notes":[1]}}), 0.0),
        (
            "rows of { notes: [[]] }",
            json!({"rows":{"notes":[[]]}}),
            0.0,
        ),
        (
            "rows of { notes: [null] }",
            json!({"rows":{"notes":[null]}}),
            0.0,
        ),
        ("rows an array", json!({"rows":[]}), 0.0),
        ("rows null", json!({"rows":null}), 0.0),
        ("calls not an array", json!({"calls":{}}), 0.0),
        ("calls shorter than seenCalls", json!({"calls":[]}), 1.0),
        ("calls with a non-object element", json!({"calls":[1]}), 0.0),
        ("calls with an array element", json!({"calls":[[]]}), 0.0),
        ("jobs an object", json!({"jobs":{}}), 0.0),
        ("jobs with a non-object element", json!({"jobs":["x"]}), 0.0),
        ("an extra key", json!({"extra":[]}), 0.0),
    ] {
        malformed(
            w,
            label,
            validate_json_effects(merged(good_effects(), patch), seen),
        )?;
    }
    for (label, value) in [
        ("a missing key (jobs)", json!({"rows":{},"calls":[]})),
        ("a missing key (rows)", json!({"calls":[],"jobs":[]})),
    ] {
        malformed(w, label, validate_json_effects(value, 0.0))?;
    }
    for (label, section, key, value) in [
        ("an undefined value", "rows", "id", EffectValue::Undefined),
        ("NaN", "rows", "id", EffectValue::Number(f64::NAN)),
        ("Infinity", "jobs", "n", EffectValue::Number(f64::INFINITY)),
        ("a function", "rows", "id", EffectValue::Function),
        ("a bigint", "rows", "id", EffectValue::BigInt),
        ("a symbol", "rows", "id", EffectValue::Symbol),
        (
            "a Date row",
            "rows",
            "",
            EffectValue::Object(Prototype::Date, BTreeMap::new()),
        ),
        (
            "a Map value",
            "jobs",
            "m",
            EffectValue::Object(Prototype::Map, BTreeMap::new()),
        ),
        (
            "a class instance",
            "jobs",
            "",
            EffectValue::Object(Prototype::Job, BTreeMap::new()),
        ),
    ] {
        let mut graph = EffectGraph::default();
        let patch = if section == "rows" {
            json!({"rows":{"notes":[{}]}})
        } else {
            json!({"jobs":[{}]})
        };
        let root = graph.add_json(&merged(good_effects(), patch));
        let parent = graph.field(root, section)?;
        let array = if section == "rows" {
            graph.field(parent, "notes")?
        } else {
            parent
        };
        let item = graph.index(array, 0)?;
        if key.is_empty() {
            graph.0[item] = value;
        } else {
            let item_value = graph.add(value);
            graph.set(item, EffectKey::Text(key.into()), item_value)?;
        }
        malformed(w, label, graph.validate(root, 0.0))?;
    }
    let mut graph = EffectGraph::default();
    let root = graph.add_json(&merged(good_effects(), json!({"rows":{"notes":[{}]}})));
    let row = graph.index(graph.field(graph.field(root, "rows")?, "notes")?, 0)?;
    let one = graph.add(EffectValue::Number(1.0));
    let three = graph.add(EffectValue::Number(3.0));
    let sparse = graph.add(EffectValue::Array(vec![Some(one), None, Some(three)]));
    graph.set(row, EffectKey::Text("tags".into()), sparse)?;
    malformed(w, "a hole in an array", graph.validate(root, 0.0))?;
    let mut graph = EffectGraph::default();
    let root = graph.add_json(&merged(good_effects(), json!({"jobs":[{}]})));
    let job = graph.index(graph.field(root, "jobs")?, 0)?;
    let one = graph.add(EffectValue::Number(1.0));
    graph.set(job, EffectKey::Symbol("k".into()), one)?;
    malformed(w, "a symbol key", graph.validate(root, 0.0))?;
    malformed(
        w,
        "a non-integer seenCalls",
        validate_json_effects(good_effects(), 0.5),
    )?;
    malformed(
        w,
        "a negative seenCalls",
        validate_json_effects(good_effects(), -1.0),
    )?;
    malformed(w, "a null effects", validate_json_effects(Value::Null, 0.0))?;
    malformed(w, "an array effects", validate_json_effects(json!([]), 0.0))?;
    malformed(w, "a text effects", validate_json_effects(json!("x"), 0.0))?;

    let mut graph = EffectGraph::default();
    let root = graph.add_json(&merged(
        good_effects(),
        json!({"rows":{"notes":[{"id":"c"}]}}),
    ));
    let row = graph.index(graph.field(graph.field(root, "rows")?, "notes")?, 0)?;
    graph.set(row, EffectKey::Text("self".into()), row)?;
    malformed(w, "a cycle in a row", graph.validate(root, 0.0))?;
    let mut graph = EffectGraph::default();
    let root = graph.add_json(&merged(good_effects(), json!({"jobs":[{"x":[]}]})));
    let job = graph.index(graph.field(root, "jobs")?, 0)?;
    let list = graph.field(job, "x")?;
    graph.0[list] = EffectValue::Array(vec![Some(job)]);
    malformed(
        w,
        "a cycle through an array in a job",
        graph.validate(root, 0.0),
    )?;
    let (mut graph, root) = effect_fixture();
    let row = graph.index(graph.field(graph.field(root, "rows")?, "notes")?, 0)?;
    graph.set(row, EffectKey::Text("back".into()), root)?;
    malformed(
        w,
        "a cycle back to the projection",
        graph.validate(root, 0.0),
    )?;

    let mut graph = EffectGraph::default();
    let root = graph.add_json(&json!({"rows":{"t":[{}]},"calls":[],"jobs":[]}));
    let mut tail = graph.index(graph.field(graph.field(root, "rows")?, "t")?, 0)?;
    for _ in 0..200_000 {
        let next = graph.add(EffectValue::Object(Prototype::Ordinary, BTreeMap::new()));
        graph.set(tail, EffectKey::Text("n".into()), next)?;
        tail = next;
    }
    let deep = std::panic::catch_unwind(|| graph.validate(root, 0.0));
    checked(
        w,
        "a very deep value does not throw out of validateEffects",
        matches!(deep, Ok(None | Some(MALFORMED))),
    )?;

    let bad_both = json!({"rows":{"notes":[1]},"calls":[],"jobs":[]});
    eq!(
        w,
        "the same malformed projection from both engines gives no diff",
        diff_display(&diffs(bad_both.clone(), bad_both.clone())),
        json!([])
    );
    eq!(
        w,
        "but it is still malformed for each engine, so a runner can not count it as equal",
        [
            validate_json_effects(bad_both.clone(), 0.0),
            validate_json_effects(bad_both, 0.0)
        ],
        [MALFORMED, MALFORMED]
    );
    let normalized = normalize(
        &body(json!({"id":"n_aaaa1111"})),
        &note_decl(),
        &mut Bindings::default(),
    )?;
    let mut graph = EffectGraph::default();
    let root = graph.add_json(&json!({"rows":{"notes":[{}]},"calls":[],"jobs":[]}));
    let row = graph.index(graph.field(graph.field(root, "rows")?, "notes")?, 0)?;
    let id = normalized.view.get(NOTE_AT)?;
    let bound = if id.is_bound() {
        graph.add(EffectValue::Reference)
    } else {
        graph.add_json(&id.display())
    };
    graph.set(row, EffectKey::Text("id".into()), bound)?;
    checked(
        w,
        "a normalized reference is not JSON data: a projection must be validated before normalizing",
        graph.validate(root, 0.0) == Some(MALFORMED),
    )
}
