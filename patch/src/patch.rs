use crate::draft::File;
use crate::text::check_size;
use crate::{Error, Kind, RelPath, Result};
use sha2::{Digest as ShaDigest, Sha256};
use std::collections::BTreeMap;
use std::fmt;

pub(crate) type GitFilter<'a> = dyn Fn(&RelPath, &[u8]) -> Result<Vec<u8>> + 'a;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Digest([u8; 32]);

impl Digest {
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Regular,
    Executable,
}

impl Mode {
    fn tag(self) -> u8 {
        match self {
            Self::Regular => 0,
            Self::Executable => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    bytes: Option<Vec<u8>>,
    mode: Mode,
}

impl Base {
    pub fn file(bytes: Vec<u8>, mode: Mode) -> Self {
        Self {
            bytes: Some(bytes),
            mode,
        }
    }

    pub fn absent() -> Self {
        Self {
            bytes: None,
            mode: Mode::Regular,
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        self.bytes.as_deref()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    Author,
    ApprovedTest(Digest),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    path: RelPath,
    base: Base,
    working: Option<Base>,
    work: Option<Vec<u8>>,
    git: Option<Vec<u8>>,
    origin: Origin,
}

impl Change {
    pub fn path(&self) -> &RelPath {
        &self.path
    }

    pub fn base(&self) -> &Base {
        &self.base
    }

    pub fn from_working_tree(&self) -> bool {
        self.working.is_some()
    }

    pub fn working(&self) -> &Base {
        self.working.as_ref().unwrap_or(&self.base)
    }

    pub fn work(&self) -> Option<&[u8]> {
        self.work.as_deref()
    }

    /// The bytes a commit stores, after newline conversion.
    pub fn stored(&self) -> Option<&[u8]> {
        self.git.as_deref()
    }

    pub fn mode(&self) -> Mode {
        self.working().mode()
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    fn hash_into(&self, hash: &mut Sha256) {
        let mut field = |bytes: &[u8]| {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        };
        field(self.path.as_str().as_bytes());
        // The original tags 0 and 1 retain their exact encoding.
        let tag = if self.work.is_none() {
            2
        } else {
            u8::from(self.base.bytes().is_some())
        };
        field(&[tag]);
        field(self.base.bytes().unwrap_or_default());
        field(&[self.base.mode().tag()]);
        field(self.work().unwrap_or_default());
        field(self.stored().unwrap_or_default());
        field(&[self.mode().tag()]);
        if let Some(base) = &self.working {
            field(b"working");
            field(&[u8::from(base.bytes().is_some()), base.mode().tag()]);
            field(base.bytes().unwrap_or_default());
        }
        match &self.origin {
            Origin::Author => field(&[0]),
            Origin::ApprovedTest(digest) => {
                let mut value = Vec::with_capacity(33);
                value.push(1);
                value.extend_from_slice(&digest.0);
                field(&value);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    id: Digest,
    changes: Vec<Change>,
}

fn unchanged(path: &RelPath) -> Error {
    Error::at(
        Kind::Empty,
        path,
        "file equals HEAD after formatting",
        "select a changed file",
    )
}

impl Patch {
    pub fn id(&self) -> &Digest {
        &self.id
    }

    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// Only the approved tests, to see them fail before the change.
    pub fn tests(&self) -> Option<Self> {
        let changes: Vec<_> = self
            .changes
            .iter()
            .filter(|change| matches!(change.origin, Origin::ApprovedTest(_)))
            .cloned()
            .collect();
        (!changes.is_empty()).then(|| Self::of(changes))
    }

    /// Retain HEAD for the diff and the snapshot for rollback.
    pub fn over_working(mut self, mut bases: BTreeMap<RelPath, Base>) -> Result<Self> {
        for change in &mut self.changes {
            let path = &change.path;
            let base = bases.remove(path).ok_or_else(|| Error::outside(path))?;
            if change.stored() == change.base().bytes() {
                return Err(unchanged(path));
            }
            change.working = Some(base);
        }
        if let Some(path) = bases.keys().next() {
            return Err(unchanged(path));
        }
        Ok(Self::of(self.changes))
    }

    fn of(changes: Vec<Change>) -> Self {
        let mut hash = Sha256::new();
        for change in &changes {
            change.hash_into(&mut hash);
        }
        Self {
            id: Digest(hash.finalize().into()),
            changes,
        }
    }

    pub(crate) fn freeze(files: BTreeMap<RelPath, File>, to_git: &GitFilter<'_>) -> Result<Self> {
        let mut changes = Vec::new();
        // Map order makes both the callback sequence and identity deterministic.
        for (path, file) in files {
            if file.base.bytes() == file.work.as_deref() {
                continue;
            }
            let git = if let Some(work) = &file.work {
                let git = to_git(&path, work)?;
                check_size(&path, git.len())?;
                Some(git)
            } else {
                None
            };
            changes.push(Change {
                path,
                base: file.base,
                working: None,
                work: file.work,
                git,
                origin: file.origin,
            });
        }
        if changes.is_empty() {
            return Err(Error::new(
                Kind::Empty,
                None,
                "no file differs from its source",
                "make a change before freezing the draft",
            ));
        }
        Ok(Self::of(changes))
    }
}
