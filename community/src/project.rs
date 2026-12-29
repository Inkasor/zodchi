//! Reads a project for one request: its profiles and the files that a model may see.

use crate::ask::{self, Prepared, Refusal};
use crate::command::SEARCH;
use crate::definitions::{sensitive, Definitions, Denials};
use crate::{find, look, sift, split};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use zodchi_disk::{Entry, Fault, Kind, Root};
use zodchi_patch::{Digest, RelPath};
use zodchi_profile::Profile;

const PROFILES: &str = ".zodchi/profiles";
const RULES: &str = "zodchi.rules.json";
/// The most bytes read from one file.
const BYTES: u64 = 1_048_576;
const TEXT: usize = 1_048_576;
const ENTRIES: usize = 1_000;
const CREATE: &str = "run init and do what its answer says; when nothing can be saved, make the change without zodchi-community";
/// Names whose paths are never shown, wherever they stand.
const OWN: [&str; 3] = [".git", ".zodchi", RULES];
const DROP: &str = "remove this name from --files";
const RETRY_PATCH: &str = "correct the target or omit it and send the whole patch again";
/// Why a file that defines the checks is not edited.
const DEFINES: &str =
    "the file defines the checks, and the lead changes it itself with the consent of the user";
/// Why any other file outside the profile is only read.
const OUTSIDE: &str = "the profile does not allow to edit it";
/// What stands in `files` for the shared parser when a profile names only folders.
const PARSER_ONLY: &str = "zodchi-folders-only";
const FOLDERS: &str =
    "\"folders\" is a list of 1 to 64 distinct relative paths, \".\" for the whole project";

/// The most files that the search by words keeps, and the most bytes of their texts.
const KEPT: usize = 300;
const TEXTS: usize = 4 * 1_048_576;
/// The most bytes of their outline, that of COMMUNITY-96.
const OUTLINE: usize = 96 * 1024;
/// The most lines of other files that call the chosen routines.
const CALLS: usize = 60;

/// A profile and the texts of its editable files.
type Editable<'a> = (&'a Profile, Vec<(&'a str, String)>);

/// What a request works with.
pub enum Selection {
    /// The request with the whole texts of its files.
    Whole(Prepared),
    /// The candidates of a request without names that are larger than 16 MiB together: only
    /// their paths, in order. `Project::sifted` reads them.
    Large(Vec<String>),
}

/// A line of another file that calls a chosen routine; lines are counted from 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// The calls from other files, or that they were not looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Calls {
    Found(Vec<Call>),
    /// The 1C files of the profile are larger than 16 MiB together; none was read.
    Skipped,
}

/// A project: its root, its profiles in name order and the keys of the paths that stay unseen.
pub struct Project {
    root: Root,
    profiles: Vec<Member>,
    protected: Denials,
    tests: Denials,
    pub(crate) definitions: Definitions,
    walks: AtomicUsize,
    reads: AtomicUsize,
}

/// A profile as Community reads it: the shared profile and its folders.
struct Member {
    digest: Digest,
    profile: Profile,
    folders: Vec<String>,
    /// Whether `files` of the profile holds only what the parser needs.
    unlisted: bool,
}

/// Resolve the same project for undo and for the edit, before reading any
/// profile. Without profiles the requested folder may still need recovery.
pub(crate) fn locate(start: &Path) -> Result<Root, Refusal> {
    scope(start).map(|(root, _)| root)
}

/// Keep the original requested directory open when it is inside a project.
/// Setup must not resolve a different directory via the same path later.
pub(crate) fn scope(start: &Path) -> Result<(Root, Option<Root>), Refusal> {
    let start = zodchi_disk::open(start).map_err(refused)?;
    for folder in start.path().ancestors() {
        let root = zodchi_disk::open(folder).map_err(refused)?;
        match root.stat(Path::new(PROFILES)) {
            Ok(_) if root.path() == start.path() => return Ok((start, None)),
            Ok(_) => return Ok((root, Some(start))),
            Err(fault) if fault.kind == Kind::Missing => {}
            Err(fault) => return Err(refused(fault)),
        }
    }
    Ok((start, None))
}

/// Finds the project of a folder: itself or its nearest parent with profiles.
pub fn open(start: &Path) -> Result<Project, Refusal> {
    from_root(locate(start)?)
}

