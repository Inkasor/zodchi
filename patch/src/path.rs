use crate::{Error, Kind, Result};
use std::collections::BTreeSet;
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelPath {
    raw: String,
    key: String,
}

impl RelPath {
    pub fn parse(raw: &str) -> Result<Self> {
        let invalid = |reason: &str| Error {
            kind: Kind::Path,
            path: Some(raw.to_owned()),
            reason: reason.to_owned(),
            next: "use a safe relative path with slash-separated components".to_owned(),
        };
        if raw.encode_utf16().take(241).count() > 240 {
            return Err(invalid("the path exceeds 240 UTF-16 units"));
        }
        if raw.starts_with('-') {
            return Err(invalid("the path starts with a dash"));
        }
        if raw.chars().any(forbidden) {
            return Err(invalid("the path contains a forbidden character"));
        }
        for part in raw.split('/') {
            if matches!(part, "" | "." | "..") {
                return Err(invalid("the path contains an empty or relative component"));
            }
            if part.starts_with(' ') || part.ends_with([' ', '.']) {
                return Err(invalid("a component has an unsafe edge space or dot"));
            }
            if reserved(part) {
                return Err(invalid("the path contains a reserved name"));
            }
        }
        Ok(Self {
            raw: raw.to_owned(),
            key: raw.to_lowercase().nfc().collect(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.raw
    }

    pub fn key(&self) -> &str {
        &self.key
    }
}

/// Whether any slash component names a sensitive file, ignoring ASCII case.
pub fn closed(path: &str) -> bool {
    path.split('/').any(|part| {
        let part = part.to_ascii_lowercase();
        matches!(part.as_str(), ".env" | "id_rsa" | "id_ed25519")
            || part.starts_with(".env.")
            || part.ends_with(".key")
            || part.ends_with(".pem")
    })
}

fn forbidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\\' | ':'
                | '*'
                | '?'
                | '"'
                | '<'
                | '>'
                | '|'
                | '\u{ad}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
        )
}

fn reserved(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    if lower == ".git"
        || lower
            .strip_prefix("git~")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    let stem = lower
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    if matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") {
        return true;
    }
    let suffix = stem
        .strip_prefix("com")
        .or_else(|| stem.strip_prefix("lpt"));
    suffix.is_some_and(|s| {
        matches!(s, "¹" | "²" | "³") || (s.len() == 1 && s.bytes().all(|b| b.is_ascii_digit()))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    modify: BTreeSet<RelPath>,
    create: BTreeSet<RelPath>,
    protected: BTreeSet<String>,
    keys: BTreeSet<String>,
}

impl Scope {
    /// A test approved separately grants the author no write access.
    pub fn tests_only(protected: &[RelPath]) -> Self {
        Self {
            modify: BTreeSet::new(),
            create: BTreeSet::new(),
            protected: protected.iter().map(|p| p.key().to_owned()).collect(),
            keys: BTreeSet::new(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
    pub fn new(modify: &[RelPath], create: &[RelPath], protected: &[RelPath]) -> Result<Self> {
        if modify.is_empty() && create.is_empty() {
            return Err(Error::new(
                Kind::Scope,
                None,
                "no files are permitted",
                "specify at least one file to modify or create",
            ));
        }
        let protected: BTreeSet<_> = protected.iter().map(|p| p.key().to_owned()).collect();
        let mut keys = BTreeSet::new();
        for path in modify.iter().chain(create) {
            if protected.contains(path.key()) {
                return Err(Error::protected(path));
            }
            if !keys.insert(path.key().to_owned()) {
                return Err(Error::at(
                    Kind::Scope,
                    path,
                    "two permitted paths have the same normalized key",
                    "keep only one spelling of each file",
                ));
            }
        }
        // Check every ancestor, not just neighboring entries in lexical order.
        for path in modify.iter().chain(create) {
            let key = path.key();
            if key
                .match_indices('/')
                .any(|(i, _)| key.get(..i).is_some_and(|dir| keys.contains(dir)))
            {
                return Err(Error::at(
                    Kind::Scope,
                    path,
                    "a permitted file is also used as a directory",
                    "choose paths without file and directory conflicts",
                ));
            }
        }
        Ok(Self {
            modify: modify.iter().cloned().collect(),
            create: create.iter().cloned().collect(),
            protected,
            keys,
        })
    }

    pub(crate) fn permits(&self, path: &RelPath, create: bool, touched: bool) -> Result<()> {
        if self.protected.contains(path.key()) {
            return Err(Error::protected(path));
        }
        if create && self.modify.contains(path) {
            return Err(Error::at(
                Kind::Exists,
                path,
                "the file already exists",
                "quote the old text that the new one replaces",
            ));
        }
        let allowed = if create {
            self.create.contains(path)
        } else {
            self.modify.contains(path) || (touched && self.create.contains(path))
        };
        if allowed {
            Ok(())
        } else {
            Err(Error::outside(path))
        }
    }

    pub(crate) fn author_key(&self, path: &RelPath) -> bool {
        self.keys.contains(path.key())
    }
}
