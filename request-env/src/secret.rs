use crate::{Fault, Finding, Kind, Secret};
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

pub(super) struct Proof {
    pub(super) kind: Secret,
    pub(super) line: usize,
    position: usize,
    column: usize,
    keys: [RandomState; 2],
    hashes: [u64; 2],
}

struct Candidate<'a> {
    kind: Secret,
    place: &'a str,
    position: usize,
    title: bool,
    line: usize,
    column: usize,
    value: &'a [u8],
}

impl Candidate<'_> {
    fn hashes(&self, keys: &[RandomState; 2]) -> [u64; 2] {
        let data = (
            std::mem::discriminant(&self.kind),
            self.place,
            self.position,
            self.title,
            self.line,
            self.column,
            self.value,
        );
        keys.each_ref().map(|key| key.hash_one(data))
    }

    fn allowed(&self, finding: &Finding) -> bool {
        let proof = &finding.proof;
        proof.kind == self.kind
            && proof.position == self.position
            && proof.line == self.line
            && proof.column == self.column
            && proof.hashes == self.hashes(&proof.keys)
    }

    fn refusal(&self) -> Fault {
        let keys = [RandomState::new(), RandomState::new()];
        let proof = Proof {
            kind: self.kind,
            line: self.line,
            position: self.position,
            column: self.column,
            hashes: self.hashes(&keys),
            keys,
        };
        let mut fault = Fault::new(
            Kind::Secret(self.kind),
            self.place,
            "The source contains a possible secret.",
            "Remove the secret or approve this exact false alarm.",
        );
        fault.finding = Some(Finding {
            proof: Box::new(proof),
        });
        fault
    }
}

pub(super) fn check(
    source: &str,
    place: &str,
    position: usize,
    title: bool,
    allow: &[Finding],
) -> Result<(), Fault> {
    for (number, line) in source.split('\n').enumerate() {
        let mut scanner = Scanner::default();
        let bytes = line.as_bytes();
        // Every recognized secret has a delimiter or a fixed key starting with A.
        if !bytes
            .iter()
            .any(|b| matches!(b, b'-' | b'_' | b':' | b'=' | b'.' | b'A'))
        {
            continue;
        }
        let mut column = 0;
        while let Some(rest) = bytes.get(column..).filter(|rest| !rest.is_empty()) {
            let previous = column.checked_sub(1).and_then(|i| bytes.get(i)).copied();
            if let Some((kind, value)) = scanner.detect(rest, previous, column) {
                let candidate = Candidate {
                    kind,
                    place,
                    position,
                    title,
                    line: number.saturating_add(1),
                    column,
                    value,
                };
                if !allow.iter().any(|finding| candidate.allowed(finding)) {
                    return Err(candidate.refusal());
                }
                column = column.saturating_add(value.len());
            } else {
                column = column.saturating_add(1);
            }
        }
    }
    Ok(())
}