/// Open only the project selected for this run; never switch to a different
/// ancestor if its profile folder disappears while waiting for patch input.
pub(crate) fn from_root(root: Root) -> Result<Project, Refusal> {
    match root.list(Path::new(PROFILES), ENTRIES) {
        Ok(entries) => load(root, entries),
        Err(fault) if fault.kind == Kind::Missing => {
            Err(Refusal::new(PROFILES, "the project has no profile", CREATE))
        }
        Err(fault) => Err(refused(fault)),
    }
}

/// A file that nobody named is left out of the search when it holds a secret, often a made-up
/// one of a test; a named one is refused by name.
fn open_to_all(text: &str) -> bool {
    zodchi_request_env::secret(text).is_none()
}

fn refused(fault: Fault) -> Refusal {
    Refusal::new(&fault.place, &fault.reason, &fault.next)
}

/// The refusal of a named file that could not be read; other disk errors stay as they are.
pub fn unreadable(path: &str, fault: Fault) -> Refusal {
    let reason = match fault.kind {
        Kind::Link => "the path is a link or goes through one",
        Kind::Missing => "the file does not exist",
        Kind::Limit => "the file is larger than 1 MiB",
        _ => return refused(fault),
    };
    Refusal::new(path, reason, DROP)
}

/// Read a proposed profile exactly as Community would load it.
pub(crate) fn readable(text: &str) -> Result<Profile, String> {
    Member::parse(text).map(|member| member.profile)
}

impl Member {
    /// Reads `folders` itself and leaves everything else to the strict shared parser.
    fn parse(text: &str) -> Result<Self, String> {
        let digest = Digest::of(text.as_bytes());
        let shared = |text: &str| Profile::parse(text).map_err(|error| error.to_string());
        let mut value = zodchi_json::parse(text, TEXT).unwrap_or_default();
        let found = value.as_object_mut().and_then(|object| {
            let raw = object.remove("folders")?;
            Some((object, raw))
        });
        let Some((object, raw)) = found else {
            let profile = shared(text)?;
            return Ok(Self {
                digest,
                profile,
                folders: Vec::new(),
                unlisted: false,
            });
        };
        let folders = folders(&raw)?;
        let unlisted = match object.get("files") {
            None => true,
            Some(files) => files.as_array().is_some_and(Vec::is_empty),
        };
        if unlisted {
            object.insert("files".to_owned(), json!([PARSER_ONLY]));
        }
        let profile = shared(&value.to_string())?;
        Ok(Self {
            digest,
            profile,
            folders,
            unlisted,
        })
    }

    /// The files that the profile really lists.
    fn files(&self) -> &[RelPath] {
        match self.unlisted {
            true => &[],
            false => self.profile.files(),
        }
    }
}

/// A file list can authorize a deliberate patch to a check definition, never
/// a delegated edit. A folder grants neither permission for such a file.
#[derive(Clone, Copy)]
enum Access {
    Delegate,
    Patch,
}

fn folders(value: &Value) -> Result<Vec<String>, String> {
    let wrong = || FOLDERS.to_owned();
    let list = value.as_array();
    let list = list.filter(|list| (1..=64).contains(&list.len()));
    let mut keys = BTreeSet::new();
    let folder = |one: &Value| {
        let raw = one.as_str().ok_or_else(wrong)?;
        let (key, folder) = match raw {
            "." => (raw.to_owned(), raw.to_owned()),
            raw => {
                let path = RelPath::parse(raw).map_err(|_| wrong())?;
                (path.key().to_owned(), path.as_str().to_owned())
            }
        };
        keys.insert(key).then_some(folder).ok_or_else(wrong)
    };
    list.ok_or_else(wrong)?.iter().map(folder).collect()
}

/// Whether the extension is that of 1C code.
fn code(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, end)| end.eq_ignore_ascii_case("bsl") || end.eq_ignore_ascii_case("os"))
}

/// The name by which a common module is called: the folder above `Ext`, else its own folder.
fn common(path: &str) -> &str {
    let parts: Vec<&str> = path.split('/').collect();
    let ext = parts.iter().rposition(|part| *part == "Ext");
    let below = ext.unwrap_or_else(|| parts.len().saturating_sub(1));
    let above = below.checked_sub(1).and_then(|at| parts.get(at));
    above.copied().unwrap_or("")
}

