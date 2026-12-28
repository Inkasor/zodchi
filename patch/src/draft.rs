use crate::patch::GitFilter;
use crate::text::{self, Style};
use crate::{Base, Digest, Error, Kind, Origin, Patch, RelPath, Result, Scope};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    Replace {
        path: RelPath,
        old: String,
        new: String,
    },
    Create {
        path: RelPath,
        text: String,
    },
    Delete {
        path: RelPath,
    },
}

impl Edit {
    pub fn path(&self) -> &RelPath {
        match self {
            Self::Replace { path, .. } | Self::Create { path, .. } | Self::Delete { path } => path,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repair {
    pub path: RelPath,
    pub edit: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct File {
    pub(crate) base: Base,
    pub(crate) work: Option<Vec<u8>>,
    pub(crate) origin: Origin,
    style: Style,
    lf: String,
}

fn missing(path: &RelPath) -> Error {
    Error::at(
        Kind::Missing,
        path,
        "the source file does not exist",
        "provide the source or request permission to create the file",
    )
}

impl File {
    fn load(path: &RelPath, base: Base, create: bool, delete: bool) -> Result<Self> {
        let (style, lf) = match (create, base.bytes()) {
            (true, Some(_)) => return Err(Error::exists(path)),
            (false, None) => return Err(missing(path)),
            (false, Some(bytes)) if !delete => Style::read(path, bytes)?,
            _ => (Style::default(), String::new()),
        };
        Ok(Self {
            base,
            work: Some(Vec::new()),
            origin: Origin::Author,
            style,
            lf,
        })
    }

    fn apply(&mut self, edit: &Edit) -> Result<bool> {
        if self.work.is_none() && !matches!(edit, Edit::Create { .. }) {
            return Err(missing(edit.path()));
        }
        let repaired = match edit {
            Edit::Replace { path, old, new } => text::replace(path, &mut self.lf, old, new)?,
            Edit::Create { path, text } => {
                self.style = self
                    .base
                    .bytes()
                    .and_then(|bytes| Style::read(path, bytes).ok())
                    .map(|(style, _)| style)
                    .unwrap_or_default();
                self.lf = text::created(path, text)?;
                false
            }
            Edit::Delete { .. } => {
                self.work = None;
                self.lf.clear();
                return Ok(false);
            }
        };
        self.work = Some(self.style.render(edit.path(), &self.lf)?);
        Ok(repaired)
    }
}

#[derive(Debug, Clone)]
pub struct Draft {
    scope: Scope,
    files: BTreeMap<RelPath, File>,
    installed: BTreeSet<String>,
    sources: BTreeMap<RelPath, Base>,
}

impl Draft {
    pub fn scope(&self) -> &Scope {
        &self.scope
    }
    pub fn new(scope: Scope) -> Self {
        Self {
            scope,
            files: BTreeMap::new(),
            installed: BTreeSet::new(),
            sources: BTreeMap::new(),
        }
    }

    pub fn apply(
        &mut self,
        base: &dyn Fn(&RelPath) -> Result<Base>,
        edits: &[Edit],
    ) -> Result<Vec<Repair>> {
        if edits.is_empty() {
            return Err(Error::new(
                Kind::Empty,
                None,
                "the edit list is empty",
                "supply at least one edit",
            ));
        }
        // Only staged files are mutable until the whole batch succeeds.
        let mut staged = BTreeMap::<RelPath, File>::new();
        let mut repairs = Vec::new();
        for (index, edit) in edits.iter().enumerate() {
            let path = edit.path();
            let create = matches!(edit, Edit::Create { .. });
            let current = staged.get(path).or_else(|| self.files.get(path));
            let deleted = current.is_some_and(|file| file.work.is_none());
            let rewrite = deleted && current.is_some_and(|file| file.base.bytes().is_some());
            self.scope
                .permits(path, create && !rewrite, current.is_some() && !deleted)?;
            if create && current.is_some() && !deleted {
                return Err(Error::exists(path));
            }
            let file = match staged.entry(path.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let file = if let Some(file) = self.files.get(path) {
                        file.clone()
                    } else {
                        self.load(path, create, matches!(edit, Edit::Delete { .. }), base)?
                    };
                    entry.insert(file)
                }
            };
            if file.apply(edit)? {
                repairs.push(Repair {
                    path: path.clone(),
                    edit: index,
                });
            }
        }
        for (path, file) in staged {
            if file.work.is_none() && file.base.bytes().is_none() {
                self.files.remove(&path);
                self.sources.insert(path, file.base);
            } else {
                self.sources.remove(&path);
                self.files.insert(path, file);
            }
        }
        Ok(repairs)
    }

    fn load(
        &mut self,
        path: &RelPath,
        create: bool,
        delete: bool,
        base: &dyn Fn(&RelPath) -> Result<Base>,
    ) -> Result<File> {
        if let Some(source) = self.sources.get(path) {
            return File::load(path, source.clone(), create, delete);
        }
        let source = base(path)?;
        if let Some(bytes) = source.bytes() {
            text::check_size(path, bytes.len())?;
        }
        let file = File::load(path, source, create, delete)?;
        // An accepted snapshot survives rollback without exposing staged work.
        self.sources.insert(path.clone(), file.base.clone());
        Ok(file)
    }

    pub fn install_test(
        &mut self,
        path: &RelPath,
        base: Base,
        bytes: Vec<u8>,
        approved: &Digest,
    ) -> Result<()> {
        if self.scope.author_key(path) {
            return Err(Error::outside(path));
        }
        if self.installed.contains(path.key()) {
            return Err(Error::exists(path));
        }
        text::check_size(path, bytes.len())?;
        if Digest::of(&bytes) != *approved {
            return Err(Error::at(
                Kind::Stale,
                path,
                "the test bytes differ from the approved digest",
                "restore the approved bytes or obtain fresh approval",
            ));
        }
        text::utf8(path, &bytes)?;
        if let Some(source) = base.bytes() {
            text::utf8(path, source)?;
        }
        self.installed.insert(path.key().to_owned());
        self.files.insert(
            path.clone(),
            File {
                base,
                work: Some(bytes),
                origin: Origin::ApprovedTest(approved.clone()),
                style: Style::default(),
                lf: String::new(),
            },
        );
        Ok(())
    }

    /// Work kept from an earlier run, exactly as it was frozen then.
    pub fn restore(&mut self, path: &RelPath, base: Base, work: Option<Vec<u8>>) -> Result<()> {
        let create = base.bytes().is_none() && work.is_some();
        if self.files.contains_key(path) {
            return Err(Error::exists(path));
        }
        self.scope.permits(path, create, false)?;
        if let Some(source) = base.bytes() {
            text::check_size(path, source.len())?;
        }
        let (style, lf) = match work.as_deref() {
            Some(bytes) => Style::read(path, bytes)?,
            None if base.bytes().is_none() => return Err(missing(path)),
            None => (Style::default(), String::new()),
        };
        self.files.insert(
            path.clone(),
            File {
                base,
                work,
                origin: Origin::Author,
                style,
                lf,
            },
        );
        Ok(())
    }

    pub fn format(&mut self, path: &RelPath, output: &[u8]) -> Result<bool> {
        if self.installed.contains(path.key()) {
            return Err(Error::protected(path));
        }
        let file = self
            .files
            .get_mut(path)
            .filter(|file| file.work.is_some())
            .ok_or_else(|| {
                Error::at(
                    Kind::Scope,
                    path,
                    "the file has not been touched by this draft",
                    "format a file already edited in this draft",
                )
            })?;
        let lf = text::formatted(path, output)?;
        let work = file.style.render(path, &lf)?;
        let changed = file.work.as_deref() != Some(work.as_slice());
        file.lf = lf;
        file.work = Some(work);
        Ok(changed)
    }

    pub fn work(&self, path: &RelPath) -> Option<&[u8]> {
        self.files.get(path).and_then(|file| file.work.as_deref())
    }

    pub fn deleted(&self, path: &RelPath) -> bool {
        self.files.get(path).is_some_and(|file| file.work.is_none())
    }

    pub fn freeze(self, to_git: &GitFilter<'_>) -> Result<Patch> {
        Patch::freeze(self.files, to_git)
    }
}
