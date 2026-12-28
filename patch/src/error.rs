use crate::RelPath;
use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Path,
    Scope,
    Protected,
    Exists,
    Missing,
    NotFound,
    Ambiguous,
    Text,
    Empty,
    Stale,
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub kind: Kind,
    pub path: Option<String>,
    pub reason: String,
    pub next: String,
}

impl Error {
    pub fn new(
        kind: Kind,
        path: Option<&RelPath>,
        reason: impl Into<String>,
        next: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            path: path.map(|p| p.as_str().to_owned()),
            reason: reason.into(),
            next: next.into(),
        }
    }

    pub(crate) fn at(kind: Kind, path: &RelPath, reason: &str, next: &str) -> Self {
        Self::new(kind, Some(path), reason, next)
    }

    pub(crate) fn protected(path: &RelPath) -> Self {
        Self::at(
            Kind::Protected,
            path,
            "the file is protected",
            "choose a file outside the protected set",
        )
    }

    pub(crate) fn outside(path: &RelPath) -> Self {
        Self::at(
            Kind::Scope,
            path,
            "the operation is outside the permitted scope",
            "check the exact path and the allowed operation",
        )
    }

    pub(crate) fn exists(path: &RelPath) -> Self {
        Self::at(
            Kind::Exists,
            path,
            "the file already exists",
            "choose an unused path or request permission to modify it",
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(path) = &self.path {
            write!(f, "{path}: ")?;
        }
        write!(f, "{}; next: {}", self.reason, self.next)
    }
}

impl std::error::Error for Error {}