/// The top folder of the object of a module: above its forms, commands and `Ext`.
fn object(path: &str) -> &str {
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let mut end = 0_usize;
    for part in folder.split('/') {
        if ["Ext", "Forms", "Commands"].contains(&part) {
            let top = folder.get(..end).unwrap_or(folder);
            return top.trim_end_matches('/');
        }
        end = end.saturating_add(part.len()).saturating_add(1);
    }
    folder
}

fn read(root: &Root, path: &Path) -> Result<Vec<u8>, Fault> {
    let mut bytes = Vec::new();
    root.read(path, BYTES, &mut bytes)?;
    Ok(bytes)
}

fn load(root: Root, entries: Vec<Entry>) -> Result<Project, Refusal> {
    let mut profiles = Vec::new();
    for entry in entries {
        let path = Path::new(PROFILES).join(&entry.name);
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }
        let place = format!("{PROFILES}/{}", entry.name.to_string_lossy());
        let broken = |reason: &str| {
            let next = "fix this profile: a JSON object with files and checks";
            Refusal::new(&place, reason, next)
        };
        let bytes = read(&root, &path).map_err(|fault| broken(&fault.reason))?;
        let text = String::from_utf8(bytes).map_err(|_| broken("the file is not UTF-8"))?;
        profiles.push(Member::parse(&text).map_err(|reason| broken(&reason))?);
    }
    if profiles.is_empty() {
        return Err(Refusal::new(PROFILES, "the project has no profile", CREATE));
    }
    profiles.sort_by(|a, b| a.profile.name().cmp(b.profile.name()));
    let mut protected = protected(&root)?;
    let policy = RelPath::parse(zodchi_profile::POLICY_FILE)
        .map_err(|error| Refusal::new(zodchi_profile::POLICY_FILE, &error.reason, &error.next))?;
    protected.insert(&policy);
    let definitions = Definitions::collect(&root, profiles.iter().map(|member| &member.profile))?;
    let mut tests = Denials::default();
    for test in profiles
        .iter()
        .flat_map(|member| member.profile.required().iter())
    {
        tests.insert(&test.path);
    }
    Ok(Project {
        root,
        profiles,
        protected,
        definitions,
        tests,
        walks: AtomicUsize::new(0),
        reads: AtomicUsize::new(0),
    })
}

/// The paths that the project rules protect.
fn protected(root: &Root) -> Result<Denials, Refusal> {
    let broken = |reason: &str| {
        let next = "fix zodchi.rules.json: \"protected\" is a list of relative paths";
        Refusal::new(RULES, reason, next)
    };
    let bytes = match read(root, Path::new(RULES)) {
        Ok(bytes) => bytes,
        Err(fault) if fault.kind == Kind::Missing => return Ok(Denials::default()),
        Err(fault) => return Err(broken(&fault.reason)),
    };
    let text = String::from_utf8(bytes).map_err(|_| broken("the file is not UTF-8"))?;
    let value = zodchi_json::parse(&text, TEXT).map_err(|error| broken(&error.to_string()))?;
    let node = zodchi_json::Node::root(&value);
    if !node.has("protected") {
        return Ok(Denials::default());
    }
    let paths = node.key("protected").strings(|_| true);
    let paths = paths.map_err(|error| broken(&error.to_string()))?;
    let mut denied = Denials::default();
    for raw in &paths {
        let path = RelPath::parse(raw).map_err(|error| broken(&error.reason))?;
        // Verify existing components by handle, without reading protected content.
        #[cfg(windows)]
        match root.stat(Path::new(path.as_str())) {
            Ok(_) => {}
            Err(fault) if fault.kind == Kind::Missing => {}
            Err(fault) => return Err(broken(&fault.reason)),
        }
        denied.insert(&path);
    }
    Ok(denied)
}

/// The visible files of one profile with their texts, by the paths as the profile writes them.
fn texts_of<'a>(
    member: &'a Member,
    files: &'a BTreeMap<&str, (&str, String)>,
) -> BTreeMap<&'a str, &'a str> {
    let text_of = |path: &'a RelPath| {
        let (_, text) = files.get(path.key())?;
        Some((path.as_str(), text.as_str()))
    };
    member.files().iter().filter_map(text_of).collect()
}

impl Project {
    /// Approval always refers to exactly the bytes parsed for this run.
    pub(crate) fn reviewed(&self) -> impl Iterator<Item = (&Profile, &Digest)> {
        self.profiles
            .iter()
            .map(|member| (&member.profile, &member.digest))
    }