fn alphabet(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn identifier(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn scheme(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-')
}

fn run(bytes: &[u8], accepts: fn(u8) -> bool) -> usize {
    bytes.iter().take_while(|&&byte| accepts(byte)).count()
}

fn meaningful(value: &[u8]) -> bool {
    for word in [
        b"example".as_slice(),
        b"changeme",
        b"xxxx",
        b"<token>",
        b"${VAR}",
    ] {
        if value.len().is_multiple_of(word.len())
            && value
                .chunks(word.len())
                .all(|chunk| chunk.eq_ignore_ascii_case(word))
        {
            return false;
        }
    }
    let mut distinct = Vec::new();
    for &byte in value {
        if !distinct.contains(&byte) {
            distinct.push(byte);
            if distinct.len() == 6 {
                return true;
            }
        }
    }
    false
}

fn prefixed(bytes: &[u8]) -> Option<(Secret, usize)> {
    for (prefix, kind) in [
        (b"sk-ant-".as_slice(), Secret::Anthropic),
        (b"sk-", Secret::OpenAi),
        (b"ghp_", Secret::GitHub),
        (b"gho_", Secret::GitHub),
        (b"ghs_", Secret::GitHub),
        (b"ghu_", Secret::GitHub),
        (b"github_pat_", Secret::GitHub),
        (b"glpat-", Secret::GitLab),
    ] {
        if bytes.starts_with(prefix) {
            return Some((kind, prefix.len()));
        }
    }
    if bytes.starts_with(b"xox")
        && bytes.get(3).is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(4) == Some(&b'-')
    {
        return Some((Secret::Slack, 5));
    }
    None
}

fn exact(bytes: &[u8], prefix: usize, length: usize, accepts: fn(u8) -> bool) -> Option<&[u8]> {
    let end = prefix.checked_add(length)?;
    let tail = bytes.get(prefix..end)?;
    if bytes.get(end).copied().is_some_and(accepts)
        || !tail.iter().copied().all(accepts)
        || !meaningful(tail)
    {
        return None;
    }
    bytes.get(..end)
}

fn fixed_key(bytes: &[u8], previous: Option<u8>) -> Option<(Secret, &[u8])> {
    if bytes.starts_with(b"AKIA") || bytes.starts_with(b"ASIA") {
        let key = exact(bytes, 4, 16, |b| {
            b.is_ascii_uppercase() || b.is_ascii_digit()
        })?;
        return Some((Secret::Aws, key));
    }
    if bytes.starts_with(b"AIza") {
        return Some((Secret::Google, exact(bytes, 4, 35, alphabet)?));
    }
    if bytes.first()?.is_ascii_digit() && !previous.is_some_and(|b| b.is_ascii_digit()) {
        let digits = run(bytes, |b| b.is_ascii_digit());
        if (6..=12).contains(&digits) && bytes.get(digits) == Some(&b':') {
            let key = exact(bytes, digits.checked_add(1)?, 35, alphabet)?;
            return Some((Secret::Telegram, key));
        }
    }
    None
}

fn pem(bytes: &[u8]) -> Option<&[u8]> {
    let rest = bytes.strip_prefix(b"-----BEGIN ")?;
    let suffix = b"PRIVATE KEY-----";
    let rest = if rest.starts_with(suffix) {
        rest
    } else {
        let length = run(rest, |b| b.is_ascii_alphanumeric() || b == b'-');
        if length == 0 {
            return None;
        }
        rest.get(length..)?.strip_prefix(b" ")?
    };
    let after = rest.strip_prefix(suffix)?;
    bytes.get(..bytes.len().checked_sub(after.len())?)
}

fn assignment(bytes: &[u8], previous: Option<u8>) -> Option<&[u8]> {
    if previous.is_some_and(identifier) {
        return None;
    }
    let name = [b"password".as_slice(), b"secret", b"token", b"api_key"]
        .into_iter()
        .find(|name| {
            bytes
                .get(..name.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(name))
        })?;
    let space = |b| matches!(b, b' ' | b'\t');
    let rest = bytes.get(name.len()..)?;
    let rest = rest.get(run(rest, space)..)?.strip_prefix(b"=")?;
    let rest = rest.get(run(rest, space)..)?;
    let (&quote, rest) = rest.split_first()?;
    if !matches!(quote, b'\'' | b'"') {
        return None;
    }
    let end = rest.iter().position(|&b| b == quote)?;
    let value = rest.get(..end)?;
    if value.len() < 16 || !meaningful(value) {
        return None;
    }
    let mut classes = 0_u8;
    for &byte in value {
        classes |= match byte {
            b'a'..=b'z' | b'A'..=b'Z' => 1,
            b'0'..=b'9' => 2,
            _ => 4,
        };
    }
    if classes.count_ones() < 2 {
        return None;
    }
    let after = rest.get(end.checked_add(1)?..)?;
    bytes.get(..bytes.len().checked_sub(after.len())?)
}

#[derive(Default)]
struct Scanner {
    prefix_end: usize,
    jwt_end: usize,
    scheme_end: usize,
    address_end: usize,
}

impl Scanner {
    fn detect<'a>(
        &mut self,
        bytes: &'a [u8],
        previous: Option<u8>,
        column: usize,
    ) -> Option<(Secret, &'a [u8])> {
        if let Some(value) = pem(bytes) {
            return Some((Secret::Pem, value));
        }
        if column >= self.prefix_end {
            if let Some((kind, prefix)) = prefixed(bytes) {
                let tail = bytes.get(prefix..)?;
                let length = run(tail, alphabet);
                let end = prefix.checked_add(length)?;
                // A shorter suffix cannot restore missing diversity or length.
                self.prefix_end = column.saturating_add(end);
                let tail = tail.get(..length)?;
                // Inside a word, as in disk-raw-components, only a tail like that of a real key counts.
                let word = previous.is_some_and(|b| b.is_ascii_alphanumeric())
                    && !(tail.iter().any(u8::is_ascii_digit)
                        && tail.iter().any(u8::is_ascii_uppercase));
                if length >= 16 && !word && meaningful(tail) {
                    return Some((kind, bytes.get(..end)?));
                }
            }
        }
        if let Some(found) = fixed_key(bytes, previous) {
            return Some(found);
        }
        if column >= self.jwt_end && bytes.starts_with(b"eyJ") {
            let first = run(bytes, alphabet);
            self.jwt_end = column.saturating_add(first);
            if let Some(value) = jwt(bytes, first) {
                return Some((Secret::Jwt, value));
            }
        }
        if column >= self.scheme_end && bytes.first()?.is_ascii_alphabetic() {
            if let Some(value) = self.credentials(bytes, column) {
                return Some((Secret::Credentials, value));
            }
        }
        assignment(bytes, previous).map(|value| (Secret::Assignment, value))
    }

    fn credentials<'a>(&mut self, bytes: &'a [u8], column: usize) -> Option<&'a [u8]> {
        let length = run(bytes, scheme);
        self.scheme_end = column.saturating_add(length);
        let rest = bytes.get(length..)?.strip_prefix(b"://")?;
        let offset = bytes.len().checked_sub(rest.len())?;
        let start = column.checked_add(offset)?;

        // Nested schemes share the next address terminator.
        if self.address_end < start {
            let distance = rest
                .iter()
                .position(|b| *b == b'@' || b.is_ascii_whitespace())
                .unwrap_or(rest.len());
            self.address_end = start.saturating_add(distance);
        }
        let end = self.address_end.checked_sub(start)?;
        if rest.get(end) != Some(&b'@') {
            return None;
        }
        let address = rest.get(..end)?;
        let separator = address.iter().position(|&b| b == b':')?;
        if separator == 0 || separator.checked_add(1)? >= end {
            return None;
        }
        bytes.get(..offset.checked_add(end)?.checked_add(1)?)
    }
}

fn jwt(bytes: &[u8], first: usize) -> Option<&[u8]> {
    if first < 8 {
        return None;
    }
    let second = bytes.get(first..)?.strip_prefix(b".")?;
    let length = run(second, alphabet);
    if length < 8 {
        return None;
    }
    let third = second.get(length..)?.strip_prefix(b".")?;
    let length = run(third, alphabet);
    if length < 8 {
        return None;
    }
    let after = third.get(length..)?;
    bytes.get(..bytes.len().checked_sub(after.len())?)
}