    /// The project folder; a run reaches every file through it.
    pub fn root(&self) -> &Root {
        &self.root
    }

    /// How often folders were walked and candidate files read, for acceptance tests.
    pub fn touched(&self) -> (usize, usize) {
        let walks = self.walks.load(Ordering::Relaxed);
        (walks, self.reads.load(Ordering::Relaxed))
    }

    /// Prepares the request with the named files, or with all files of the only profile.
    pub fn prepare(&self, request: &str, paths: &[&str]) -> Result<(&Profile, Prepared), Refusal> {
        match self.select(request, paths)? {
            (profile, Selection::Whole(prepared)) => Ok((profile, prepared)),
            (_, Selection::Large(_)) => {
                let reason = "the files of the profile are larger than 16 MiB together";
                Err(Refusal::new("files", reason, SEARCH))
            }
        }
    }

    /// As `prepare`, but candidates too large to be read as a whole are given by their paths.
    pub fn select(&self, request: &str, paths: &[&str]) -> Result<(&Profile, Selection), Refusal> {
        if !paths.is_empty() {
            let (profile, prepared) = self.mixed(request, paths)?;
            return Ok((profile, Selection::Whole(prepared)));
        }
        let [member] = self.profiles.as_slice() else {
            return Err(self.several());
        };
        let selection = if member.folders.is_empty() {
            let files = self.files(Access::Delegate)?;
            let own: Vec<(&str, &str)> = texts_of(member, &files).into_iter().collect();
            Selection::Whole(ask::prepare(request, paths, &own)?)
        } else {
            let (found, large) = self.discovered(member)?;
            if large {
                Selection::Large(found)
            } else {
                let mut texts = Vec::new();
                for path in found {
                    if let Some(text) = self.text(&path)?.filter(|text| open_to_all(text)) {
                        texts.push((path, text));
                    }
                }
                let own = texts.iter().map(|(path, text)| (&**path, &**text));
                let own: Vec<(&str, &str)> = own.collect();
                Selection::Whole(ask::prepare(request, paths, &own)?)
            }
        };
        Ok((&member.profile, selection))
    }

    /// The candidates below the folders and the listed files, found without reading them, and
    /// whether they are too large to be read as a whole.
    fn discovered(&self, member: &Member) -> Result<(Vec<String>, bool), Refusal> {
        let listed: Vec<&str> = member.files().iter().map(RelPath::as_str).collect();
        let visible = |path: &str| self.candidate(path);
        self.walks.fetch_add(1, Ordering::Relaxed);
        look::inventory(&self.root, &member.folders, &listed, &visible)
    }

    /// The files among `paths` that hold the rarest of `words`, the best first, as many as fit
    /// by their texts and declarations. No text is held while they are ordered. Once `cancel`
    /// is set nothing more is read and the result means nothing.
    pub fn sifted(
        &self,
        paths: &[&str],
        words: &[String],
        cancel: &AtomicBool,
    ) -> Result<Vec<(String, String)>, Refusal> {
        let failed = OnceLock::new();
        let read = |path: &str| {
            if cancel.load(Ordering::Relaxed) || !self.candidate(path) {
                return None;
            }
            let text = self.text(path).unwrap_or_else(|refusal| {
                drop(failed.set(refusal));
                None
            });
            text.filter(|text| open_to_all(text))
        };
        let order = sift::best(paths, words, KEPT, &read);
        let mut kept = Vec::new();
        let (mut bytes, mut outlined) = (0_usize, 0_usize);
        for path in order.into_iter().filter_map(|at| paths.get(at)) {
            let Some(text) = read(path) else {
                continue;
            };
            // A lower-ranked match may still fit. Charge neither budget
            // for a file that cannot be shown with all its declarations.
            let size = bytes.saturating_add(text.len());
            if size > TEXTS {
                continue;
            }
            let outline = outlined.saturating_add(find::declared(path, &text));
            if outline > OUTLINE {
                continue;
            }
            bytes = size;
            outlined = outline;
            kept.push(((*path).to_owned(), text));
        }
        failed.into_inner().map_or(Ok(kept), Err)
    }

    /// The lines of the other 1C candidates of `profile` that call the chosen routines of the
    /// `modules`, each given by its path and the names; at most 60 in all. The candidates are
    /// weighed before any of them is read.
    pub fn calls(&self, profile: &Profile, modules: &[(&str, &[&str])]) -> Result<Calls, Refusal> {
        let mut members = self.profiles.iter();
        let member = members.find(|member| member.profile.name() == profile.name());
        let Some(member) = member else {
            return Ok(Calls::Found(Vec::new()));
        };
        let listed: Vec<&str> = member.files().iter().map(RelPath::as_str).collect();
        let visible = |path: &str| code(path) && self.candidate(path);
        if !member.folders.is_empty() {
            self.walks.fetch_add(1, Ordering::Relaxed);
        }
        let (found, large) = look::inventory(&self.root, &member.folders, &listed, &visible)?;
        if large {
            return Ok(Calls::Skipped);
        }
        let mut calls = Vec::new();
        for path in found.iter().map(String::as_str) {
            let others = || modules.iter().filter(|(module, _)| *module != path);
            if calls.len() >= CALLS || others().next().is_none() {
                continue;
            }
            let Some(text) = self.text(path)? else {
                continue;
            };
            let mut numbers = BTreeSet::new();
            for &(module, names) in others() {
                let same = object(path) == object(module);
                numbers.extend(split::callers(&text, common(module), same, names));
            }
            let lines: Vec<&str> = text.split('\n').collect();
            let call = |number: usize| {
                let line = lines.get(number.checked_sub(1)?)?;
                let line = line.trim_start_matches('\u{feff}').trim_end_matches('\r');
                Some(Call {
                    path: path.to_owned(),
                    line: number,
                    text: line.to_owned(),
                })
            };
            let left = CALLS.saturating_sub(calls.len());
            calls.extend(numbers.into_iter().filter_map(call).take(left));
        }
        Ok(Calls::Found(calls))
    }

    /// Whether a path is written as a project path and may be shown.
    fn seen(&self, path: &str) -> bool {
        RelPath::parse(path).is_ok_and(|parsed| parsed.as_str() == path && self.visible(&parsed))
    }

    /// Only candidates can reach automatic search or a delegated edit.
    fn candidate(&self, path: &str) -> bool {
        RelPath::parse(path).is_ok_and(|parsed| {
            parsed.as_str() == path && self.visible(&parsed) && !self.definitions.contains(&parsed)
        })
    }

    fn allows(&self, member: &Member, path: &str, access: Access) -> bool {
        let listed = member.files().iter().any(|file| file.as_str() == path);
        if listed && matches!(access, Access::Patch) {
            return self.seen(path);
        }
        (listed || look::through(&member.folders, path)) && self.candidate(path)
    }

    fn defines(&self, path: &str) -> bool {
        RelPath::parse(path).is_ok_and(|parsed| self.definitions.contains(&parsed))
    }

    fn blocked_check(&self, path: &str, next: &str) -> Refusal {
        if RelPath::parse(path).is_ok_and(|file| self.definitions.referenced(&file)) {
            return Refusal::new(
                path,
                DEFINES,
                "Explain to the user that the command or package script names this literal path. Even ordinary source code is protected in this case. Review its role together. Do not change the profile or the checks automatically.",
            );
        }
        Refusal::new(path, DEFINES, next)
    }

    /// The first named file that a profile may edit decides; what it may not edit is only read.
    fn mixed(&self, request: &str, paths: &[&str]) -> Result<(&Profile, Prepared), Refusal> {
        let mut named: Vec<(&str, String)> = Vec::new();
        for &path in paths {
            if named.iter().all(|(name, _)| *name != path) {
                named.push((path, self.read_named(path, Access::Delegate)?));
            }
        }
        let chosen = named.iter().find_map(|&(first, _)| {
            let able = self
                .profiles
                .iter()
                .filter(|member| self.allows(member, first, Access::Delegate));
            able.min_by_key(|member| {
                let own = named
                    .iter()
                    .filter(|(path, _)| self.allows(member, path, Access::Delegate));
                Reverse(own.count())
            })
        });
        let Some(member) = chosen else {
            if let Some((path, _)) = named.iter().find(|(path, _)| self.defines(path)) {
                return Err(self.blocked_check(path, "name a file to change, not just the checks"));
            }
            let why = "at least one file of a profile must be named; profiles";
            let next = "run do again with --files and a file to change";
            return Err(self.listed(why, next));
        };
        let files = match member.folders.is_empty() {
            true => self.files(Access::Delegate)?,
            false => BTreeMap::new(),
        };
        let mut own = texts_of(member, &files);
        let mut other: Vec<(&str, &str, &str)> = Vec::new();
        for (path, text) in &named {
            if !self.allows(member, path, Access::Delegate) {
                let reason = match self.defines(path) {
                    true => DEFINES,
                    false => OUTSIDE,
                };
                other.push((path, text, reason));
            } else if !member.folders.is_empty() {
                own.insert(path, text);
            }
        }
        let own: Vec<(&str, &str)> = own.into_iter().collect();
        let prepared = ask::prepare_with(request, paths, &own, &other)?;
        Ok((&member.profile, prepared))
    }

    /// Only absence permits splitting a possible filename. Leave blocked names and
    /// disk faults to read_named, without trying the individual words instead.
    pub(crate) fn legacy_list(&self, value: &str) -> bool {
        let Ok(path) = RelPath::parse(value) else {
            // Control whitespace and a leading ./ on a later name are list syntax.
            return value.contains(['\t', '\n', '\r'])
                || value
                    .split_whitespace()
                    .skip(1)
                    .any(|s| s.starts_with("./"));
        };
        if path.as_str() != value || !self.visible(&path) {
            return false;
        }
        matches!(self.root.pin(Path::new(value)), Err(fault) if fault.kind == Kind::Missing)
    }

    /// The original text of a named file, or why that name is refused.
    fn read_named(&self, path: &str, access: Access) -> Result<String, Refusal> {
        let next = match access {
            Access::Delegate => DROP,
            Access::Patch => RETRY_PATCH,
        };
        let no = |reason: &str| Refusal::new(path, reason, next);
        let up = path.split(['/', '\\']).any(|part| part == "..");
        if up || path.starts_with(['/', '\\']) || path.get(1..2) == Some(":") {
            return Err(no("the path is outside the project"));
        }
        let parsed = RelPath::parse(path);
        let key = match &parsed {
            Ok(parsed) => parsed.key().to_owned(),
            Err(_) => path.to_lowercase(),
        };
        if let Some(reason) = self.unseen(&key, path) {
            return Err(no(&reason));
        }
        if let Err(error) = parsed {
            return Err(no(&error.reason));
        }
        self.reads.fetch_add(1, Ordering::Relaxed);
        let bytes = read(&self.root, Path::new(path)).map_err(|fault| {
            let refusal = unreadable(path, fault);
            match access {
                Access::Delegate => refusal,
                Access::Patch => no(&refusal.reason),
            }
        })?;
        let binary = "the file is binary: not UTF-8 or with NUL";
        let text = String::from_utf8(bytes).map_err(|_| match access {
            Access::Delegate => no(binary),
            Access::Patch => no("the file is not UTF-8"),
        })?;
        if text.contains('\0') {
            return Err(match access {
                Access::Delegate => no(binary),
                Access::Patch => no("the file contains NUL"),
            });
        }
        Ok(text)
    }

    /// Authorize the whole patch before reading each distinct target.
    pub fn editable<'a>(&'a self, paths: &[&'a str]) -> Result<Editable<'a>, Refusal> {
        let member = self.allowing(paths).map_err(|strange| {
            let checks = |path: &&str| self.seen(path) && self.defines(path);
            if let Some(path) = strange.filter(checks) {
                let next = "send the whole patch again without this file";
                return self.blocked_check(path, next);
            }
            if let Some(path) = strange {
                if let Some(reason) = self.long_target(path, paths) {
                    return Refusal::new(path, &reason, RETRY_PATCH);
                }
            }
            let (place, reason) = match strange {
                Some(path) => (path, "the profile does not allow to edit this file"),
                None => ("patch", "no single profile allows all these files"),
            };
            let next = "edit only files of one profile and send the whole patch again";
            Refusal::new(place, reason, next)
        })?;
        let mut own: Vec<(&str, String)> = Vec::new();
        for &path in paths {
            if own.iter().all(|(name, _)| *name != path) {
                own.push((path, self.read_named(path, Access::Patch)?));
            }
        }
        Ok((&member.profile, own))
    }

    /// A length error can explain a denied folder target, never grant access to it.
    fn long_target(&self, path: &str, paths: &[&str]) -> Option<String> {
        let error = RelPath::parse(path).err()?;
        if path.encode_utf16().take(241).count() <= 240
            || path.starts_with('-')
            || path.contains(['\\', ':'])
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || self.unseen(&path.to_lowercase(), path).is_some()
        {
            return None;
        }
        let granted = self.profiles.iter().any(|member| {
            look::through(&member.folders, path)
                && paths
                    .iter()
                    .all(|&other| other == path || self.allows(member, other, Access::Patch))
        });
        granted.then_some(error.reason)
    }

    /// The first profile by name that allows all these paths, or the path that none allows.
    fn allowing<'p>(&self, paths: &[&'p str]) -> Result<&Member, Option<&'p str>> {
        let found = self.profiles.iter().find(|member| {
            paths
                .iter()
                .all(|path| self.allows(member, path, Access::Patch))
        });
        found.ok_or_else(|| {
            let mut strange = paths.iter().copied();
            strange.find(|path| {
                !self
                    .profiles
                    .iter()
                    .any(|member| self.allows(member, path, Access::Patch))
            })
        })
    }

    /// Why the files must be named: each profile with its purpose and the size of its files.
    fn several(&self) -> Refusal {
        let next = "run do again with --files and the files to change";
        self.listed("the project has several profiles", next)
    }

    /// A refusal at "files" whose reason lists the profiles after `why`.
    fn listed(&self, why: &str, next: &str) -> Refusal {
        // Sizes need texts that nobody named, which a project with folders does not read.
        let sized = self.profiles.iter().all(|member| member.folders.is_empty());
        let files = match sized {
            true => self.files(Access::Delegate),
            false => Ok(BTreeMap::new()),
        };
        let files = match files {
            Ok(files) => files,
            Err(refusal) => return refusal,
        };
        let list: Vec<String> = self
            .profiles
            .iter()
            .map(|member| {
                let name = member.profile.name();
                let purpose = member.profile.purpose().unwrap_or("no purpose");
                if !sized {
                    return format!("{name} ({purpose})");
                }
                let texts = texts_of(member, &files);
                let size: usize = texts.values().map(|text| text.len()).sum();
                format!("{name} ({purpose}) {} KB", size.div_ceil(1024))
            })
            .collect();
        let reason = format!("{why}: {}", list.join("; "));
        Refusal::new("files", &reason, next)
    }

    /// The existing text files of all profiles that may be shown, by path key.
    fn files(&self, access: Access) -> Result<BTreeMap<&str, (&str, String)>, Refusal> {
        let mut found = BTreeMap::new();
        for path in self.profiles.iter().flat_map(Member::files) {
            if found.contains_key(path.key())
                || !self.visible(path)
                || matches!(access, Access::Delegate) && self.definitions.contains(path)
            {
                continue;
            }
            if let Some(text) = self.text(path.as_str())? {
                found.insert(path.key(), (path.as_str(), text));
            }
        }
        Ok(found)
    }

    /// The text of a candidate; none when it is not a text file that can be read safely.
    fn text(&self, path: &str) -> Result<Option<String>, Refusal> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        match read(&self.root, Path::new(path)) {
            Ok(bytes) => {
                let text = String::from_utf8(bytes).ok();
                Ok(text.filter(|text| !text.contains('\0')))
            }
            Err(fault)
                if matches!(
                    fault.kind,
                    Kind::Missing
                        | Kind::Link
                        | Kind::Special
                        | Kind::Limit
                        | Kind::Path
                        | Kind::Names
                ) =>
            {
                Ok(None)
            }
            Err(fault) => Err(refused(fault)),
        }
    }

    fn visible(&self, path: &RelPath) -> bool {
        self.unseen(path.key(), path.as_str()).is_none()
    }

    /// Why a path is never shown; `key` is its normalized spelling.
    fn unseen(&self, key: &str, raw: &str) -> Option<String> {
        if let Some(part) = key.split('/').find(|part| OWN.contains(part)) {
            return Some(format!("{part} is never shown"));
        }
        #[cfg(windows)]
        if let Some(part) = raw.split('/').find(|part| {
            OWN.iter()
                .any(|name| crate::definitions::ordinal(part, name))
        }) {
            return Some(format!("{part} is never shown"));
        }
        let reason = if self.protected.under(key, raw) {
            "the project rules protect this path"
        } else if self.tests.under(key, raw) {
            "a required test is never shown"
        } else if sensitive(raw) {
            "the name is sensitive"
        } else {
            return None;
        };
        Some(reason.to_owned())
    }
}
